mod disks;
mod gpu;
mod lvm;
mod mdadm;
mod migration;
#[cfg(test)]
mod tests;

use disks::detect_windows_installed;
pub use disks::probe_disks;
pub(crate) use disks::probe_disks_with_mode;
pub(super) use gpu::run_cmd_stdout;
pub use gpu::{classify_nvidia_device_id, is_pci_display_class, probe_gpus};
pub use lvm::probe_lvm;
pub(crate) use lvm::probe_lvm_with_mode;
pub use mdadm::probe_raid_arrays;
pub use migration::{
    detect_refresh_home_subpath, measure_refresh_home_data_bytes, migration_folder_names,
    probe_refresh_home, probe_refresh_home_read_only, recommended_home_partition_bytes,
    scan_migration_candidates, scan_migration_candidates_read_only, MIN_SPLIT_REFRESH_ROOT_MIB,
};

use std::collections::BTreeSet;
use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;
use toml::Value;

use crate::config::{get_bool, get_f64};
use crate::model::{CheckResult, CheckStatus, SystemProbe};

const SYSFS_DRM: &str = "/sys/class/drm";
const SYSFS_PCI: &str = "/sys/bus/pci/devices";
const SYSFS_POWER: &str = "/sys/class/power_supply";
const SYSFS_EFI: &str = "/sys/firmware/efi";
const EFI_VARS_DIR: &str = "/sys/firmware/efi/efivars";
const TURING_MIN_DEVICE_ID: u32 = 0x1E00;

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
    let mut saw_mains = false;
    let mut any_mains_online = false;
    let mut battery_on_ac: Option<bool> = None;
    let mut battery_pct_sum: u64 = 0;
    let mut battery_pct_count: u64 = 0;

    let Ok(entries) = fs::read_dir(SYSFS_POWER) else {
        return (false, Some(true), None);
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        let scope = fs::read_to_string(dir.join("scope"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if scope == "device" {
            continue;
        }
        let ptype = fs::read_to_string(dir.join("type"))
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        if ptype == "mains" {
            let online = fs::read_to_string(dir.join("online")).unwrap_or_default();
            match online.trim() {
                "1" => {
                    saw_mains = true;
                    any_mains_online = true;
                }
                "0" => {
                    saw_mains = true;
                }
                _ => {}
            }
        } else if ptype == "battery" {
            has_battery = true;
            if let Ok(cap) = fs::read_to_string(dir.join("capacity")) {
                if let Ok(val) = cap.trim().parse::<u8>() {
                    battery_pct_sum += val as u64;
                    battery_pct_count += 1;
                }
            }
            let status = fs::read_to_string(dir.join("status"))
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if status == "discharging" {
                battery_on_ac = Some(false);
            } else if matches!(status.as_str(), "charging" | "full" | "not charging")
                && battery_on_ac.is_none()
            {
                battery_on_ac = Some(true);
            }
        }
    }

    let on_ac = if saw_mains {
        Some(any_mains_online)
    } else if battery_on_ac.is_some() {
        battery_on_ac
    } else if !has_battery {
        Some(true)
    } else {
        None
    };
    let battery_pct = (battery_pct_count > 0).then(|| (battery_pct_sum / battery_pct_count) as u8);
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

    let smart_vals: Vec<bool> = disks
        .iter()
        .filter(|d| !d.is_live_media)
        .filter_map(|d| d.smart_healthy)
        .collect();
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

fn probe_system_with_mode(cfg: &Value, read_only: bool) -> SystemProbe {
    let is_uefi = Path::new(SYSFS_EFI).is_dir();
    let secure_boot_enabled = detect_secure_boot(is_uefi);
    let total_ram_bytes = detect_total_ram_bytes();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let (has_battery, on_ac_power, battery_percent) = detect_power_supply();
    let internet_connected = detect_internet();
    let (gpus, has_hybrid_gpu, nvidia_support) = probe_gpus();
    let disks = probe_disks_with_mode(read_only);
    let raid_arrays = probe_raid_arrays();
    let (lvm_pvs, lvm_vgs, lvm_lvs) = probe_lvm_with_mode(read_only);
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

pub fn probe_system(cfg: &Value) -> SystemProbe {
    probe_system_with_mode(cfg, false)
}

/// Hardware probe used by `--dry-run` paths.
///
/// Preserves read-only hardware/filesystem inspection (sysfs, lsblk, findmnt,
/// non-mutating filesystem info modes, read-only/no-lock LVM metadata reports,
/// RAID reports, and no-cache blkid) but never mounts filesystems, unmounts
/// existing mounts, creates temporary mount directories, or invokes SMART
/// (which can wake standby disks). Filesystem probes that require mounting are
/// skipped.
pub fn probe_system_read_only(cfg: &Value) -> SystemProbe {
    probe_system_with_mode(cfg, true)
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
