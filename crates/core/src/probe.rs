use serde_json::Value as JsonValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use toml::Value;

use crate::config::{get_bool, get_f64};
use crate::model::{
    is_extended_part_type, is_mbr_table, CheckResult, CheckStatus, DiskInfo, GpuDevice, LvmLvInfo,
    LvmPvInfo, LvmVgInfo, MigrationCandidate, MigrationItem, NvidiaSupport, PartitionInfo,
    RaidArrayInfo, RefreshHomeProbe, SystemProbe,
};

const SYSFS_DRM: &str = "/sys/class/drm";
const SYSFS_PCI: &str = "/sys/bus/pci/devices";
const SYSFS_POWER: &str = "/sys/class/power_supply";
const SYSFS_EFI: &str = "/sys/firmware/efi";
const EFI_VARS_DIR: &str = "/sys/firmware/efi/efivars";
const TURING_MIN_DEVICE_ID: u32 = 0x1E00;

pub fn migration_folder_names(item: MigrationItem) -> &'static [&'static str] {
    match item {
        MigrationItem::Documents => &["Documents", "My Documents", "OneDrive/Documents"],
        MigrationItem::Downloads => &["Downloads"],
        MigrationItem::Pictures => &["Pictures", "My Pictures", "OneDrive/Pictures"],
        MigrationItem::Music => &["Music", "My Music"],
        MigrationItem::Videos => &["Videos", "My Videos"],
        MigrationItem::Desktop => &["Desktop", "OneDrive/Desktop"],
        MigrationItem::Bookmarks => &[],
    }
}

pub fn classify_nvidia_device_id(device_id: &str) -> NvidiaSupport {
    let trimmed = device_id
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    if trimmed.is_empty() {
        return NvidiaSupport::LegacyDropped;
    }
    match u32::from_str_radix(trimmed, 16) {
        Ok(num) if num >= TURING_MIN_DEVICE_ID => NvidiaSupport::SupportedOpen,
        _ => NvidiaSupport::LegacyDropped,
    }
}

fn run_cmd_stdout(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn detect_secure_boot(is_uefi: bool) -> Option<bool> {
    if !is_uefi || !Path::new(EFI_VARS_DIR).is_dir() {
        return None;
    }
    if let Ok(entries) = fs::read_dir(EFI_VARS_DIR) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("SecureBoot-") {
                if let Ok(bytes) = fs::read(entry.path()) {
                    if bytes.len() >= 5 {
                        return Some((bytes[4] & 1) == 1);
                    }
                }
            }
        }
    }
    None
}

fn detect_total_ram_bytes() -> u64 {
    if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<u64>() {
                        return kb * 1024;
                    }
                }
            }
        }
    }
    0
}

