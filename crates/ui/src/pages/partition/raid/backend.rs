use gtk4::prelude::*;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::collections::BTreeSet;

use super::super::{PartitionPage, SharedState};
use crate::InstallerState;
use parch_installer_core::config::get_bool;
use parch_installer_core::model::{
    DiskInfo, FilesystemType, PartitionMode, RaidBackend, RaidLevel, SwapMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeBlocker {
    NotErase,
    LegacyBios,
    FewerThanTwoDisks,
    WrongDiskCount,
    Encryption,
    Lvm,
    SeparateHome,
}

impl NativeBlocker {
    fn message(self) -> String {
        let id = match self {
            Self::NotErase => "part-raid-blocker-not-erase",
            Self::LegacyBios => "part-raid-blocker-legacy-bios",
            Self::FewerThanTwoDisks => "part-raid-blocker-two-disks",
            Self::WrongDiskCount => "part-raid-blocker-disk-count",
            Self::Encryption => "part-raid-blocker-encrypt",
            Self::Lvm => "part-raid-blocker-lvm",
            Self::SeparateHome => "part-raid-blocker-separate-home",
        };
        crate::tr(id)
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RaidBackendNotice {
    pub(crate) blockers: Vec<NativeBlocker>,
    pub(crate) filesystem_changed: bool,
    pub(crate) swap_changed: bool,
}

impl RaidBackendNotice {
    fn is_empty(&self) -> bool {
        self.blockers.is_empty() && !self.filesystem_changed && !self.swap_changed
    }
}

pub(crate) fn selected_raid_backend(row: &libadwaita::ComboRow) -> RaidBackend {
    if row.selected() == 1 {
        RaidBackend::Btrfs
    } else {
        RaidBackend::Mdadm
    }
}

pub(crate) fn native_blockers(
    mode: PartitionMode,
    is_uefi: bool,
    eligible_count: usize,
    selected_count: usize,
    encrypt: bool,
    use_lvm: bool,
    separate_home: bool,
) -> Vec<NativeBlocker> {
    let mut blockers = Vec::new();
    if mode != PartitionMode::Erase {
        blockers.push(NativeBlocker::NotErase);
    }
    if !is_uefi {
        blockers.push(NativeBlocker::LegacyBios);
    }
    if eligible_count < 2 {
        blockers.push(NativeBlocker::FewerThanTwoDisks);
    }
    if selected_count != 2 {
        blockers.push(NativeBlocker::WrongDiskCount);
    }
    if encrypt {
        blockers.push(NativeBlocker::Encryption);
    }
    if use_lvm {
        blockers.push(NativeBlocker::Lvm);
    }
    if separate_home {
        blockers.push(NativeBlocker::SeparateHome);
    }
    blockers
}

/// Removes only disappeared or ineligible disks from an explicit RAID selection.
/// It never adds defaults, trims the set, or swaps one selected disk for another.
pub(crate) fn retain_eligible_raid_disks(
    selected: &mut BTreeSet<String>,
    eligible: &[DiskInfo],
) -> bool {
    let before = selected.len();
    selected.retain(|p| eligible.iter().any(|d| &d.path == p));
    selected.len() != before
}

pub(crate) fn set_raid_disk_selected(
    selected: &mut BTreeSet<String>,
    path: &str,
    checked: bool,
) -> bool {
    if checked {
        selected.insert(path.to_owned())
    } else {
        selected.remove(path)
    }
}

impl PartitionPage {
    pub(crate) fn on_raid_backend_selected(&self, state: &SharedState, backend: RaidBackend) {
        let imp = self.imp();
        if backend == RaidBackend::Mdadm {
            {
                let mut st = state.borrow_mut();
                st.request.storage.raid_backend = RaidBackend::Mdadm;
            }
            imp.syncing_raid_controls.set(true);
            if imp.erase_raid_backend_row.selected() != 0 {
                imp.erase_raid_backend_row.set_selected(0);
            }
            imp.syncing_raid_controls.set(false);
            self.clear_raid_backend_notice();
            self.sync_targets(state);
            return;
        }

        let blockers = {
            let st = state.borrow();
            let sp = &st.request.storage;
            native_blockers(
                sp.mode,
                st.request.parch.effective_target_uefi(&st.probe),
                imp.eligible_disks.borrow().len(),
                imp.raid_selected_disks.borrow().len(),
                sp.encrypt,
                sp.erase_use_lvm,
                sp.erase_separate_home,
            )
        };
        let (fs_changed, swap_changed) = {
            let st = state.borrow();
            (
                st.request.storage.filesystem != FilesystemType::Btrfs
                    || imp.fs_row.selected() != 0,
                st.request.storage.swap_mode != SwapMode::None || imp.swap_row.selected() != 4,
            )
        };
        self.update_native_raid_notice(blockers, fs_changed, swap_changed);
        {
            let mut st = state.borrow_mut();
            st.request.storage.raid_backend = RaidBackend::Btrfs;
        }

        imp.syncing_raid_controls.set(true);
        if imp.erase_raid_backend_row.selected() != 1 {
            imp.erase_raid_backend_row.set_selected(1);
        }
        if imp.fs_row.selected() != 0 {
            imp.fs_row.set_selected(0);
        }
        if imp.swap_row.selected() != 4 {
            imp.swap_row.set_selected(4);
        }
        imp.syncing_raid_controls.set(false);

        self.sync_targets(state);
    }

    pub(crate) fn update_native_raid_notice(
        &self,
        blockers: Vec<NativeBlocker>,
        filesystem_changed: bool,
        swap_changed: bool,
    ) {
        let mut slot = self.imp().raid_notice.borrow_mut();
        let mut notice = slot.take().unwrap_or_default();
        notice.blockers = blockers;
        notice.filesystem_changed |= filesystem_changed;
        notice.swap_changed |= swap_changed;
        *slot = if notice.is_empty() {
            None
        } else {
            Some(notice)
        };
    }

    pub(crate) fn clear_raid_backend_notice(&self) {
        *self.imp().raid_notice.borrow_mut() = None;
    }

    pub(crate) fn render_raid_backend_notice(&self) {
        let imp = self.imp();
        let notice = imp.raid_notice.borrow().clone();
        let (visible, subtitle) = match notice {
            None => (false, String::new()),
            Some(notice) => {
                let mut parts = Vec::new();
                if !notice.blockers.is_empty() {
                    let reasons: Vec<String> =
                        notice.blockers.iter().map(|b| b.message()).collect();
                    parts.push(crate::tr_args(
                        "part-raid-notice-blocked",
                        &[("reasons", &reasons.join("; "))],
                    ));
                }
                if notice.filesystem_changed || notice.swap_changed {
                    let mut changes = Vec::new();
                    if notice.filesystem_changed {
                        changes.push(crate::tr("part-raid-notice-changed-fs"));
                    }
                    if notice.swap_changed {
                        changes.push(crate::tr("part-raid-notice-changed-swap"));
                    }
                    parts.push(crate::tr_args(
                        "part-raid-notice-changed",
                        &[("changes", &changes.join(" "))],
                    ));
                }
                let visible = !parts.is_empty();
                (visible, parts.join(" "))
            }
        };
        imp.erase_raid_native_notice_row.set_visible(visible);
        if visible {
            imp.erase_raid_native_notice_row.set_subtitle(&subtitle);
        }
    }

    pub(crate) fn apply_raid_checkbox_visuals(&self) {
        let imp = self.imp();
        let was_syncing = imp.syncing_raid_controls.replace(true);
        let selected = imp.raid_selected_disks.borrow();
        for (path, checkbox) in imp.raid_disk_checkboxes.borrow().iter() {
            let active = selected.contains(path);
            if checkbox.is_active() != active {
                checkbox.set_active(active);
            }
        }
        imp.syncing_raid_controls.set(was_syncing);
    }

    pub(crate) fn sync_raid_storage_plan(
        &self,
        st: &mut InstallerState,
        el_disks: &[DiskInfo],
        is_uefi: bool,
    ) {
        let imp = self.imp();
        let mode = st.request.storage.mode;
        let raw_fs = if imp.fs_row.selected() == 1 {
            FilesystemType::Ext4
        } else {
            FilesystemType::Btrfs
        };
        let raw_swap_mode = match imp.swap_row.selected() {
            1 => SwapMode::FileHibernate,
            2 => SwapMode::Partition,
            3 => SwapMode::PartitionHibernate,
            4 => SwapMode::None,
            _ => SwapMode::File,
        };
        let swap_mode = if mode == PartitionMode::Erase {
            raw_swap_mode
        } else {
            match raw_swap_mode {
                SwapMode::Partition => SwapMode::File,
                SwapMode::PartitionHibernate => SwapMode::FileHibernate,
                other => other,
            }
        };
        let encrypt_active = st.request.storage.encrypt;
        let lvm_active = st.request.storage.erase_use_lvm;
        let separate_home = st.request.storage.erase_separate_home;
        let allow_raid = get_bool(&st.cfg, "partition", "allow_software_raid", true);
        let raid_enabled = allow_raid && imp.erase_raid_row.is_active();
        let raid_active = raid_enabled && mode == PartitionMode::Erase;
        let selection_changed = {
            let mut selected = imp.raid_selected_disks.borrow_mut();
            retain_eligible_raid_disks(&mut selected, el_disks)
        };
        if selection_changed {
            self.apply_raid_checkbox_visuals();
        }
        let selected_disks: Vec<String> =
            imp.raid_selected_disks.borrow().iter().cloned().collect();
        let mdadm_level = if raid_enabled {
            RaidLevel::SELECTABLE
                .get(imp.erase_raid_level_row.selected() as usize)
                .copied()
                .unwrap_or(RaidLevel::Raid1)
        } else {
            RaidLevel::None
        };
        let selected_backend = selected_raid_backend(&imp.erase_raid_backend_row);

        if !raid_active {
            *imp.raid_notice.borrow_mut() = None;
            st.request.storage.raid_backend = RaidBackend::Mdadm;
            st.request.storage.raid_enabled = false;
            st.request.storage.raid_level = RaidLevel::None;
            st.request.storage.raid_disks = selected_disks;
            st.request.storage.filesystem = raw_fs;
            st.request.storage.swap_mode = swap_mode;
            return;
        }

        if selected_backend == RaidBackend::Btrfs {
            let blockers = native_blockers(
                mode,
                is_uefi,
                el_disks.len(),
                selected_disks.len(),
                encrypt_active,
                lvm_active,
                separate_home,
            );
            let filesystem_changed = st.request.storage.filesystem != FilesystemType::Btrfs
                || raw_fs != FilesystemType::Btrfs;
            let swap_changed =
                st.request.storage.swap_mode != SwapMode::None || raw_swap_mode != SwapMode::None;
            self.update_native_raid_notice(blockers, filesystem_changed, swap_changed);
            st.request.storage.raid_backend = RaidBackend::Btrfs;
            st.request.storage.raid_enabled = true;
            st.request.storage.raid_level = RaidLevel::Raid1;
            st.request.storage.raid_disks = selected_disks;
            st.request.storage.filesystem = FilesystemType::Btrfs;
            st.request.storage.swap_mode = SwapMode::None;
        } else {
            let blocked = {
                let notice = imp.raid_notice.borrow();
                notice.as_ref().is_some_and(|n| !n.blockers.is_empty())
            };
            if blocked {
                let blockers = native_blockers(
                    mode,
                    is_uefi,
                    el_disks.len(),
                    selected_disks.len(),
                    encrypt_active,
                    lvm_active,
                    separate_home,
                );
                let (filesystem_changed, swap_changed) = {
                    let notice = imp.raid_notice.borrow();
                    notice
                        .as_ref()
                        .map(|n| (n.filesystem_changed, n.swap_changed))
                        .unwrap_or((false, false))
                };
                self.update_native_raid_notice(blockers, filesystem_changed, swap_changed);
            } else {
                self.clear_raid_backend_notice();
            }
            st.request.storage.raid_backend = RaidBackend::Mdadm;
            st.request.storage.raid_enabled = true;
            st.request.storage.raid_level = mdadm_level;
            st.request.storage.raid_disks = selected_disks;
            st.request.storage.filesystem = raw_fs;
            st.request.storage.swap_mode = raw_swap_mode;
        }
    }

    pub(crate) fn sync_raid_backend_ui(&self, state: &SharedState) {
        let (mode, raid_enabled, raid_level, raid_backend, allow_raid) = {
            let st = state.borrow();
            (
                st.request.storage.mode,
                st.request.storage.raid_enabled,
                st.request.storage.raid_level,
                st.request.storage.raid_backend,
                get_bool(&st.cfg, "partition", "allow_software_raid", true),
            )
        };
        let imp = self.imp();
        let native_active = mode == PartitionMode::Erase
            && raid_enabled
            && raid_backend == RaidBackend::Btrfs
            && raid_level != RaidLevel::None;
        let show_rows = allow_raid && imp.erase_raid_row.is_active();

        imp.syncing_raid_controls.set(true);
        let backend_idx = if raid_backend == RaidBackend::Btrfs {
            1
        } else {
            0
        };
        if imp.erase_raid_backend_row.selected() != backend_idx {
            imp.erase_raid_backend_row.set_selected(backend_idx);
        }
        if native_active {
            if imp.fs_row.selected() != 0 {
                imp.fs_row.set_selected(0);
            }
            if imp.swap_row.selected() != 4 {
                imp.swap_row.set_selected(4);
            }
        }
        imp.erase_raid_backend_row.set_visible(show_rows);
        imp.erase_raid_native_profile_row.set_visible(native_active);
        imp.erase_raid_native_restrictions_row
            .set_visible(native_active);
        imp.erase_raid_level_row
            .set_visible(show_rows && !native_active);
        imp.erase_raid_disks_row.set_visible(show_rows);
        imp.fs_row.set_sensitive(!native_active);
        imp.swap_row.set_sensitive(!native_active);
        imp.encrypt_row.set_sensitive(!native_active);
        imp.luks_tpm2_row.set_sensitive(!native_active);
        if native_active {
            imp.luks_tpm2_row.set_visible(false);
            imp.luks_pass_row.set_visible(false);
            imp.luks_entropy_box.set_visible(false);
        }
        imp.erase_lvm_row.set_sensitive(!native_active);
        imp.erase_home_row.set_sensitive(!native_active);
        imp.disk_row.set_sensitive(!show_rows);
        imp.syncing_raid_controls.set(false);
        self.render_raid_backend_notice();
    }
}
