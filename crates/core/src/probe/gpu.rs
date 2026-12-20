use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::process::Command;

use super::{SYSFS_DRM, SYSFS_PCI, TURING_MIN_DEVICE_ID};
use crate::model::{GpuDevice, NvidiaSupport};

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

pub(crate) fn run_cmd_stdout(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub(crate) fn run_cmd_stdout_any_status(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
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