fn detect_power_supply() -> (bool, Option<bool>, Option<u8>) {
    let mut has_battery = false;
    let mut on_ac: Option<bool> = None;
    let mut battery_pct: Option<u8> = None;

    let Ok(entries) = fs::read_dir(SYSFS_POWER) else {
        return (false, Some(true), None);
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        let ptype = fs::read_to_string(dir.join("type"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if ptype == "mains" {
            let online = fs::read_to_string(dir.join("online")).unwrap_or_default();
            match online.trim() {
                "1" => on_ac = Some(true),
                "0" => on_ac = Some(false),
                _ => {}
            }
        } else if ptype == "battery" {
            has_battery = true;
            if let Ok(cap) = fs::read_to_string(dir.join("capacity")) {
                if let Ok(val) = cap.trim().parse::<u8>() {
                    battery_pct = Some(val);
                }
            }
            let status = fs::read_to_string(dir.join("status"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if status == "discharging" {
                on_ac = Some(false);
            } else if matches!(status.as_str(), "charging" | "full" | "not charging")
                && on_ac.is_none()
            {
                on_ac = Some(true);
            }
        }
    }

    if !has_battery && on_ac.is_none() {
        on_ac = Some(true);
    }
    (has_battery, on_ac, battery_pct)
}

pub fn detect_internet() -> bool {
    let targets = ["1.1.1.1:53", "archlinux.org:443"];
    for target in targets {
        if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&target) {
            for addr in addrs.take(2) {
                if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                    return true;
                }
            }
        }
    }
    false
}

fn lspci_names_by_slot() -> BTreeMap<String, String> {
    let mut out = run_cmd_stdout("lspci", &["-Dmm"]);
    if out.is_empty() {
        out = run_cmd_stdout("lspci", &["-mm"]);
    }
    let mut map = BTreeMap::new();
    for line in out.lines() {
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        for ch in line.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch == ' ' && !in_quotes {
                if !cur.is_empty() {
                    tokens.push(cur.clone());
                    cur.clear();
                }
            } else {
                cur.push(ch);
            }
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        if tokens.len() >= 4 {
            map.insert(
                tokens[0].clone(),
                format!("{} {}", tokens[2], tokens[3]).trim().to_string(),
            );
        }
    }
    map
}

pub fn is_pci_display_class(class_hex: &str) -> bool {
    let trimmed = class_hex
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X");
    u32::from_str_radix(trimmed, 16)
        .map(|val| (val >> 16) == 0x03)
        .unwrap_or(false)
}

fn classify_gpu_vendor(vendor_id: &str, device_id: &str) -> (String, NvidiaSupport) {
    match vendor_id {
        "0x10de" => ("nvidia".to_string(), classify_nvidia_device_id(device_id)),
        "0x1002" => ("amd".to_string(), NvidiaSupport::None),
        "0x8086" => ("intel".to_string(), NvidiaSupport::None),
        _ => ("other".to_string(), NvidiaSupport::None),
    }
}

pub fn probe_gpus() -> (Vec<GpuDevice>, bool, NvidiaSupport) {
    let mut gpus = Vec::new();
    let pci_names = lspci_names_by_slot();
    let mut seen_slots = BTreeSet::new();

    if let Ok(entries) = fs::read_dir(SYSFS_DRM) {
        let mut cards: Vec<_> = entries.flatten().collect();
        cards.sort_by_key(|e| e.file_name());
        for entry in cards {
            let cname = entry.file_name().to_string_lossy().to_string();
            if !cname.starts_with("card") || cname.contains('-') {
                continue;
            }
            let dev_dir = entry.path().join("device");
            if !dev_dir.is_dir() {
                continue;
            }
            let vendor_id = fs::read_to_string(dev_dir.join("vendor"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let device_id = fs::read_to_string(dev_dir.join("device"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if vendor_id.is_empty() {
                continue;
            }
            let pci_slot = fs::canonicalize(&dev_dir)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .unwrap_or_default();
            if !pci_slot.is_empty() && !seen_slots.insert(pci_slot.clone()) {
                continue;
            }

            let (vendor, nv_support) = classify_gpu_vendor(&vendor_id, &device_id);
            let name = pci_names
                .get(&pci_slot)
                .cloned()
                .unwrap_or_else(|| format!("{} {}", vendor.to_uppercase(), device_id));

            gpus.push(GpuDevice {
                vendor,
                vendor_id,
                device_id,
                pci_slot,
                name,
                nvidia_support: nv_support,
            });
        }
    }

    // Fallback to raw PCI display controllers so NVIDIA/iGPU remain detected even when
    // booted with `nomodeset` / `nouveau.modeset=0` or on unbound MUXless 3D controllers (0x030200).
    if let Ok(entries) = fs::read_dir(SYSFS_PCI) {
        let mut devs: Vec<_> = entries.flatten().collect();
        devs.sort_by_key(|e| e.file_name());
        for entry in devs {
            let pci_slot = entry.file_name().to_string_lossy().to_string();
            if seen_slots.contains(&pci_slot) {
                continue;
            }
            let dev_dir = entry.path();
            let class_hex = fs::read_to_string(dev_dir.join("class")).unwrap_or_default();
            if !is_pci_display_class(&class_hex) {
                continue;
            }
            let vendor_id = fs::read_to_string(dev_dir.join("vendor"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let device_id = fs::read_to_string(dev_dir.join("device"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if vendor_id.is_empty() {
                continue;
            }
            seen_slots.insert(pci_slot.clone());

            let (vendor, nv_support) = classify_gpu_vendor(&vendor_id, &device_id);
            let name = pci_names
                .get(&pci_slot)
                .cloned()
                .unwrap_or_else(|| format!("{} {}", vendor.to_uppercase(), device_id));

            gpus.push(GpuDevice {
                vendor,
                vendor_id,
                device_id,
                pci_slot,
                name,
                nvidia_support: nv_support,
            });
        }
    }

    let has_nvidia = gpus.iter().any(|g| g.vendor == "nvidia");
    let has_igpu = gpus
        .iter()
        .any(|g| g.vendor == "intel" || g.vendor == "amd");
    let has_hybrid = has_nvidia && has_igpu;

    let overall_nv = if gpus
        .iter()
        .any(|g| g.nvidia_support == NvidiaSupport::SUPPORTED_OPEN_CONST)
    {
        NvidiaSupport::SupportedOpen
    } else if gpus
        .iter()
        .any(|g| g.nvidia_support == NvidiaSupport::LegacyDropped)
    {
        NvidiaSupport::LegacyDropped
    } else {
        NvidiaSupport::None
    };

    (gpus, has_hybrid, overall_nv)
}

impl NvidiaSupport {
    const SUPPORTED_OPEN_CONST: Self = Self::SupportedOpen;
}

fn check_smart_health(disk_path: &str) -> Option<bool> {
    if !nix::unistd::geteuid().is_root() {
        return None;
    }
    let out = run_cmd_stdout("smartctl", &["-H", "-j", disk_path]);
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
    let src = fs::canonicalize(src_raw)
        .ok()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| src_raw.to_string());
    let pkname = run_cmd_stdout("lsblk", &["-no", "PKNAME", &src]);
    if !pkname.is_empty() {
        Some(format!("/dev/{pkname}"))
    } else {
        Some(src)
    }
}

fn probe_min_shrink_and_hibernation(part: &mut PartitionInfo) {
    if !nix::unistd::geteuid().is_root() {
        return;
    }
    let fs_lower = part.fs_type.to_lowercase();
    if fs_lower == "ntfs" || fs_lower == "ntfs3" {
        let out = Command::new("ntfsresize")
            .args(["--info", "-f", &part.path])
            .output()
            .ok();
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
        } else {
            let tmp = PathBuf::from(format!("/run/parch-probe-btrfs-{}", std::process::id()));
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

pub fn probe_disks() -> Vec<DiskInfo> {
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
                let p_sec = child
                    .get("log-sec")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(log_sec);
                let digits: String = cpath
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let num = digits.parse::<u32>().unwrap_or(0);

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
                let os_hint = if fs_type.eq_ignore_ascii_case("ntfs") {
                    "Windows (NTFS)".to_string()
                } else if matches!(fs_type.as_str(), "ext4" | "btrfs" | "xfs")
                    && !matches!(label.as_str(), "EFI" | "BOOT")
                {
                    format!("Linux ({fs_type})")
                } else {
                    String::new()
                };

                let mut pinfo = PartitionInfo {
                    path: cpath,
                    name: cname,
                    size_bytes: child.get("size").and_then(JsonValue::as_u64).unwrap_or(0),
                    start_bytes: start_sectors * p_sec,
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
                probe_min_shrink_and_hibernation(&mut pinfo);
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
            smart_healthy: check_smart_health(&path),
            partitions,
        });
    }

    disks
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

fn detect_windows_installed(disks: &[DiskInfo]) -> bool {
    for disk in disks {
        for part in &disk.partitions {
            if part.fs_type.eq_ignore_ascii_case("ntfs") {
                return true;
            }
            let lbl = part.label.to_lowercase();
            if matches!(lbl.as_str(), "windows" | "system reserved" | "recovery") {
                return true;
            }
        }
    }
    Path::new("/boot/efi/EFI/Microsoft/Boot/bootmgfw.efi").exists()
}

pub fn build_welcome_checks(cfg: &Value, probe: &SystemProbe) -> Vec<CheckResult> {
    let disks = &probe.disks;
    let min_storage_gib = get_f64(cfg, "requirements", "min_storage_gib", 15.0);
    let min_ram_gib = get_f64(cfg, "requirements", "min_ram_gib", 2.0);
    let require_internet = get_bool(cfg, "requirements", "require_internet", false);
    let warn_on_battery = get_bool(cfg, "requirements", "warn_on_battery", true);
    let warn_secure_boot = get_bool(cfg, "requirements", "warn_secure_boot", true);

    let max_disk_gib = disks
        .iter()
        .filter(|d| !d.is_live_media)
        .map(|d| d.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0))
        .fold(0.0_f64, f64::max);
    let ram_gib = probe.total_ram_bytes as f64 / (1024.0 * 1024.0 * 1024.0);

    let mut checks = vec![
        CheckResult {
            key: "storage".to_string(),
            title: "Storage Space".to_string(),
            details: format!(
                "Requires at least {min_storage_gib:.1} GiB (largest eligible disk: {max_disk_gib:.1} GiB)"
            ),
            status: if max_disk_gib >= min_storage_gib {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
        },
        CheckResult {
            key: "ram".to_string(),
            title: "System Memory (RAM)".to_string(),
            details: format!("Requires at least {min_ram_gib:.1} GiB (detected: {ram_gib:.1} GiB)"),
            status: if ram_gib >= min_ram_gib {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail
            },
        },
    ];

    let (power_status, power_details) = if !probe.has_battery {
        (
            CheckStatus::Pass,
            "Connected to AC power (desktop / no battery)".to_string(),
        )
    } else if probe.on_ac_power == Some(true) {
        (
            CheckStatus::Pass,
            format!(
                "AC adapter connected ({}%)",
                probe.battery_percent.unwrap_or(100)
            ),
        )
    } else {
        let st = if warn_on_battery {
            CheckStatus::Warn
        } else {
            CheckStatus::Pass
        };
        let pct = probe
            .battery_percent
            .map(|p| format!("{p}%"))
            .unwrap_or_else(|| "unknown%".to_string());
        (
            st,
            format!("Running on battery ({pct}); AC power is recommended"),
        )
    };
    checks.push(CheckResult {
        key: "power".to_string(),
        title: "Power Source".to_string(),
        details: power_details,
        status: power_status,
    });

    let smart_vals: Vec<bool> = disks.iter().filter_map(|d| d.smart_healthy).collect();
    let (smart_status, smart_details) = if smart_vals.iter().any(|&v| !v) {
        (
            CheckStatus::Warn,
            "SMART health warning detected on one or more disks".to_string(),
        )
    } else if !smart_vals.is_empty() {
        (
            CheckStatus::Pass,
            "All checked disks report healthy SMART status".to_string(),
        )
    } else {
        (
            CheckStatus::Pass,
            "SMART health unavailable without root or on virtual/unsupported controller"
                .to_string(),
        )
    };
    checks.push(CheckResult {
        key: "smart".to_string(),
        title: "Disk Health (SMART)".to_string(),
        details: smart_details,
        status: smart_status,
    });

    let (sb_status, sb_details) = match probe.secure_boot_enabled {
        Some(true) => (
            if warn_secure_boot {
                CheckStatus::Warn
            } else {
                CheckStatus::Pass
            },
            "Secure Boot is enabled (disabling Secure Boot is recommended)".to_string(),
        ),
        Some(false) => (CheckStatus::Pass, "Secure Boot is disabled".to_string()),
        None => (
            CheckStatus::Pass,
            "Legacy BIOS or Secure Boot variable unavailable".to_string(),
        ),
    };
    checks.push(CheckResult {
        key: "secureboot".to_string(),
        title: "Firmware and Secure Boot".to_string(),
        details: sb_details,
        status: sb_status,
    });

    let (net_status, net_details) = if probe.internet_connected {
        (
            CheckStatus::Pass,
            "Connected to the internet (Online Mode available)".to_string(),
        )
    } else {
        (
            if require_internet {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            "Offline (local ISO installation only; Online Mode unavailable)".to_string(),
        )
    };
    checks.push(CheckResult {
        key: "internet".to_string(),
        title: "Internet Connection".to_string(),
        details: net_details,
        status: net_status,
    });

    checks
}

pub fn probe_system(cfg: &Value) -> SystemProbe {
    let is_uefi = Path::new(SYSFS_EFI).is_dir();
    let secure_boot_enabled = detect_secure_boot(is_uefi);
    let total_ram_bytes = detect_total_ram_bytes();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let (has_battery, on_ac_power, battery_percent) = detect_power_supply();
    let internet_connected = detect_internet();
    let (gpus, has_hybrid_gpu, nvidia_support) = probe_gpus();
    let disks = probe_disks();
    let raid_arrays = probe_raid_arrays();
    let (lvm_pvs, lvm_vgs, lvm_lvs) = probe_lvm();
    let windows_detected = detect_windows_installed(&disks);
    let mut probe = SystemProbe {
        is_uefi,
        secure_boot_enabled,
        total_ram_bytes,
        cpu_cores,
        has_battery,
        on_ac_power,
        battery_percent,
        internet_connected,
        windows_detected,
        gpus,
        has_hybrid_gpu,
        nvidia_support,
        disks,
        raid_arrays,
        lvm_pvs,
        lvm_vgs,
        lvm_lvs,
        checks: Vec::new(),
    };
    probe.checks = build_welcome_checks(cfg, &probe);
    probe
}

fn parse_bytes_field(val: Option<&JsonValue>) -> u64 {
    match val {
        Some(JsonValue::Number(n)) => n.as_u64().unwrap_or(0),
        Some(JsonValue::String(s)) => s
            .trim()
            .trim_end_matches('B')
            .trim()
            .parse::<u64>()
            .unwrap_or(0),
        _ => 0,
    }
}

pub fn probe_raid_arrays() -> Vec<RaidArrayInfo> {
    let out = run_cmd_stdout(
        "lsblk",
        &[
            "-b",
            "-J",
            "-o",
            "NAME,PATH,TYPE,SIZE,FSTYPE,LABEL,MOUNTPOINT,UUID",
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

    let mut seen = BTreeSet::new();
    let mut arrays = Vec::new();
    let mut stack: Vec<&JsonValue> = devices.iter().collect();

    while let Some(dev) = stack.pop() {
        if let Some(children) = dev.get("children").and_then(JsonValue::as_array) {
            for ch in children {
                stack.push(ch);
            }
        }
        let dtype = dev.get("type").and_then(JsonValue::as_str).unwrap_or("");
        let name = dev.get("name").and_then(JsonValue::as_str).unwrap_or("");
        if !dtype.starts_with("raid") && !name.starts_with("md") {
            continue;
        }
        let path = dev
            .get("path")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("/dev/{name}"));
        if path.is_empty() || !seen.insert(path.clone()) {
            continue;
        }

        let mut info = RaidArrayInfo {
            path: path.clone(),
            name: name.to_string(),
            level: dtype.to_string(),
            size_bytes: parse_bytes_field(dev.get("size")),
            state: String::new(),
            uuid: dev
                .get("uuid")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            metadata_version: String::new(),
            members: Vec::new(),
            fs_type: dev
                .get("fstype")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            label: dev
                .get("label")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            mountpoint: dev
                .get("mountpoint")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
        };

        let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
        if let Ok(rd) = fs::read_dir(slaves_dir) {
            let mut members: Vec<String> = rd
                .flatten()
                .map(|e| format!("/dev/{}", e.file_name().to_string_lossy()))
                .collect();
            members.sort();
            info.members = members;
        }

        if nix::unistd::geteuid().is_root() {
            let detail = run_cmd_stdout("mdadm", &["--detail", "--export", &path]);
            for line in detail.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    let val = v.trim();
                    match k.trim() {
                        "MD_LEVEL" if !val.is_empty() => info.level = val.to_string(),
                        "MD_UUID" if !val.is_empty() => info.uuid = val.to_string(),
                        "MD_METADATA" if !val.is_empty() => {
                            info.metadata_version = val.to_string();
                        }
                        "MD_NAME" if !val.is_empty() => info.name = val.to_string(),
                        _ => {}
                    }
                }
            }
            let state_path = Path::new("/sys/class/block")
                .join(name)
                .join("md/array_state");
            if let Ok(st) = fs::read_to_string(state_path) {
                info.state = st.trim().to_string();
            }
        }

        arrays.push(info);
    }

    arrays.sort_by(|a, b| a.path.cmp(&b.path));
    arrays
}

pub fn probe_lvm() -> (Vec<LvmPvInfo>, Vec<LvmVgInfo>, Vec<LvmLvInfo>) {
    let mut pvs = Vec::new();
    let mut vgs = Vec::new();
    let mut lvs = Vec::new();

    if !nix::unistd::geteuid().is_root() {
        return (pvs, vgs, lvs);
    }

    let pv_out = run_cmd_stdout(
        "pvs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "pv_name,vg_name,pv_size,pv_free",
        ],
    );
    let mut pvs_by_vg: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&pv_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("pv").and_then(JsonValue::as_array) {
                    for row in rows {
                        let path = row
                            .get("pv_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if path.is_empty() {
                            continue;
                        }
                        let vg_name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if !vg_name.is_empty() {
                            pvs_by_vg
                                .entry(vg_name.clone())
                                .or_default()
                                .push(path.clone());
                        }
                        pvs.push(LvmPvInfo {
                            path,
                            vg_name,
                            size_bytes: parse_bytes_field(row.get("pv_size")),
                            free_bytes: parse_bytes_field(row.get("pv_free")),
                        });
                    }
                }
            }
        }
    }

    let vg_out = run_cmd_stdout(
        "vgs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "vg_name,vg_size,vg_free",
        ],
    );
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&vg_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("vg").and_then(JsonValue::as_array) {
                    for row in rows {
                        let name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        if name.is_empty() {
                            continue;
                        }
                        let mut vg_pvs = pvs_by_vg.remove(&name).unwrap_or_default();
                        vg_pvs.sort();
                        vgs.push(LvmVgInfo {
                            name,
                            size_bytes: parse_bytes_field(row.get("vg_size")),
                            free_bytes: parse_bytes_field(row.get("vg_free")),
                            pvs: vg_pvs,
                        });
                    }
                }
            }
        }
    }

    let lv_out = run_cmd_stdout(
        "lvs",
        &[
            "--reportformat",
            "json",
            "--units",
            "b",
            "--nosuffix",
            "-o",
            "lv_path,vg_name,lv_name,lv_size",
        ],
    );
    if let Ok(parsed) = serde_json::from_str::<JsonValue>(&lv_out) {
        if let Some(reports) = parsed.get("report").and_then(JsonValue::as_array) {
            for rep in reports {
                if let Some(rows) = rep.get("lv").and_then(JsonValue::as_array) {
                    for row in rows {
                        let vg_name = row
                            .get("vg_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let name = row
                            .get("lv_name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("")
                            .to_string();
                        let path = row
                            .get("lv_path")
                            .and_then(JsonValue::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("/dev/{vg_name}/{name}"));
                        if vg_name.is_empty() || name.is_empty() {
                            continue;
                        }
                        let fs_type =
                            run_cmd_stdout("blkid", &["-s", "TYPE", "-o", "value", &path]);
                        let label = run_cmd_stdout("blkid", &["-s", "LABEL", "-o", "value", &path]);
                        let uuid = run_cmd_stdout("blkid", &["-s", "UUID", "-o", "value", &path]);
                        let mountpoint = run_cmd_stdout(
                            "findmnt",
                            &["-n", "--first-only", "-o", "TARGET", &path],
                        );
                        lvs.push(LvmLvInfo {
                            path,
                            vg_name,
                            name,
                            size_bytes: parse_bytes_field(row.get("lv_size")),
                            fs_type,
                            label,
                            mountpoint,
                            uuid,
                        });
                    }
                }
            }
        }
    }

    pvs.sort_by(|a, b| a.path.cmp(&b.path));
    vgs.sort_by(|a, b| a.name.cmp(&b.name));
    lvs.sort_by(|a, b| a.path.cmp(&b.path));
    (pvs, vgs, lvs)
}

pub fn discover_timezones() -> Vec<String> {
    let mut zones = BTreeSet::new();
    zones.insert("UTC".to_string());
    if let Ok(content) = fs::read_to_string("/usr/share/zoneinfo/zone1970.tab") {
        for line in content.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 3 {
                zones.insert(cols[2].trim().to_string());
            }
        }
    }
    zones.into_iter().collect()
}

pub fn discover_keyboard_layouts() -> Vec<(String, String)> {
    let mut layouts = Vec::new();
    let mut seen = BTreeSet::new();
    if let Ok(content) = fs::read_to_string("/usr/share/X11/xkb/rules/base.lst") {
        let mut in_layout = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("! ") {
                in_layout = trimmed == "! layout";
                continue;
            }
            if !in_layout || trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            if let (Some(code), Some(desc)) = (parts.next(), parts.next()) {
                let c = code.trim().to_string();
                let d = desc.trim().to_string();
                if !c.is_empty() && seen.insert(c.clone()) {
                    layouts.push((c, d));
                }
            }
        }
    }
    if layouts.is_empty() {
        for (c, d) in [
            ("us", "English (US)"),
            ("gb", "English (UK)"),
            ("de", "German"),
            ("fr", "French"),
            ("es", "Spanish"),
            ("ir", "Persian"),
            ("ru", "Russian"),
            ("tr", "Turkish"),
            ("jp", "Japanese"),
            ("ara", "Arabic"),
        ] {
            layouts.push((c.to_string(), d.to_string()));
        }
    }
    layouts
}

fn dir_size_fast(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut files_seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let p = entry.path();
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                    files_seen += 1;
                    if files_seen >= 2500 {
                        return total;
                    }
                }
            }
        }
    }
    total
}

