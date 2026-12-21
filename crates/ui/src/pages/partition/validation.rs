use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::collections::BTreeMap;

use super::PartitionPage;
use crate::{format_mib, InstallerState, SharedState};
use parch_installer_core::config::{get_f64, get_u64};
use parch_installer_core::disk::effective_swap_mib;
use parch_installer_core::model::{BootloaderBackend, PartitionMode, StoragePlan};

impl PartitionPage {
    pub fn validate(&self, state: &SharedState) -> Result<(), String> {
        self.sync_targets(state);
        let st = state.borrow();
        let sp = &st.request.storage;
        let target_uefi = st.request.parch.effective_target_uefi(&st.probe);
        match sp.mode {
            PartitionMode::Erase => self.validate_erase(&st, sp, target_uefi),
            PartitionMode::Alongside => self.validate_alongside(&st, sp, target_uefi),
            PartitionMode::Refresh => self.validate_refresh(&st, sp, target_uefi),
            PartitionMode::Manual => self.validate_manual(&st, sp, target_uefi),
        }
    }

    fn validate_erase(
        &self,
        st: &InstallerState,
        sp: &StoragePlan,
        target_uefi: bool,
    ) -> Result<(), String> {
        if sp.target_disk.is_empty() && !sp.raid_enabled {
            return Err("Please select an eligible target disk before continuing.".into());
        }
        if sp.encrypt && !sp.luks_use_tpm2 && sp.luks_passphrase.chars().count() < 4 {
            return Err("LUKS encryption passphrase must be at least 4 characters.".into());
        }
        if sp.encrypt && sp.luks_use_tpm2 && !parch_installer_core::disk::tpm2_available() {
            return Err(
                "No TPM2 device (/dev/tpmrm0 or /dev/tpm0) detected. Disable TPM2 unlock or enter a passphrase."
                    .into(),
            );
        }
        let use_raid = super::raid::raid_plan_active(sp);
        if super::raid::validate_erase_raid(st, sp)? {
            return Ok(());
        }
        let will_need_lvm = sp.erase_use_lvm
            || ((sp.erase_separate_home || sp.swap_mode.is_partition())
                && (sp.encrypt || use_raid));
        if will_need_lvm {
            parch_installer_core::disk::validate_lvm_vg_name(&sp.erase_vg_name)
                .map_err(|e| format!("{e:#}"))?;
        }
        let efi_mib = if target_uefi {
            get_u64(&st.cfg, "partition", "efi_size_mib", 512)
        } else {
            0
        };
        let phys_swap_mib = if sp.swap_mode.is_partition() {
            effective_swap_mib(sp.swap_mode, sp.swap_size_mib, st.probe.total_ram_bytes)
        } else {
            0
        };
        let boot_mib = if target_uefi
            && ((st.request.parch.bootloader == BootloaderBackend::Refind
                && (sp.encrypt || will_need_lvm || use_raid))
                || (sp.encrypt && sp.luks_use_tpm2))
        {
            1024
        } else {
            0
        };
        let disk_mib = if use_raid {
            super::raid::usable_raid_disk_mib(st, sp, efi_mib, boot_mib)
        } else {
            st.probe
                .disks
                .iter()
                .find(|d| d.path == sp.target_disk)
                .map(|d| d.size_bytes / (1024 * 1024))
                .unwrap_or(0)
        };
        if sp.erase_separate_home {
            let root_req = sp.erase_root_size_mib.max(12_288);
            let min_req = efi_mib + boot_mib + phys_swap_mib + root_req + 4096;
            if disk_mib > 0 && disk_mib < min_req {
                return Err(format!(
                            "Disk {} ({}) is too small for a {} Root + separate /home partition layout (needs at least {}).",
                            sp.target_disk,
                            format_mib(disk_mib),
                            format_mib(root_req),
                            format_mib(min_req)
                        ));
            }
        } else if sp.swap_mode.is_partition() {
            let min_req = efi_mib + boot_mib + phys_swap_mib + 8192;
            if disk_mib > 0 && disk_mib < min_req {
                return Err(format!(
                            "Disk {} ({}) is too small for a {} swap partition plus root installation (needs at least {}).",
                            sp.target_disk,
                            format_mib(disk_mib),
                            format_mib(phys_swap_mib),
                            format_mib(min_req)
                        ));
            }
        } else {
            let min_sys_mib =
                (get_f64(&st.cfg, "partition", "min_disk_gib", 15.0) * 1024.0).round() as u64;
            let min_req = (efi_mib + boot_mib + 6144).max(min_sys_mib);
            if disk_mib > 0 && disk_mib < min_req {
                return Err(format!(
                    "Disk {} ({}) is too small for installation (needs at least {}).",
                    sp.target_disk,
                    format_mib(disk_mib),
                    format_mib(min_req)
                ));
            }
        }
        Ok(())
    }

