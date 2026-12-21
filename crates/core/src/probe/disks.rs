use serde_json::Value as JsonValue;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::gpu::run_cmd_stdout_any_status;
use super::run_cmd_stdout;
use crate::model::{is_extended_part_type, is_mbr_table, DiskInfo, PartitionInfo};

fn check_smart_health(disk_path: &str, read_only: bool) -> Option<bool> {
    if read_only || !nix::unistd::geteuid().is_root() {
        // Strict read-only/dry-run skips SMART entirely: even health queries can
        // spin up standby devices or change device power state.
        return None;
    }
    // `smartctl -H` only requests stored SMART health status (read-only), and returns a
    // non-zero exit bitmask when health fails while still emitting valid JSON.
    let out = run_cmd_stdout_any_status("smartctl", &["-H", "-j", disk_path]);
    if out.is_empty() {
        return None;
    }
    let parsed: JsonValue = serde_json::from_str(&out).ok()?;
    parsed.get("smart_status")?.get("passed")?.as_bool()
}

fn detect_live_boot_source_disk() -> Option<String> {
    let raw = run_cmd_stdout(
        "findmnt",
        &["-n", "--first-only", "-o", "SOURCE", "/run/archiso/bootmnt"],
    );
    let src_raw = raw.split('[').next().unwrap_or("").trim();
    if src_raw.is_empty() || !src_raw.starts_with("/dev/") {
        return None;
    }
    let mut cur = fs::canonicalize(src_raw)
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| src_raw.to_string());
    for _ in 0..8 {
        let dtype = run_cmd_stdout("lsblk", &["-d", "-no", "TYPE", &cur]);
        if dtype == "disk" {
            return Some(cur);
        }
        let pkname = run_cmd_stdout("lsblk", &["-d", "-no", "PKNAME", &cur]);
        let next_name = pkname.lines().next().unwrap_or("").trim();
        if next_name.is_empty() {
            return Some(cur);
        }
        let next = format!("/dev/{next_name}");
        if next == cur {
            return Some(cur);
        }
        cur = next;
    }
    Some(cur)
}

fn probe_min_shrink_and_hibernation(part: &mut PartitionInfo, read_only: bool) {
    if !nix::unistd::geteuid().is_root() {
        return;
    }
    let fs_lower = part.fs_type.to_lowercase();
    if fs_lower == "ntfs" || fs_lower == "ntfs3" {
        // `--info --no-action` inspects metadata without resizing or modifying the volume.
        let mut cmd = Command::new("ntfsresize");
        if read_only {
            cmd.args(["--info", "--no-action", "-f", &part.path]);
        } else {
            cmd.args(["--info", "-f", &part.path]);
        }
        let out = cmd.output().ok();
        if let Some(o) = out {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let lower = combined.to_lowercase();
            if lower.contains("hibernated")
                || lower.contains("unclean")
                || lower.contains("fast restart")
            {
                part.hibernated_ntfs = true;
            }
            for line in combined.lines() {
                if let Some(rest) = line.trim().strip_prefix("You might resize at") {
                    if let Some(bytes_str) = rest.split_whitespace().next() {
                        if let Ok(b) = bytes_str.parse::<u64>() {
                            part.estimated_min_bytes = Some(b + 512 * 1024 * 1024);
                        }
                    }
                }
            }
        }
    } else if matches!(fs_lower.as_str(), "ext4" | "ext3" | "ext2") {
        // `resize2fs -P` only prints the estimated minimum size; it does not resize.
        let out = run_cmd_stdout("resize2fs", &["-P", &part.path]);
        for line in out.lines() {
            if let Some(idx) = line.rfind(':') {
                if let Ok(blocks) = line[idx + 1..].trim().parse::<u64>() {
                    part.estimated_min_bytes = Some(blocks * 4096 + 512 * 1024 * 1024);
                }
            }
        }
    } else if fs_lower == "btrfs" {
        let existing_mnt = run_cmd_stdout(
            "findmnt",
            &["-n", "--first-only", "-o", "TARGET", &part.path],
        )
        .lines()
        .next()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
        let (target_mnt, temp_mounted) = if !existing_mnt.is_empty() {
            (existing_mnt, false)
        } else if read_only {
            // Never create temp mountpoints or mount/umount in read-only mode.
            return;
        } else {
            let tmp = PathBuf::from(format!("/tmp/parch-probe-btrfs-{}", std::process::id()));
            let tmp_s = tmp.to_string_lossy().to_string();
            let _ = Command::new("umount").arg(&tmp_s).output();
            if fs::create_dir_all(&tmp).is_ok()
                && Command::new("mount")
                    .args(["-o", "ro", &part.path, &tmp_s])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
            {
                (tmp_s, true)
            } else {
                (String::new(), false)
            }
        };

        if !target_mnt.is_empty() {
            let out = run_cmd_stdout("btrfs", &["filesystem", "usage", "-b", &target_mnt]);
            for line in out.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("Used:") {
                    if let Some(bytes_str) = rest.split_whitespace().next() {
                        if let Ok(used) = bytes_str.parse::<u64>() {
                            // Leave 1.5 GiB COW/metadata headroom when shrinking Btrfs
                            part.estimated_min_bytes = Some(used + 1536 * 1024 * 1024);
                            break;
                        }
                    }
                }
            }
            if temp_mounted {
                let _ = Command::new("umount").arg(&target_mnt).output();
            }
        }
    }
}