fn inspect_user_home(
    home_dir: &Path,
    os_name: &str,
    username: &str,
    partition: &str,
) -> Option<MigrationCandidate> {
    let mut items = Vec::new();
    let mut total_bytes = 0u64;

    for item in MigrationItem::ALL {
        if item == MigrationItem::Bookmarks {
            continue;
        }
        for name in migration_folder_names(item) {
            let cand = home_dir.join(name);
            if cand.is_dir() && fs::read_dir(&cand).is_ok() {
                items.push(item);
                total_bytes = total_bytes.saturating_add(dir_size_fast(&cand));
                break;
            }
        }
    }

    let bookmark_paths = [
        ".config/google-chrome/Default/Bookmarks",
        ".config/chromium/Default/Bookmarks",
        ".mozilla/firefox",
        "AppData/Local/Google/Chrome/User Data/Default/Bookmarks",
        "AppData/Local/Microsoft/Edge/User Data/Default/Bookmarks",
        "AppData/Local/BraveSoftware/Brave-Browser/User Data/Default/Bookmarks",
        "AppData/Roaming/Mozilla/Firefox/Profiles",
    ];
    if bookmark_paths.iter().any(|rel| home_dir.join(rel).exists()) {
        items.push(MigrationItem::Bookmarks);
    }

    if items.is_empty() {
        return None;
    }

    Some(MigrationCandidate {
        id: format!("{partition}:{username}"),
        os_name: os_name.to_string(),
        username: username.to_string(),
        partition: partition.to_string(),
        available_items: items,
        total_bytes,
    })
}

