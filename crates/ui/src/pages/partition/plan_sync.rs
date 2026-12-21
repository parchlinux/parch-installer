use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::PartitionPage;
use crate::{InstallerState, SharedState};
use parch_installer_core::config::get_str;
use parch_installer_core::model::{DiskInfo, PartitionMode};

pub(super) fn table_type_or_gpt(disk: &DiskInfo) -> String {
    if disk.partition_table.is_empty() {
        "gpt".to_string()
    } else {
        disk.partition_table.clone()
    }
}

impl PartitionPage {
    pub fn sync_targets(&self, state: &SharedState) {
        let imp = self.imp();
        let is_uefi = {
            let st = state.borrow();
            st.request.parch.effective_target_uefi(&st.probe)
        };
        imp.refresh_efi_row.set_visible(is_uefi);
        {
            let mut st = state.borrow_mut();
            let el_disks = imp.eligible_disks.borrow();
            self.sync_storage_controls(&mut st, &el_disks, is_uefi);
            self.update_erase_preview(&st, is_uefi, &el_disks);

            match st.request.storage.mode {
                PartitionMode::Refresh => self.sync_refresh_plan(&mut st, &el_disks),
                PartitionMode::Alongside => self.sync_alongside_plan(&mut st, is_uefi),
                PartitionMode::Manual => self.sync_manual_plan(&mut st, is_uefi),
                PartitionMode::Erase => st.request.storage.operations.clear(),
            }
        }
        self.sync_raid_backend_ui(state);
    }

    fn sync_storage_controls(&self, st: &mut InstallerState, el_disks: &[DiskInfo], is_uefi: bool) {
        let imp = self.imp();
        let mode = st.request.storage.mode;
        if mode == PartitionMode::Erase {
            if let Some(d) = el_disks.get(imp.disk_row.selected() as usize) {
                st.request.storage.target_disk = d.path.clone();
            } else {
                st.request.storage.target_disk.clear();
            }
        }

        let encrypt_active = imp.encrypt_row.is_active();
        let tpm2_active = encrypt_active && imp.luks_tpm2_row.is_active();
        let lvm_active = imp.erase_lvm_row.is_active();
        let separate_home = imp.erase_home_row.is_active();
        st.request.storage.encrypt = encrypt_active;
        st.request.storage.luks_use_tpm2 = tpm2_active;
        st.request.storage.luks_passphrase = if tpm2_active {
            String::new()
        } else {
            imp.luks_pass_row.text().to_string()
        };
        st.request.storage.erase_separate_home = separate_home;
        st.request.storage.erase_use_lvm = lvm_active;
        let vg_text = imp.erase_vg_name_row.text().trim().to_string();
        st.request.storage.erase_vg_name = if vg_text.is_empty() {
            get_str(&st.cfg, "partition", "default_vg_name", "vgparch").to_string()
        } else {
            vg_text
        };
        let root_spin_mib = (imp.erase_root_size_row.value() * 1024.0).round() as u64;
        st.request.storage.erase_root_size_mib = root_spin_mib.max(12_288);

        self.sync_raid_storage_plan(st, el_disks, is_uefi);
    }
}