pub(crate) fn probe_disks_with_mode(read_only: bool) -> Vec<DiskInfo> {
    let out = run_cmd_stdout(
        "lsblk",
        &[
            "-b",
            "-J",
            "-o",
            "NAME,PATH,TYPE,START,SIZE,LOG-SEC,MODEL,ROTA,TRAN,PTTYPE,RM,FSTYPE,LABEL,MOUNTPOINT,UUID,PARTTYPE",
        ],
    );
    if out.is_empty() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<JsonValue>(&out) else {
        return Vec::new();
    };
    let Some(devices) = parsed.get("blockdevices").and_then(JsonValue::as_array) else {
        return Vec::new();
    };

    let live_disk = detect_live_boot_source_disk();
    let mut disks = Vec::new();

    for dev in devices {
        if dev.get("type").and_then(JsonValue::as_str) != Some("disk") {
            continue;
        }
        let name = dev
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();
        if name.starts_with("loop")
            || name.starts_with("zram")
            || name.starts_with("sr")
            || name.starts_with("fd")
        {
            continue;
        }
        let path = dev
            .get("path")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("/dev/{name}"));
        let size_bytes = dev.get("size").and_then(JsonValue::as_u64).unwrap_or(0);
        if size_bytes == 0 {
            continue;
        }
        let log_sec = dev
            .get("log-sec")
            .and_then(JsonValue::as_u64)
            .unwrap_or(512);

        let mut partitions = Vec::new();
        if let Some(children) = dev.get("children").and_then(JsonValue::as_array) {
            for child in children {
                let ctype = child.get("type").and_then(JsonValue::as_str).unwrap_or("");
                if !matches!(ctype, "part" | "crypt" | "lvm") {
                    continue;
                }
                let cname = child
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let cpath = child
                    .get("path")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("/dev/{cname}"));
                let start_sectors = child.get("start").and_then(JsonValue::as_u64).unwrap_or(0);
                let _p_sec = child
                    .get("log-sec")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(log_sec);
                let num = cpath
                    .rsplit(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|d| d.parse::<u32>().ok())
                    .unwrap_or(0);

                let fs_type = child
                    .get("fstype")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let label = child
                    .get("label")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let os_hint = if matches!(fs_type.to_lowercase().as_str(), "ntfs" | "ntfs3") {
                    "Windows (NTFS)".to_string()
                } else if matches!(
                    fs_type.to_lowercase().as_str(),
                    "ext4" | "ext3" | "btrfs" | "xfs"
                ) && !matches!(label.to_uppercase().as_str(), "EFI" | "BOOT")
                {
                    format!("Linux ({fs_type})")
                } else {
                    String::new()
                };

                let mut pinfo = PartitionInfo {
                    path: cpath,
                    name: cname,
                    size_bytes: child.get("size").and_then(JsonValue::as_u64).unwrap_or(0),
                    // lsblk START is always expressed in 512-byte kernel sectors, even on 4Kn disks.
                    start_bytes: start_sectors.saturating_mul(512),
                    number: num,
                    fs_type,
                    label,
                    mountpoint: child
                        .get("mountpoint")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_string(),
                    uuid: child
                        .get("uuid")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_string(),
                    part_type: child
                        .get("parttype")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_string(),
                    flags: Vec::new(),
                    os_hint,
                    estimated_min_bytes: None,
                    hibernated_ntfs: false,
                };
                probe_min_shrink_and_hibernation(&mut pinfo, read_only);
                partitions.push(pinfo);
            }
        }
        let partition_table = dev
            .get("pttype")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string();

        if is_mbr_table(&partition_table)
            && partitions
                .iter()
                .any(|p| is_extended_part_type(&p.part_type))
        {
            resolve_mbr_extended_sizes(&path, log_sec, &mut partitions);
        }

        partitions.sort_by_key(|p| p.start_bytes);

        let is_live_media = live_disk.as_deref() == Some(path.as_str());
        disks.push(DiskInfo {
            path: path.clone(),
            name: name.clone(),
            model: dev
                .get("model")
                .and_then(JsonValue::as_str)
                .unwrap_or(&name)
                .trim()
                .to_string(),
            size_bytes,
            is_rotational: dev
                .get("rota")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            transport: dev
                .get("tran")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            partition_table,
            removable: dev.get("rm").and_then(JsonValue::as_bool).unwrap_or(false),
            is_live_media,
            smart_healthy: check_smart_health(&path, read_only),
            partitions,
        });
    }

    disks
}