pub fn scan_migration_candidates(disks: &[DiskInfo]) -> Vec<MigrationCandidate> {
    if !nix::unistd::geteuid().is_root() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    let temp_root = Path::new("/run/parch-installer-scan");
    let _ = fs::create_dir_all(temp_root);

    for disk in disks {
        if disk.is_live_media {
            continue;
        }
        for part in &disk.partitions {
            let fs_l = part.fs_type.to_lowercase();
            if !matches!(fs_l.as_str(), "ext4" | "btrfs" | "xfs" | "ntfs" | "ntfs3") {
                continue;
            }

            let mut mounted_here = false;
            let mount_path = if !part.mountpoint.is_empty() {
                PathBuf::from(&part.mountpoint)
            } else {
                let p = temp_root.join(&part.name);
                let _ = fs::create_dir_all(&p);
                let p_s = p.to_string_lossy().to_string();
                let mut ok = Command::new("mount")
                    .args(["-o", "ro", &part.path, &p_s])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if !ok && matches!(fs_l.as_str(), "ntfs" | "ntfs3") {
                    ok = Command::new("mount")
                        .args(["-t", "ntfs-3g", "-o", "ro", &part.path, &p_s])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false);
                }
                if !ok {
                    continue;
                }
                mounted_here = true;
                p
            };

            let mut found_linux_home = false;
            for home_root in [mount_path.join("home"), mount_path.join("@home")] {
                if let Ok(rd) = fs::read_dir(&home_root) {
                    found_linux_home = true;
                    for entry in rd.flatten() {
                        let upath = entry.path();
                        let uname = entry.file_name().to_string_lossy().to_string();
                        if !upath.is_dir() || matches!(uname.as_str(), "lost+found" | "liveuser") {
                            continue;
                        }
                        if let Some(c) = inspect_user_home(&upath, "Linux", &uname, &part.path) {
                            candidates.push(c);
                        }
                    }
                }
            }

            // Support separate /home partitions where user directories sit directly at partition root
            if !found_linux_home
                && matches!(fs_l.as_str(), "ext4" | "btrfs" | "xfs")
                && !mount_path.join("etc").is_dir()
                && !mount_path.join("usr").is_dir()
                && !mount_path.join("@").is_dir()
            {
                if let Ok(rd) = fs::read_dir(&mount_path) {
                    for entry in rd.flatten() {
                        let upath = entry.path();
                        let uname = entry.file_name().to_string_lossy().to_string();
                        if !upath.is_dir()
                            || uname.starts_with('.')
                            || uname.starts_with('@')
                            || matches!(uname.as_str(), "lost+found" | "liveuser")
                        {
                            continue;
                        }
                        if let Some(c) = inspect_user_home(&upath, "Linux", &uname, &part.path) {
                            candidates.push(c);
                        }
                    }
                }
            }

            let win_users = mount_path.join("Users");
            if let Ok(rd) = fs::read_dir(&win_users) {
                for entry in rd.flatten() {
                    let upath = entry.path();
                    let uname = entry.file_name().to_string_lossy().to_string();
                    if !upath.is_dir()
                        || matches!(
                            uname.as_str(),
                            "Public" | "Default" | "Default User" | "All Users" | "defaultuser0"
                        )
                    {
                        continue;
                    }
                    if let Some(c) = inspect_user_home(&upath, "Windows", &uname, &part.path) {
                        candidates.push(c);
                    }
                }
            }

            if mounted_here {
                let _ = Command::new("umount").arg(&mount_path).output();
            }
        }
    }

    candidates
}