    fn validate_alongside(
        &self,
        st: &InstallerState,
        sp: &StoragePlan,
        target_uefi: bool,
    ) -> Result<(), String> {
        let Some(ref al) = sp.alongside else {
            return Err(
                "No eligible OS partition or free space available for Dual-Boot Alongside.".into(),
            );
        };
        if target_uefi && al.efi_partition.is_empty() {
            return Err("Dual-Boot on UEFI requires an existing EFI System Partition (or create one in Manual mode).".into());
        }
        let imp = self.imp();
        if let Some(opt) = imp
            .alongside_options
            .borrow()
            .get(imp.alongside_target_row.selected() as usize)
        {
            if opt.mbr_slots_full {
                return Err(format!(
                            "Disk {} uses MBR (DOS) and already has 4/4 primary partition entries. Switch to Manual mode to delete a primary partition or create Extended/Logical partitions.",
                            opt.disk.path
                        ));
            }
            if opt.hibernated {
                return Err("Selected Windows NTFS partition is hibernated or uses Fast Startup. Boot into Windows and shut down fully (shutdown /s /t 0) before shrinking it.".into());
            }
            if !target_uefi
                && (st.request.parch.bootloader == BootloaderBackend::Grub || !st.probe.is_uefi)
                && opt.disk.partition_table.eq_ignore_ascii_case("gpt")
            {
                let has_bg = opt.disk.partitions.iter().any(|p| {
                    p.part_type
                        .eq_ignore_ascii_case("21686148-6449-6e6f-744e-656564454649")
                        || p.flags.iter().any(|f| f == "bios_grub")
                });
                if !has_bg {
                    return Err(format!(
                                "Legacy BIOS GRUB on GPT disk {} requires a small partition with the 'bios_grub' flag. Switch to Manual mode to create one.",
                                opt.disk.path
                            ));
                }
            }
        }
        Ok(())
    }

