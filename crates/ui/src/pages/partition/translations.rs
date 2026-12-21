use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::model::MODE_ENTRIES;
use super::PartitionPage;
use crate::SharedState;
use parch_installer_core::model::{RaidBackend, SwapMode};

impl PartitionPage {
    pub fn apply_translations(&self, state: &SharedState) {
        let imp = self.imp();
        imp.title_label.set_text(&crate::tr("part-page-title"));
        imp.subtitle_label
            .set_text(&crate::tr("part-page-subtitle"));
        imp.refresh_disks_btn
            .set_label(&crate::tr("part-refresh-disks"));
        imp.mode_group.set_title(&crate::tr("part-mode-group"));
        imp.mode_row.set_title(&crate::tr("part-mode-row"));
        imp.erase_group.set_title(&crate::tr("part-erase-group"));
        imp.disk_row.set_title(&crate::tr("part-target-disk"));
        imp.fs_row.set_title(&crate::tr("part-filesystem"));
        imp.swap_row.set_title(&crate::tr("part-swap-config"));
        imp.erase_home_row
            .set_title(&crate::tr("part-erase-home-title"));
        imp.erase_home_row
            .set_subtitle(&crate::tr("part-erase-home-sub"));
        imp.erase_root_size_row
            .set_title(&crate::tr("part-erase-root-size"));
        imp.erase_root_size_row
            .set_subtitle(&crate::tr("part-erase-root-sub"));
        imp.encrypt_row.set_title(&crate::tr("part-encrypt-title"));
        imp.encrypt_row.set_subtitle(&crate::tr("part-encrypt-sub"));
        imp.luks_tpm2_row
            .set_title(&crate::tr("part-luks-tpm2-title"));
        imp.luks_tpm2_row
            .set_subtitle(&crate::tr("part-luks-tpm2-sub"));
        imp.luks_pass_row.set_title(&crate::tr("part-luks-pass"));
        self.update_luks_entropy();
        imp.erase_lvm_row.set_title(&crate::tr("part-lvm-title"));
        imp.erase_lvm_row.set_subtitle(&crate::tr("part-lvm-sub"));
        imp.erase_vg_name_row.set_title(&crate::tr("part-vg-name"));
        imp.erase_raid_row
            .set_title(&crate::tr("part-raid-enable-title"));
        imp.erase_raid_row
            .set_subtitle(&crate::tr("part-raid-enable-sub"));
        imp.erase_raid_backend_row
            .set_title(&crate::tr("part-raid-backend-title"));
        imp.erase_raid_native_profile_row
            .set_title(&crate::tr("part-raid-native-profile-title"));
        imp.erase_raid_native_profile_row
            .set_subtitle(&crate::tr("part-raid-native-profile-sub"));
        imp.erase_raid_native_restrictions_row
            .set_title(&crate::tr("part-raid-native-restrictions-title"));
        imp.erase_raid_native_restrictions_row
            .set_subtitle(&crate::tr("part-raid-native-restrictions-sub"));
        imp.erase_raid_native_notice_row
            .set_title(&crate::tr("part-raid-notice-title"));
        imp.erase_raid_level_row
            .set_title(&crate::tr("part-raid-level"));
        imp.erase_raid_disks_row
            .set_title(&crate::tr("part-raid-disks"));
        imp.erase_raid_disks_row
            .set_subtitle(&crate::tr("part-raid-disks-sub"));
        imp.erase_bootloader_notice_row
            .set_title(&crate::tr("part-boot-notice-title"));
        imp.erase_bootloader_notice_row
            .set_subtitle(&crate::tr("part-boot-notice-sub"));
        imp.erase_preview_row
            .set_title(&crate::tr("part-preview-title"));

        imp.alongside_group
            .set_title(&crate::tr("part-alongside-group"));
        imp.alongside_group
            .set_description(Some(&crate::tr("part-alongside-desc")));
        imp.alongside_target_row
            .set_title(&crate::tr("part-alongside-target"));
        imp.alongside_hibernation_row
            .set_title(&crate::tr("part-alongside-hib"));
        imp.alongside_hibernation_row
            .set_subtitle(&crate::tr("part-alongside-hib-sub"));
        imp.alongside_fs_row
            .set_title(&crate::tr("part-alongside-fs"));
        imp.alongside_esp_row
            .set_title(&crate::tr("part-alongside-boot"));
        imp.alongside_alloc_title
            .set_text(&crate::tr("part-alongside-alloc"));
        imp.alongside_spin_row
            .set_title(&crate::tr("part-alongside-spin"));

        imp.refresh_group
            .set_title(&crate::tr("part-refresh-group"));
        imp.refresh_group
            .set_description(Some(&crate::tr("part-refresh-desc")));
        imp.refresh_root_row
            .set_title(&crate::tr("part-refresh-root"));
        imp.refresh_efi_row
            .set_title(&crate::tr("part-refresh-efi"));
        imp.refresh_home_row
            .set_title(&crate::tr("part-refresh-home"));
        imp.refresh_migrate_home_row
            .set_title(&crate::tr("part-refresh-mig"));
        imp.refresh_migrate_home_row
            .set_subtitle(&crate::tr("part-refresh-mig-sub"));
        imp.refresh_home_check_row
            .set_title(&crate::tr("part-refresh-check"));
        imp.refresh_home_target_row
            .set_title(&crate::tr("part-refresh-target"));
        imp.refresh_home_size_row
            .set_title(&crate::tr("part-refresh-size"));

        imp.manual_editor_group
            .set_title(&crate::tr("part-manual-group"));
        imp.manual_disk_row
            .set_title(&crate::tr("part-manual-disk"));
        imp.manual_disk_meta_row
            .set_title(&crate::tr("part-manual-layout"));
        imp.manual_bar_hint.set_text(&crate::tr("part-manual-hint"));
        imp.new_table_btn
            .set_label(&crate::tr("part-btn-new-table"));
        imp.create_btn.set_label(&crate::tr("part-btn-create"));
        imp.edit_btn.set_label(&crate::tr("part-btn-edit"));
        imp.resize_btn.set_label(&crate::tr("part-btn-resize"));
        imp.delete_btn.set_label(&crate::tr("part-btn-delete"));
        imp.revert_btn.set_label(&crate::tr("part-btn-revert"));
        imp.manual_lvm_raid_group
            .set_title(&crate::tr("part-manual-lvm-raid"));
        imp.manual_raid_btn
            .set_label(&crate::tr("part-manual-btn-raid"));
        imp.manual_vg_btn
            .set_label(&crate::tr("part-manual-btn-vg"));
        imp.manual_lv_btn
            .set_label(&crate::tr("part-manual-btn-lv"));
        imp.manual_check_row
            .set_title(&crate::tr("part-manual-readiness"));
        imp.pending_ops_group
            .set_title(&crate::tr("part-pending-ops"));

        let (cur_mode, cur_swap, cur_backend) = {
            let st = state.borrow();
            (
                st.request.storage.mode,
                st.request.storage.swap_mode,
                st.request.storage.raid_backend,
            )
        };
        let erase_fs_sel = imp.fs_row.selected().min(1);
        let al_fs_sel = imp.alongside_fs_row.selected().min(1);

        imp.syncing_ui.set(true);
        let m_erase = crate::tr("part-mode-erase-label");
        let m_along = crate::tr("part-mode-alongside-label");
        let m_refr = crate::tr("part-mode-refresh-label");
        let m_man = crate::tr("part-mode-manual-label");
        imp.mode_row.set_model(Some(&gtk4::StringList::new(&[
            &m_erase, &m_along, &m_refr, &m_man,
        ])));
        let m_idx = MODE_ENTRIES
            .iter()
            .position(|m| m.0 == cur_mode)
            .unwrap_or(0) as u32;
        imp.mode_row.set_selected(m_idx);

        let fs_btrfs = crate::tr("part-fs-btrfs");
        let fs_ext4 = crate::tr("part-fs-ext4");
        let fs_list = gtk4::StringList::new(&[&fs_btrfs, &fs_ext4]);
        imp.fs_row.set_model(Some(&fs_list));
        imp.alongside_fs_row
            .set_model(Some(&gtk4::StringList::new(&[&fs_btrfs, &fs_ext4])));
        imp.fs_row.set_selected(erase_fs_sel);
        imp.alongside_fs_row.set_selected(al_fs_sel);

        let sw_file = crate::tr("part-swap-file");
        let sw_fhib = crate::tr("part-swap-file-hib");
        let sw_part = crate::tr("part-swap-part");
        let sw_phib = crate::tr("part-swap-part-hib");
        let sw_none = crate::tr("part-swap-none");
        imp.swap_row.set_model(Some(&gtk4::StringList::new(&[
            &sw_file, &sw_fhib, &sw_part, &sw_phib, &sw_none,
        ])));
        let rb_mdadm = crate::tr("part-raid-backend-mdadm");
        let rb_btrfs = crate::tr("part-raid-backend-btrfs");
        imp.erase_raid_backend_row
            .set_model(Some(&gtk4::StringList::new(&[&rb_mdadm, &rb_btrfs])));
        imp.erase_raid_backend_row
            .set_selected(if cur_backend == RaidBackend::Btrfs {
                1
            } else {
                0
            });
        let sw_idx = match cur_swap {
            SwapMode::File => 0,
            SwapMode::FileHibernate => 1,
            SwapMode::Partition => 2,
            SwapMode::PartitionHibernate => 3,
            SwapMode::None => 4,
        };
        imp.swap_row.set_selected(sw_idx);
        imp.syncing_ui.set(false);

        self.refresh_mode_visibility(&state.borrow());
        self.update_alongside_split_labels(state);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }
}