pub const MIN_SPLIT_REFRESH_ROOT_MIB: u64 = 12_288;

/// Computes minimum target size for a new `/home` partition (25% headroom + 1 GiB buffer, floor 2 GiB)
/// so ext4 reserved blocks, journal overhead, and Btrfs->ext4 decompression fit without running out of space.
pub fn recommended_home_partition_bytes(home_used_bytes: u64) -> u64 {
    home_used_bytes
        .saturating_mul(125)
        .checked_div(100)
        .unwrap_or(home_used_bytes)
        .saturating_add(1024 * 1024 * 1024)
        .max(2 * 1024 * 1024 * 1024)
}

pub fn detect_refresh_home_subpath(mount_root: &Path, fs_type: &str) -> Option<(String, PathBuf)> {
    let candidates: &[&str] = if fs_type.eq_ignore_ascii_case("btrfs") {
        &["@home", "@/home", "home"]
    } else {
        &["home"]
    };

    let mut first_existing: Option<(String, PathBuf)> = None;
    for rel in candidates {
        let p = mount_root.join(rel);
        if p.is_dir() {
            if first_existing.is_none() {
                first_existing = Some(((*rel).to_string(), p.clone()));
            }
            let has_entries = fs::read_dir(&p)
                .ok()
                .map(|mut rd| {
                    rd.any(|e| {
                        e.ok()
                            .map(|en| {
                                let name = en.file_name().to_string_lossy().to_string();
                                !matches!(name.as_str(), "lost+found" | "liveuser")
                            })
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if has_entries {
                return Some(((*rel).to_string(), p));
            }
        }
    }
    first_existing
}

fn measure_dir_bytes(path: &Path) -> Option<u64> {
    let p_str = path.to_string_lossy().to_string();
    let parse_du = |args: &[&str]| -> Option<u64> {
        let out = run_cmd_stdout("du", args);
        out.split_whitespace().next()?.parse::<u64>().ok()
    };
    let allocated = parse_du(&["-s", "-B1", "--", &p_str]);
    let apparent = parse_du(&["-sb", "--", &p_str]);
    match (allocated, apparent) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// Measures user data inside `home_root` matching `rsync --exclude=/lost+found --exclude=/.* --exclude=/*/.*`:
/// per-user `.cache`, `.config`, `.local` and other hidden dotfiles/dotdirs are excluded.
pub fn measure_refresh_home_data_bytes(home_root: &Path) -> u64 {
    let mut total: u64 = 0;
    let Ok(rd1) = fs::read_dir(home_root) else {
        return 0;
    };
    for entry in rd1.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "lost+found" {
            continue;
        }
        let path1 = entry.path();
        if path1.is_dir() && !entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
            if let Ok(rd2) = fs::read_dir(&path1) {
                for sub in rd2.flatten() {
                    let sname = sub.file_name().to_string_lossy().to_string();
                    if sname.starts_with('.') {
                        continue;
                    }
                    total = total.saturating_add(measure_dir_bytes(&sub.path()).unwrap_or(0));
                }
            }
        } else {
            total = total.saturating_add(measure_dir_bytes(&path1).unwrap_or(0));
        }
    }
    total
}

pub fn probe_refresh_home(root_partition: &str) -> RefreshHomeProbe {
    let mut res = RefreshHomeProbe {
        root_partition: root_partition.to_string(),
        ..Default::default()
    };
    if root_partition.trim().is_empty() {
        res.error = "No root partition specified.".to_string();
        return res;
    }

    let lsblk_fs = run_cmd_stdout("lsblk", &["-no", "FSTYPE", root_partition]);
    let fs_type = if !lsblk_fs.trim().is_empty() {
        lsblk_fs.trim().to_lowercase()
    } else {
        run_cmd_stdout("blkid", &["-o", "value", "-s", "TYPE", root_partition])
            .trim()
            .to_lowercase()
    };
    res.root_fs = fs_type.clone();
    res.root_total_bytes = run_cmd_stdout("lsblk", &["-b", "-no", "SIZE", root_partition])
        .trim()
        .parse::<u64>()
        .unwrap_or(0);

    if fs_type == "crypto_luks" {
        res.error = format!(
            "Partition {root_partition} is encrypted (crypto_LUKS) and cannot be refreshed in-place."
        );
        return res;
    }
    if !matches!(fs_type.as_str(), "btrfs" | "ext4" | "ext3" | "xfs") {
        res.error = format!(
            "Partition {root_partition} uses unsupported filesystem '{}'. Choose an ext4 or btrfs Root partition.",
            if fs_type.is_empty() { "unknown" } else { &fs_type }
        );
        return res;
    }

    if !nix::unistd::geteuid().is_root() {
        res.error = "Root privileges required to inspect /home usage inside unmounted partition."
            .to_string();
        return res;
    }

    let existing_mnt = run_cmd_stdout(
        "findmnt",
        &["-n", "--first-only", "-o", "TARGET", root_partition],
    )
    .lines()
    .next()
    .map(str::trim)
    .unwrap_or("")
    .to_string();
    // For Btrfs we want the top-level subvolume (`subvolid=5`) so `@home` is always visible.
    let need_temp_mount = existing_mnt.is_empty() || fs_type == "btrfs";
    let tmp_mnt = PathBuf::from(format!(
        "/run/parch-probe-refresh-home-{}",
        std::process::id()
    ));
    let (mount_root, mounted_here) = if !need_temp_mount {
        (PathBuf::from(existing_mnt), false)
    } else {
        if fs::create_dir_all(&tmp_mnt).is_err() {
            res.error = format!("Could not prepare temporary mountpoint for {root_partition}.");
            return res;
        }
        let _ = Command::new("umount").arg(&tmp_mnt).output();
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let primary_opts = if fs_type == "btrfs" {
            "ro,subvolid=5"
        } else {
            "ro"
        };
        let mut ok = Command::new("mount")
            .args(["-o", primary_opts, root_partition, &tmp_s])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok && fs_type == "btrfs" && !existing_mnt.is_empty() {
            // If another Btrfs subvolume is already mounted read-write, match RW options for subvolid=5.
            ok = Command::new("mount")
                .args(["-o", "subvolid=5", root_partition, &tmp_s])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        }
        if !ok {
            res.error = format!("Could not mount {root_partition} read-only to inspect /home.");
            return res;
        }
        (tmp_mnt.clone(), true)
    };

    if fs_type == "btrfs" {
        let m_s = mount_root.to_string_lossy().to_string();
        let out = run_cmd_stdout("btrfs", &["filesystem", "usage", "-b", &m_s]);
        for line in out.lines() {
            if let Some(rest) = line.trim().strip_prefix("Used:") {
                if let Some(bytes) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    res.root_used_bytes = bytes;
                    break;
                }
            }
        }
    } else {
        let m_s = mount_root.to_string_lossy().to_string();
        let df_out = run_cmd_stdout("df", &["-B1", "--output=used", &m_s]);
        if let Some(bytes) = df_out
            .lines()
            .nth(1)
            .and_then(|l| l.trim().parse::<u64>().ok())
        {
            res.root_used_bytes = bytes;
        }
    }

    if let Some((subpath, full_home)) = detect_refresh_home_subpath(&mount_root, &fs_type) {
        res.has_home_dir = true;
        res.home_source_subpath = subpath;
        let used = measure_refresh_home_data_bytes(&full_home);
        res.home_used_bytes = used;
        res.min_recommended_home_bytes = recommended_home_partition_bytes(used);
    } else {
        res.has_home_dir = false;
        res.error = format!("No /home or @home directory found inside {root_partition} to move.");
    }

    if mounted_here {
        let _ = Command::new("umount").arg(&mount_root).output();
    }

    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_recommended_home_partition_bytes_has_headroom_and_floor() {
        let gib = 1024 * 1024 * 1024;
        // Empty or small /home still recommends at least 2 GiB
        assert_eq!(recommended_home_partition_bytes(0), 2 * gib);
        assert_eq!(recommended_home_partition_bytes(500 * 1024 * 1024), 2 * gib);
        // 10 GiB /home -> 10 * 1.25 + 1 GiB = 13.5 GiB
        assert_eq!(
            recommended_home_partition_bytes(10 * gib),
            13 * gib + gib / 2
        );
    }

    #[test]
    fn test_detect_refresh_home_subpath_btrfs_and_ext4() {
        let tmp = std::env::temp_dir().join(format!("parch_home_sub_{}", std::process::id()));
        fs::create_dir_all(tmp.join("@home/alireza")).expect("test operation failed");
        fs::create_dir_all(tmp.join("home")).expect("test operation failed");

        let found_btrfs =
            detect_refresh_home_subpath(&tmp, "btrfs").expect("test operation failed");
        assert_eq!(found_btrfs.0, "@home");

        let _ = fs::remove_dir_all(&tmp);

        let tmp2 = std::env::temp_dir().join(format!("parch_home_ext4_{}", std::process::id()));
        fs::create_dir_all(tmp2.join("home/user1")).expect("test operation failed");
        let found_ext4 = detect_refresh_home_subpath(&tmp2, "ext4").expect("test operation failed");
        assert_eq!(found_ext4.0, "home");

        let _ = fs::remove_dir_all(&tmp2);
    }

    #[test]
    fn test_measure_refresh_home_data_bytes_skips_caches_configs_and_local() {
        let tmp = std::env::temp_dir().join(format!("parch_home_measure_{}", std::process::id()));
        fs::create_dir_all(tmp.join("alireza/Documents")).expect("test operation failed");
        fs::create_dir_all(tmp.join("alireza/.cache")).expect("test operation failed");
        fs::create_dir_all(tmp.join("alireza/.config")).expect("test operation failed");
        fs::create_dir_all(tmp.join("alireza/.local/share")).expect("test operation failed");
        fs::create_dir_all(tmp.join("lost+found")).expect("test operation failed");

        fs::write(tmp.join("alireza/Documents/notes.bin"), vec![b'a'; 8192])
            .expect("test operation failed");
        fs::write(tmp.join("alireza/.cache/big.bin"), vec![b'b'; 200_000])
            .expect("test operation failed");
        fs::write(tmp.join("alireza/.config/cfg.bin"), vec![b'c'; 50_000])
            .expect("test operation failed");
        fs::write(tmp.join("alireza/.local/share/db.bin"), vec![b'd'; 100_000])
            .expect("test operation failed");
        fs::write(tmp.join("lost+found/orphans"), vec![b'e'; 90_000])
            .expect("test operation failed");

        let measured = measure_refresh_home_data_bytes(&tmp);
        assert!(
            (8192..32768).contains(&measured),
            "expected only Documents/notes.bin (~8-12 KiB), got {measured} bytes"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_is_pci_display_class() {
        assert!(is_pci_display_class("0x030000")); // VGA compatible
        assert!(is_pci_display_class("0x030200")); // 3D controller (NVIDIA Optimus)
        assert!(is_pci_display_class("0x038000")); // Display controller
        assert!(!is_pci_display_class("0x020000")); // Ethernet controller
        assert!(!is_pci_display_class(""));
    }
}
