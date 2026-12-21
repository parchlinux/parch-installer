use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::SystemProbe;

pub fn partition_path(disk_path: &str, number: u32) -> String {
    let last_digit = disk_path.chars().last().is_some_and(|c| c.is_ascii_digit());
    if last_digit {
        format!("{disk_path}p{number}")
    } else {
        format!("{disk_path}{number}")
    }
}

fn resolve_dm_backing_partition(dm_path: &str) -> String {
    let mut current = PathBuf::from(dm_path);
    for _ in 0..8 {
        let Some(name) = current.file_name().and_then(|n| n.to_str()) else {
            break;
        };
        if !name.starts_with("dm-") {
            return current.to_string_lossy().to_string();
        }
        let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
        let next = fs::read_dir(&slaves_dir)
            .ok()
            .and_then(|mut rd| rd.find_map(|e| e.ok()))
            .map(|e| PathBuf::from("/dev").join(e.file_name()));
        match next {
            Some(p) => current = p,
            None => break,
        }
    }
    dm_path.to_string()
}

fn is_whole_block_device(dev_path: &str) -> bool {
    let base = block_dev_basename(dev_path);
    if base.is_empty() {
        return false;
    }
    let sys_entry = Path::new("/sys/class/block").join(base);
    sys_entry.is_dir() && !sys_entry.join("partition").exists()
}

pub(super) fn collect_leaf_block_devices(dev_path: &str) -> Vec<String> {
    let mut leaves = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![dev_path.to_string()];

    while let Some(cur) = stack.pop() {
        let can = fs::canonicalize(&cur)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or(cur);
        if !visited.insert(can.clone()) {
            continue;
        }
        let name = block_dev_basename(&can);
        if name.starts_with("dm-") || name.starts_with("md") {
            let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
            let mut found_slave = false;
            if let Ok(entries) = fs::read_dir(slaves_dir) {
                for entry in entries.flatten() {
                    let sname = entry.file_name().to_string_lossy().to_string();
                    if !sname.is_empty() {
                        found_slave = true;
                        stack.push(format!("/dev/{sname}"));
                    }
                }
            }
            if found_slave {
                continue;
            }
        }
        leaves.push(can);
    }
    leaves
}

pub fn parent_disk_path(part_path: &str) -> String {
    let resolved = if part_path.starts_with("/dev/") {
        let can = fs::canonicalize(part_path)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| part_path.to_string());
        if can.starts_with("/dev/dm-") {
            resolve_dm_backing_partition(&can)
        } else {
            can
        }
    } else {
        part_path.to_string()
    };

    // Never strip digits from a whole disk node like /dev/nvme0n1, /dev/mmcblk0, /dev/loop0, /dev/md127.
    if resolved.starts_with("/dev/") && is_whole_block_device(&resolved) {
        return resolved;
    }

    let without_digits = resolved.trim_end_matches(|c: char| c.is_ascii_digit());
    if let Some(stripped_p) = without_digits.strip_suffix('p') {
        if stripped_p
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit())
        {
            return stripped_p.to_string();
        }
    }
    without_digits.to_string()
}

pub(super) fn which_exists(bin: &str) -> bool {
    if let Ok(paths) = std::env::var("PATH") {
        for dir in paths.split(':') {
            if Path::new(dir).join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

pub(super) fn list_disk_partitions_live(disk_path: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if let Ok(out) = Command::new("lsblk")
        .args(["-nr", "-o", "PATH,TYPE", disk_path])
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut cols = line.split_whitespace();
                if let (Some(p), Some(t)) = (cols.next(), cols.next()) {
                    if t == "part" && !p.is_empty() {
                        parts.push(p.to_string());
                    }
                }
            }
        }
    }
    parts
}

pub(super) fn blkid_fstype(device: &str, dry_run: bool) -> String {
    if dry_run || device.is_empty() {
        return String::new();
    }
    Command::new("blkid")
        .args(["-s", "TYPE", "-o", "value", device])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub(super) fn is_ssd(disk_path: &str, probe: &SystemProbe) -> bool {
    probe
        .disks
        .iter()
        .find(|d| d.path == disk_path)
        .map(|d| !d.is_rotational)
        .unwrap_or(false)
}

pub fn blkid_uuid(device: &str, dry_run: bool) -> String {
    if dry_run || device.is_empty() {
        return "00000000-0000-0000-0000-000000000000".to_string();
    }
    Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", device])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub(super) fn block_dev_basename(dev_path: &str) -> &str {
    dev_path.rsplit('/').next().unwrap_or(dev_path)
}

pub(super) fn probe_disk_size_mib(disk_path: &str, probe: &SystemProbe) -> u64 {
    if let Some(d) = probe.disks.iter().find(|d| d.path == disk_path) {
        if d.size_bytes > 0 {
            return d.size_bytes / (1024 * 1024);
        }
    }
    let name = block_dev_basename(disk_path);
    if !name.is_empty() {
        let sys_size = Path::new("/sys/class/block").join(name).join("size");
        if let Ok(txt) = fs::read_to_string(sys_size) {
            if let Ok(sectors) = txt.trim().parse::<u64>() {
                return (sectors * 512) / (1024 * 1024);
            }
        }
    }
    0
}

pub(super) fn parted_end_arg(disk_path: &str, end_mib: u64, probe: &SystemProbe) -> String {
    let disk_mib = probe_disk_size_mib(disk_path, probe);
    // GPT reserves the trailing backup header sectors, so requesting exact disk_mib (e.g. 30720MiB) fails
    if disk_mib > 0 && end_mib >= disk_mib.saturating_sub(1) {
        "100%".to_string()
    } else {
        format!("{end_mib}MiB")
    }
}
