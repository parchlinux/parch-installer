use super::super::PartitionPage;
use crate::{format_mib, InstallerState};
use parch_installer_core::config::get_u64;
use parch_installer_core::model::{DiskInfo, RaidBackend};

impl PartitionPage {
    pub(crate) fn erase_raid_preview_for_backend(
        &self,
        st: &InstallerState,
        is_uefi: bool,
        show_boot_notice: bool,
        will_need_lvm: bool,
        el_disks: &[DiskInfo],
    ) -> String {
        if st.request.storage.raid_backend == RaidBackend::Btrfs {
            self.erase_btrfs_raid_preview(st, el_disks)
        } else {
            self.erase_raid_preview(st, is_uefi, show_boot_notice, will_need_lvm, el_disks)
        }
    }

    fn erase_raid_preview(
        &self,
        st: &InstallerState,
        is_uefi: bool,
        show_boot_notice: bool,
        will_need_lvm: bool,
        el_disks: &[DiskInfo],
    ) -> String {
        let efi_mib = if is_uefi {
            get_u64(&st.cfg, "partition", "efi_size_mib", 512)
        } else {
            0
        };
        let boot_mib = if show_boot_notice { 1024 } else { 0 };
        let member_mib: Vec<u64> = st
            .request
            .storage
            .raid_disks
            .iter()
            .filter_map(|p| {
                el_disks
                    .iter()
                    .find(|d| &d.path == p)
                    .map(|d| (d.size_bytes / (1024 * 1024)).saturating_sub(efi_mib + boot_mib))
            })
            .collect();
        let usable_mib = st.request.storage.raid_level.usable_size_mib(&member_mib);
        let efi_txt = if is_uefi {
            format!("{efi_mib} MiB FAT32 ESP (mirrored) + ")
        } else {
            String::new()
        };
        let boot_txt = if show_boot_notice {
            "1.0 GiB ext4 /boot + "
        } else {
            ""
        };
        let enc_txt = if st.request.storage.encrypt {
            " -> LUKS2"
        } else {
            ""
        };
        let lvm_txt = if will_need_lvm {
            format!(" -> LVM ({})", st.request.storage.erase_vg_name)
        } else {
            String::new()
        };
        let need_min = st.request.storage.raid_level.min_disks();
        let sel_n = st.request.storage.raid_disks.len();
        if sel_n < need_min {
            format!(
                "{} needs at least {need_min} disks (currently selected: {sel_n}).",
                st.request.storage.raid_level.label()
            )
        } else {
            format!(
                "{efi_txt}{boot_txt}{} [{} | ~{} usable]{enc_txt}{lvm_txt} -> {}",
                st.request.storage.raid_level.label(),
                st.request.storage.raid_disks.join(", "),
                format_mib(usable_mib),
                st.request.storage.filesystem.as_str()
            )
        }
    }

    fn erase_btrfs_raid_preview(&self, st: &InstallerState, el_disks: &[DiskInfo]) -> String {
        let disks = &st.request.storage.raid_disks;
        if disks.len() != 2 {
            return crate::tr_args(
                "part-raid-native-need-two",
                &[("count", &disks.len().to_string())],
            );
        }
        let efi_mib = get_u64(&st.cfg, "partition", "efi_size_mib", 512);
        let boot_mib = 1024;
        let per_member: Vec<u64> = disks
            .iter()
            .map(|p| {
                el_disks
                    .iter()
                    .find(|d| &d.path == p)
                    .map(|d| (d.size_bytes / (1024 * 1024)).saturating_sub(efi_mib + boot_mib))
                    .unwrap_or(0)
            })
            .collect();
        let usable_mib = per_member.iter().copied().min().unwrap_or(0);
        crate::tr_args(
            "part-raid-preview-btrfs",
            &[
                ("disks", &disks.join(", ")),
                ("efi", &efi_mib.to_string()),
                ("usable", &format_mib(usable_mib)),
            ],
        )
    }
}
