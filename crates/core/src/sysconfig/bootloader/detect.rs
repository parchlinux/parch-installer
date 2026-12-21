use std::fs;
use std::path::Path;
use std::process::Command;

use super::super::which_exists;
use crate::disk::{MountContext, PreparedTarget};
use crate::model::{InstallRequest, SystemProbe};

fn is_foreign_efi_dir_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.starts_with('.')
        && !matches!(
            lower.as_str(),
            "refind"
                | "boot"
                | "tools"
                | "parch"
                | "parchlinux"
                | "dell"
                | "hp"
                | "hewlett-packard"
                | "lenovo"
                | "asus"
                | "acer"
                | "msi"
                | "gigabyte"
                | "insyde"
                | "phoenix"
                | "ami"
                | "updatecapsule"
                | "system volume information"
                | "recovery"
        )
}

fn dir_contains_efi_file(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if dir_contains_efi_file(&path) {
                return true;
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("efi"))
        {
            return true;
        }
    }
    false
}

pub(in crate::sysconfig) fn has_other_efi_bootloader(ctx: &MountContext) -> bool {
    let efi_dir = ctx.target_root.join("boot/efi/EFI");
    let Ok(entries) = fs::read_dir(efi_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let p = entry.path();
        if !p.is_dir() {
            return false;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            return false;
        };
        if !is_foreign_efi_dir_name(&name) {
            return false;
        }
        // Ignore empty systemd/Linux capsule directory often created with no foreign OS present.
        if name.eq_ignore_ascii_case("linux") && !dir_contains_efi_file(&p) {
            return false;
        }
        true
    })
}

fn same_block_dev(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub(in crate::sysconfig) fn os_prober_output_has_other_os(
    output: &str,
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    let live_disks: Vec<&str> = probe
        .disks
        .iter()
        .filter(|d| d.is_live_media && !d.path.is_empty())
        .map(|d| d.path.as_str())
        .collect();
    let target_erased_disk = (request.storage.mode == crate::model::PartitionMode::Erase
        && !request.storage.target_disk.is_empty())
    .then_some(request.storage.target_disk.as_str());

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dev_part = trimmed.split(':').next().unwrap_or("").trim();
        let (base_part, efi_subpath) = match dev_part.split_once('@') {
            Some((p, sub)) => (p, Some(sub)),
            None => (dev_part, None),
        };
        if base_part.starts_with("/dev/sr")
            || base_part.starts_with("/dev/loop")
            || base_part.starts_with("/dev/zram")
            || base_part.starts_with("/dev/fd")
        {
            continue;
        }
        let parent_disk = crate::disk::parent_disk_path(base_part);
        if live_disks
            .iter()
            .any(|ld| same_block_dev(base_part, ld) || same_block_dev(&parent_disk, ld))
        {
            continue;
        }
        if let Some(erased) = target_erased_disk {
            if same_block_dev(base_part, erased) || same_block_dev(&parent_disk, erased) {
                continue;
            }
        }
        if !prepared.root_partition.is_empty() {
            let root_match = same_block_dev(base_part, &prepared.root_partition)
                || (!prepared.lvm_vg_name.is_empty()
                    && same_block_dev(
                        base_part,
                        &format!(
                            "/dev/mapper/{}-{}",
                            prepared.lvm_vg_name.replace('-', "--"),
                            prepared
                                .root_partition
                                .rsplit('/')
                                .next()
                                .unwrap_or("root")
                                .replace('-', "--")
                        ),
                    ));
            if root_match {
                continue;
            }
        }
        if same_block_dev(base_part, &prepared.boot_partition)
            || same_block_dev(base_part, &prepared.home_partition)
            || same_block_dev(base_part, &prepared.swap_partition)
            || same_block_dev(base_part, &prepared.luks_backing_partition)
        {
            continue;
        }
        if let Some(sub) = efi_subpath {
            let sub_low = sub.to_ascii_lowercase();
            if sub_low.starts_with("/efi/refind/")
                || sub_low.starts_with("/efi/boot/")
                || sub_low.starts_with("/efi/parch/")
                || sub_low.starts_with("/efi/parchlinux/")
            {
                continue;
            }
        }
        return true;
    }
    false
}

fn os_prober_detects_other_os(
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    if !which_exists("os-prober") {
        return false;
    }
    let Ok(out) = Command::new("os-prober").output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    os_prober_output_has_other_os(&text, request, prepared, probe)
}