pub fn probe_disks() -> Vec<DiskInfo> {
    probe_disks_with_mode(false)
}

/// Resolves real byte spans of MBR extended partitions (lsblk/sysfs reports them as 1024 bytes).
fn resolve_mbr_extended_sizes(
    disk_path: &str,
    fallback_sec: u64,
    partitions: &mut [PartitionInfo],
) {
    let out = run_cmd_stdout("sfdisk", &["-J", disk_path]);
    if out.is_empty() {
        return;
    }
    let Ok(parsed) = serde_json::from_str::<JsonValue>(&out) else {
        return;
    };
    let Some(pt) = parsed.get("partitiontable") else {
        return;
    };
    let sec_bytes = pt
        .get("sectorsize")
        .and_then(JsonValue::as_u64)
        .unwrap_or(fallback_sec)
        .max(512);
    let Some(sfd_parts) = pt.get("partitions").and_then(JsonValue::as_array) else {
        return;
    };

    for sp in sfd_parts {
        let node = sp.get("node").and_then(JsonValue::as_str).unwrap_or("");
        let start = sp.get("start").and_then(JsonValue::as_u64).unwrap_or(0);
        let size = sp.get("size").and_then(JsonValue::as_u64).unwrap_or(0);
        let ptype = sp.get("type").and_then(JsonValue::as_str).unwrap_or("");
        if size == 0 {
            continue;
        }
        if let Some(p) = partitions.iter_mut().find(|p| p.path == node) {
            if is_extended_part_type(&p.part_type) || is_extended_part_type(ptype) {
                p.start_bytes = start * sec_bytes;
                p.size_bytes = size * sec_bytes;
                p.estimated_min_bytes = None;
            }
        }
    }
}

pub(super) fn detect_windows_installed(disks: &[DiskInfo]) -> bool {
    for disk in disks {
        if disk.is_live_media {
            continue;
        }
        for part in &disk.partitions {
            let fs_l = part.fs_type.to_lowercase();
            if fs_l == "ntfs" || fs_l == "ntfs3" {
                return true;
            }
            let lbl = part.label.to_lowercase();
            if matches!(lbl.as_str(), "windows" | "system reserved") {
                return true;
            }
        }
    }
    Path::new("/boot/efi/EFI/Microsoft/Boot/bootmgfw.efi").exists()
}
