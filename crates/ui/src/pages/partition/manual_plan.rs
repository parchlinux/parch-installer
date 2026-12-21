use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::PartitionPage;
use crate::InstallerState;
use parch_installer_core::disk::{parent_disk_path, sanitize_md_name};
use parch_installer_core::model::{
    FilesystemType, ManualLvmOp, ManualPartitionConfig, ManualRaidOp,
};

impl PartitionPage {
    pub(super) fn sync_manual_plan(&self, st: &mut InstallerState, is_uefi: bool) {
        let imp = self.imp();
        let manual = self.build_manual_plan();
        self.update_manual_lvm_raid_summary(st);
        let checklist = Self::manual_readiness_summary(&manual, is_uefi);
        imp.manual_check_row.set_subtitle(&checklist);

        st.request.storage.target_disk = if manual.root_partition.is_empty() {
            String::new()
        } else {
            parent_disk_path(&manual.root_partition)
        };
        st.request.storage.filesystem = manual.root_filesystem;
        st.request.storage.manual = Some(manual);
    }

    fn build_manual_plan(&self) -> ManualPartitionConfig {
        let imp = self.imp();
        let mut manual = ManualPartitionConfig::default();
        for slots in imp.disk_slots.borrow().values() {
            for s in slots {
                if s.is_free {
                    continue;
                }
                match s.mountpoint.as_str() {
                    "/" => {
                        manual.root_partition = s.partition_path.clone();
                        manual.root_filesystem = if s.filesystem.to_lowercase().starts_with("ext") {
                            FilesystemType::Ext4
                        } else {
                            FilesystemType::Btrfs
                        };
                        manual.format_root = s.format_pending || s.is_new;
                    }
                    "/boot" => {
                        manual.boot_partition = s.partition_path.clone();
                        manual.format_boot = s.format_pending || s.is_new;
                    }
                    "/boot/efi" => {
                        manual.efi_partition = s.partition_path.clone();
                        manual.format_efi = s.format_pending || s.is_new;
                    }
                    "/home" => {
                        manual.home_partition = s.partition_path.clone();
                        manual.format_home = s.format_pending || s.is_new;
                    }
                    "swap" => {
                        manual.swap_partition = s.partition_path.clone();
                    }
                    _ => {}
                }
            }
        }
        for (mp, (lv_path, fs_s)) in imp.manual_lv_mounts.borrow().iter() {
            match mp.as_str() {
                "/" => {
                    manual.root_partition = lv_path.clone();
                    manual.root_filesystem = if fs_s == "ext4" {
                        FilesystemType::Ext4
                    } else {
                        FilesystemType::Btrfs
                    };
                    manual.format_root = false;
                }
                "/home" => {
                    manual.home_partition = lv_path.clone();
                    manual.format_home = false;
                }
                "swap" => {
                    manual.swap_partition = lv_path.clone();
                }
                _ => {}
            }
        }
        manual
    }

    fn update_manual_lvm_raid_summary(&self, st: &InstallerState) {
        let imp = self.imp();
        let mut lvm_raid_parts = Vec::new();
        for arr in &st.probe.raid_arrays {
            lvm_raid_parts.push(format!("{} ({})", arr.path, arr.level));
        }
        for vg in &st.probe.lvm_vgs {
            lvm_raid_parts.push(format!("VG {}", vg.name));
        }
        for op in &st.request.storage.manual_raid_ops {
            if let ManualRaidOp::Create { name, level, .. } = op {
                lvm_raid_parts.push(format!(
                    "Queued /dev/md/{} ({})",
                    sanitize_md_name(name),
                    level.label()
                ));
            }
        }
        for op in &st.request.storage.manual_lvm_ops {
            match op {
                ManualLvmOp::VgCreate { vg_name, pvs } => {
                    lvm_raid_parts.push(format!("Queued VG {vg_name} ({})", pvs.join(", ")));
                }
                ManualLvmOp::LvCreate {
                    vg_name, lv_name, ..
                } => {
                    lvm_raid_parts.push(format!("Queued LV /dev/{vg_name}/{lv_name}"));
                }
                _ => {}
            }
        }
        if lvm_raid_parts.is_empty() {
            imp.manual_lvm_raid_summary_row
                .set_subtitle(&crate::tr("part-manual-lvm-raid-empty"));
        } else {
            imp.manual_lvm_raid_summary_row
                .set_subtitle(&lvm_raid_parts.join(" | "));
        }
    }

    fn manual_readiness_summary(manual: &ManualPartitionConfig, is_uefi: bool) -> String {
        let root_ok = !manual.root_partition.is_empty();
        let efi_ok = !is_uefi || !manual.efi_partition.is_empty();
        match (root_ok, efi_ok) {
            (true, true) => format!(
                "Ready: Root = {}{}",
                manual.root_partition,
                if is_uefi {
                    format!(" | EFI = {}", manual.efi_partition)
                } else {
                    String::new()
                }
            ),
            (false, _) => "Missing Root (/): Edit or create a partition and set Mountpoint to '/'."
                .to_string(),
            (true, false) => {
                "UEFI warning: Assign /boot/efi (FAT32) for reliable UEFI booting.".to_string()
            }
        }
    }
}