fn detect_other_btrfs_linux_os(
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    if probe.disks.is_empty() || !nix::unistd::geteuid().is_root() {
        return false;
    }
    let target_erased_disk = (request.storage.mode == crate::model::PartitionMode::Erase
        && !request.storage.target_disk.is_empty())
    .then_some(request.storage.target_disk.as_str());

    let mnt_dir = std::path::PathBuf::from(format!(
        "/tmp/parch-probe-other-btrfs-{}",
        std::process::id()
    ));

    for disk in &probe.disks {
        if disk.is_live_media {
            continue;
        }
        if let Some(erased) = target_erased_disk {
            if same_block_dev(&disk.path, erased) {
                continue;
            }
        }
        for part in &disk.partitions {
            if !part.fs_type.eq_ignore_ascii_case("btrfs") {
                continue;
            }
            if same_block_dev(&part.path, &prepared.root_partition)
                || same_block_dev(&part.path, &prepared.boot_partition)
                || same_block_dev(&part.path, &prepared.home_partition)
                || same_block_dev(&part.path, &prepared.swap_partition)
                || same_block_dev(&part.path, &prepared.luks_backing_partition)
            {
                continue;
            }
            if fs::create_dir_all(&mnt_dir).is_err() {
                continue;
            }
            let mnt_s = mnt_dir.to_string_lossy().to_string();
            let _ = Command::new("umount").arg(&mnt_s).output();
            let mounted = Command::new("mount")
                .args(["-o", "ro,subvol=@", &part.path, &mnt_s])
                .output()
                .is_ok_and(|o| o.status.success());
            let found = if mounted {
                let has_os_release = mnt_dir.join("etc/os-release").is_file()
                    || mnt_dir.join("usr/lib/os-release").is_file();
                let has_kernel_or_grub = mnt_dir.join("boot/grub/grub.cfg").is_file()
                    || fs::read_dir(mnt_dir.join("boot"))
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|e| {
                            e.file_name()
                                .to_str()
                                .is_some_and(|n| n.starts_with("vmlinuz-"))
                        });
                has_os_release && has_kernel_or_grub
            } else {
                false
            };
            if mounted {
                let _ = Command::new("umount").arg(&mnt_s).output();
            }
            let _ = fs::remove_dir(&mnt_dir);
            if found {
                return true;
            }
        }
    }
    false
}

fn detect_multiple_oses(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
    bootloader_name: &str,
) -> bool {
    if ctx.dry_run {
        return request.storage.mode == crate::model::PartitionMode::Alongside
            || (probe.windows_detected
                && request.storage.mode != crate::model::PartitionMode::Erase);
    }
    let other_efi = has_other_efi_bootloader(ctx);
    let other_probed = os_prober_detects_other_os(request, prepared, probe);
    let other_btrfs = detect_other_btrfs_linux_os(request, prepared, probe);
    let multi_os = other_efi || other_probed || other_btrfs;
    if multi_os {
        ctx.log(&format!(
            "Multiple OSes detected (efi={other_efi}, os_prober={other_probed}, btrfs_subvol={other_btrfs}) for {bootloader_name}."
        ));
    }
    multi_os
}

pub(in crate::sysconfig) fn resolve_refind_timeout(
    configured_timeout_s: u64,
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
) -> i64 {
    let dual_timeout = configured_timeout_s.max(1) as i64;
    if detect_multiple_oses(request, probe, prepared, ctx, "rEFInd") {
        ctx.log(&format!("Keeping rEFInd timeout at {dual_timeout}s."));
        dual_timeout
    } else {
        // In rEFInd, timeout -1 boots the default entry immediately unless a key is pressed,
        // whereas timeout 0 disables auto-boot and waits forever at the menu.
        ctx.log("Single OS detected: setting rEFInd timeout to -1 (immediate boot).");
        -1
    }
}

pub(in crate::sysconfig) fn resolve_grub_timeout(
    configured_timeout_s: u64,
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
) -> u64 {
    let dual_timeout = configured_timeout_s.max(1);
    if detect_multiple_oses(request, probe, prepared, ctx, "GRUB") {
        ctx.log(&format!("Keeping GRUB timeout at {dual_timeout}s (menu)."));
        dual_timeout
    } else {
        ctx.log("Single OS detected: setting GRUB_TIMEOUT=0 (immediate boot).");
        0
    }
}