    fn validate_refresh(
        &self,
        st: &InstallerState,
        sp: &StoragePlan,
        target_uefi: bool,
    ) -> Result<(), String> {
        if sp.refresh_root_partition.is_empty() {
            return Err("Please select the existing Root partition to refresh.".into());
        }
        let root_fs = st
            .probe
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == sp.refresh_root_partition)
            .map(|p| p.fs_type.to_lowercase())
            .unwrap_or_default();
        if root_fs == "crypto_luks" {
            return Err(format!(
                        "Partition {} is encrypted (crypto_LUKS) and cannot be refreshed in-place. Use Erase Disk or Manual Partitions to format or replace it.",
                        sp.refresh_root_partition
                    ));
        }
        if !matches!(root_fs.as_str(), "btrfs" | "ext4" | "ext3" | "ext2") {
            return Err(format!(
                        "Partition {} uses '{}' and cannot be refreshed as Linux Root (select a Btrfs or ext4/3/2 Linux root partition).",
                        sp.refresh_root_partition,
                        if root_fs.is_empty() { "unformatted" } else { &root_fs }
                    ));
        }
        if !sp.refresh_home_partition.is_empty()
            && sp.refresh_home_partition == sp.refresh_root_partition
        {
            return Err(
                "Separate /home partition cannot be the same as the Root (/) partition.".into(),
            );
        }
        if target_uefi {
            if sp.refresh_efi_partition.is_empty() {
                return Err("UEFI Refresh mode requires selecting the existing EFI System Partition (/boot/efi).".into());
            }
            let efi_fs = st
                .probe
                .disks
                .iter()
                .flat_map(|d| d.partitions.iter())
                .find(|p| p.path == sp.refresh_efi_partition)
                .map(|p| p.fs_type.to_lowercase())
                .unwrap_or_default();
            if !matches!(efi_fs.as_str(), "fat32" | "vfat") {
                return Err(format!(
                    "Selected EFI partition {} must use FAT32 (currently '{}').",
                    sp.refresh_efi_partition, efi_fs
                ));
            }
        } else if (st.request.parch.bootloader == BootloaderBackend::Grub || !st.probe.is_uefi)
            && !sp.target_disk.is_empty()
        {
            if let Some(d) = st.probe.disks.iter().find(|d| d.path == sp.target_disk) {
                if d.partition_table.eq_ignore_ascii_case("gpt") {
                    let has_bg = d.partitions.iter().any(|p| {
                        p.part_type
                            .eq_ignore_ascii_case("21686148-6449-6e6f-744e-656564454649")
                            || p.flags.iter().any(|f| f == "bios_grub")
                    });
                    if !has_bg {
                        return Err(format!(
                                    "Legacy BIOS GRUB on GPT disk {} requires a 'bios_grub' partition. Create one in Manual mode.",
                                    d.path
                                ));
                    }
                }
            }
        }
        let imp = self.imp();
        if sp.refresh_home_partition.is_empty() {
            if imp.refresh_migrate_home_row.is_active() {
                if imp.refresh_home_probing.borrow().is_some() {
                    return Err(
                        "Still checking /home data size and free disk space. Please wait a moment."
                            .into(),
                    );
                }
                if !imp.refresh_home_feasible.get() {
                    let reason = imp.refresh_home_status_reason.borrow().clone();
                    return Err(if reason.is_empty() {
                        "Cannot move /home to a separate partition: check free space and /home size.".into()
                    } else {
                        reason
                    });
                }
                if sp.refresh_home_migration.is_none() {
                    return Err("No valid target partition or free space selected to create a new /home partition.".into());
                }
                if let Some(opt) = imp
                    .refresh_home_targets
                    .borrow()
                    .get(imp.refresh_home_target_row.selected() as usize)
                {
                    if opt.mbr_slots_full {
                        return Err(format!(
                                    "Disk {} uses MBR (DOS) and already has 4/4 primary partition entries. Create /home inside an Extended partition in Manual mode.",
                                    opt.disk.path
                                ));
                    }
                    if opt.hibernated {
                        return Err("Selected Windows NTFS partition is hibernated or uses Fast Startup. Shut down Windows fully before shrinking it.".into());
                    }
                }
            } else if root_fs != "btrfs" {
                return Err("Refresh mode on ext4 requires selecting an existing separate /home partition or enabling 'Move /home to a New Separate Partition'.".into());
            }
        }
        Ok(())
    }

    fn validate_manual(
        &self,
        st: &InstallerState,
        sp: &StoragePlan,
        target_uefi: bool,
    ) -> Result<(), String> {
        let Some(ref manual) = sp.manual else {
            return Err(
                "Please assign or create a partition mounted at Root (/) in Manual mode.".into(),
            );
        };
        if manual.root_partition.is_empty() {
            return Err(
                "Please assign or create a partition mounted at Root (/) in Manual mode.".into(),
            );
        }
        if target_uefi && manual.efi_partition.is_empty() {
            return Err(
                "UEFI installation requires a FAT32 partition mounted at /boot/efi.".into(),
            );
        }
        let mut seen_mps: BTreeMap<String, String> = BTreeMap::new();
        let mut root_disk = String::new();
        for slots in self.imp().disk_slots.borrow().values() {
            for s in slots {
                if s.is_free {
                    continue;
                }
                if s.mountpoint == "/" {
                    root_disk = s.disk_path.clone();
                }
                if s.mountpoint.is_empty() {
                    continue;
                }
                if let Some(prev_part) =
                    seen_mps.insert(s.mountpoint.clone(), s.partition_path.clone())
                {
                    return Err(format!(
                        "Duplicate mountpoint '{}' assigned to both {} and {}.",
                        s.mountpoint, prev_part, s.partition_path
                    ));
                }
                let fs_l = s.filesystem.to_lowercase();
                if s.mountpoint == "/boot/efi" && !matches!(fs_l.as_str(), "fat32" | "vfat") {
                    return Err(format!(
                        "EFI System Partition {} must use FAT32 filesystem (currently '{}').",
                        s.partition_path, s.filesystem
                    ));
                }
                if s.mountpoint == "/" && !matches!(fs_l.as_str(), "btrfs" | "ext4") {
                    return Err(format!(
                        "Root partition {} must use Btrfs or ext4 filesystem (currently '{}').",
                        s.partition_path, s.filesystem
                    ));
                }
                if s.mountpoint == "/boot"
                    && !matches!(fs_l.as_str(), "ext4" | "ext3" | "ext2" | "btrfs")
                {
                    return Err(format!(
                        "Boot partition {} must use ext4 or Btrfs filesystem (currently '{}').",
                        s.partition_path, s.filesystem
                    ));
                }
                if s.mountpoint == "/home"
                    && !matches!(fs_l.as_str(), "ext4" | "ext3" | "ext2" | "btrfs" | "xfs")
                {
                    return Err(format!(
                        "Home partition {} must use a Linux filesystem (currently '{}').",
                        s.partition_path, s.filesystem
                    ));
                }
                if s.mountpoint == "swap" && !matches!(fs_l.as_str(), "linux-swap" | "swap") {
                    return Err(format!(
                        "Swap partition {} must use linux-swap filesystem (currently '{}').",
                        s.partition_path, s.filesystem
                    ));
                }
                if s.format_pending || s.is_new {
                    continue;
                }
                if fs_l == "crypto_luks" || fs_l == "unformatted" {
                    return Err(format!(
                                "Partition {} ({}) uses '{}' and cannot be mounted at '{}' without formatting. Open Edit on that partition and enable 'Format Partition' (or Delete and recreate it).",
                                s.partition_path, s.mountpoint, s.filesystem, s.mountpoint
                            ));
                }
                if s.mountpoint == "/"
                    && !matches!(fs_l.as_str(), "btrfs" | "ext4" | "ext3" | "ext2")
                {
                    return Err(format!(
                                "Root partition {} has filesystem '{}' which cannot be mounted as Linux '/' without formatting. Enable 'Format Partition' in Edit.",
                                s.partition_path, s.filesystem
                            ));
                }
            }
        }

        if !target_uefi
            && (st.request.parch.bootloader == BootloaderBackend::Grub || !st.probe.is_uefi)
            && !root_disk.is_empty()
        {
            let root_is_gpt = self
                .imp()
                .disk_tables
                .borrow()
                .get(&root_disk)
                .is_some_and(|tbl| tbl.eq_ignore_ascii_case("gpt"));
            if root_is_gpt {
                let has_bios_grub_slot = self
                    .imp()
                    .disk_slots
                    .borrow()
                    .get(&root_disk)
                    .is_some_and(|slots| {
                        slots
                            .iter()
                            .any(|s| !s.is_free && s.flags.iter().any(|f| f == "bios_grub"))
                    });
                if !has_bios_grub_slot {
                    return Err(format!(
                                "Legacy BIOS GRUB on GPT disk {root_disk} requires a small (e.g. 32 MiB) unformatted partition with the 'bios_grub' flag. Create one in Manual mode, or use an MBR (DOS) partition table."
                            ));
                }
            }
        }
        Ok(())
    }
}
