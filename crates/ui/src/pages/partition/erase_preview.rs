use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::PartitionPage;
use crate::{format_mib, InstallerState};
use parch_installer_core::config::get_u64;
use parch_installer_core::disk::effective_swap_mib;
use parch_installer_core::model::{BootloaderBackend, DiskInfo, FilesystemType, SwapMode};

impl PartitionPage {
    pub(super) fn update_erase_preview(
        &self,
        st: &InstallerState,
        is_uefi: bool,
        el_disks: &[DiskInfo],
    ) {
        let imp = self.imp();
        let will_need_lvm = st.request.storage.erase_use_lvm
            || (st.request.storage.encrypt
                && (st.request.storage.swap_mode.is_partition()
                    || st.request.storage.erase_separate_home))
            || (st.request.storage.raid_enabled
                && (st.request.storage.swap_mode.is_partition()
                    || st.request.storage.erase_separate_home));
        let show_boot_notice = is_uefi
            && st.request.parch.bootloader == BootloaderBackend::Refind
            && (st.request.storage.encrypt || will_need_lvm || st.request.storage.raid_enabled);
        imp.erase_bootloader_notice_row
            .set_visible(show_boot_notice);

        let subtitle = if st.request.storage.raid_enabled {
            self.erase_raid_preview_for_backend(
                st,
                is_uefi,
                show_boot_notice,
                will_need_lvm,
                el_disks,
            )
        } else if !st.request.storage.target_disk.is_empty() {
            self.erase_disk_preview(st, is_uefi, el_disks)
        } else {
            "No eligible non-live disk selected.".to_string()
        };
        imp.erase_preview_row.set_subtitle(&subtitle);
    }

    fn erase_disk_preview(
        &self,
        st: &InstallerState,
        is_uefi: bool,
        el_disks: &[DiskInfo],
    ) -> String {
        let efi_mib = if is_uefi {
            get_u64(&st.cfg, "partition", "efi_size_mib", 512)
        } else {
            0
        };
        let efi_txt = if is_uefi {
            format!("{efi_mib} MiB FAT32 /boot/efi + ")
        } else {
            String::new()
        };
        let enc_txt = if st.request.storage.encrypt {
            "LUKS2("
        } else {
            ""
        };
        let enc_end = if st.request.storage.encrypt { ")" } else { "" };
        let swap_mib = effective_swap_mib(
            st.request.storage.swap_mode,
            st.request.storage.swap_size_mib,
            st.probe.total_ram_bytes,
        );
        let phys_swap_mib = if st.request.storage.swap_mode.is_partition() {
            swap_mib
        } else {
            0
        };
        let disk_mib = el_disks
            .iter()
            .find(|d| d.path == st.request.storage.target_disk)
            .map(|d| d.size_bytes / (1024 * 1024))
            .unwrap_or(0);
        let sep_home = st.request.storage.erase_separate_home;
        let fs_txt = match (st.request.storage.filesystem, sep_home) {
            (FilesystemType::Btrfs, false) => {
                if matches!(
                    st.request.storage.swap_mode,
                    SwapMode::File | SwapMode::FileHibernate
                ) {
                    "Btrfs (/@, /@home, /@cache, /@log, /@swap)".to_string()
                } else {
                    "Btrfs (/@, /@home, /@cache, /@log)".to_string()
                }
            }
            (FilesystemType::Btrfs, true) => {
                if matches!(
                    st.request.storage.swap_mode,
                    SwapMode::File | SwapMode::FileHibernate
                ) {
                    "Btrfs / (/@, /@cache, /@log, /@swap)".to_string()
                } else {
                    "Btrfs / (/@, /@cache, /@log)".to_string()
                }
            }
            (FilesystemType::Ext4, _) => "ext4 (/)".to_string(),
        };
        let home_txt = if sep_home {
            let r_mib = st.request.storage.erase_root_size_mib;
            let h_mib = disk_mib.saturating_sub(efi_mib + phys_swap_mib + r_mib);
            format!(
                " + {} / + {} ext4 /home",
                format_mib(r_mib),
                format_mib(h_mib)
            )
        } else {
            String::new()
        };
        let main_txt = if sep_home {
            format!("{fs_txt}{home_txt}")
        } else {
            fs_txt
        };
        let preview_body = match (
            st.request.storage.swap_mode.is_partition(),
            st.request.storage.encrypt,
            st.request.storage.erase_use_lvm,
        ) {
            (true, true, _) => {
                let hib = if st.request.storage.swap_mode.is_hibernate() {
                    " hibernate"
                } else {
                    ""
                };
                format!(
                    "{efi_txt}LUKS2(LVM {}: {} swap{hib} LV + {main_txt})",
                    st.request.storage.erase_vg_name,
                    format_mib(swap_mib)
                )
            }
            (true, false, true) => {
                let hib = if st.request.storage.swap_mode.is_hibernate() {
                    " hibernate"
                } else {
                    ""
                };
                format!(
                    "{efi_txt}LVM {}: {} swap{hib} LV + {main_txt}",
                    st.request.storage.erase_vg_name,
                    format_mib(swap_mib)
                )
            }
            (true, false, false) => {
                let hib = if st.request.storage.swap_mode.is_hibernate() {
                    " hibernate"
                } else {
                    ""
                };
                format!(
                    "{efi_txt}{} swap{hib} partition + {main_txt}",
                    format_mib(swap_mib)
                )
            }
            (false, true, true) => {
                format!(
                    "{efi_txt}LUKS2(LVM {}: {main_txt})",
                    st.request.storage.erase_vg_name
                )
            }
            (false, true, false) if sep_home => {
                format!(
                    "{efi_txt}LUKS2(LVM {}: {main_txt})",
                    st.request.storage.erase_vg_name
                )
            }
            (false, false, true) => {
                format!(
                    "{efi_txt}LVM {}: {main_txt}",
                    st.request.storage.erase_vg_name
                )
            }
            (false, _, false) => format!("{efi_txt}{enc_txt}{main_txt}{enc_end}"),
        };
        format!("On {}: {preview_body}", st.request.storage.target_disk)
    }
}
