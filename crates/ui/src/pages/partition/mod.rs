mod alongside_plan;
mod disk_topology;
mod drawing;
mod erase_preview;
mod lvm_dialogs;
mod manual_dialogs;
mod manual_editor;
mod manual_plan;
mod model;
mod plan_sync;
mod probe_sync;
mod raid;
mod refresh_alongside;
mod refresh_plan;
mod translations;
mod validation;

use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use model::MODE_ENTRIES;

use crate::{configure_combo_row, SharedState};
pub(crate) use model::{AlongsideOption, RefreshHomeTargetOption, RenderedSegment};
pub use model::{DiskSlot, DragPreview, ExtendedContainer, ResizeEdge};
use parch_installer_core::config::{get_bool, get_str};
use parch_installer_core::model::{
    DiskInfo, FilesystemType, PartitionMode, RaidBackend, RaidLevel, RefreshHomeProbe, SwapMode,
};

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/com/parchlinux/installer/ui/partition_page.ui")]
    pub struct PartitionPage {
        #[template_child]
        pub title_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub subtitle_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub refresh_disks_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub mode_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub erase_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub disk_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub fs_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub swap_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub erase_home_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub erase_root_size_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub encrypt_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub luks_tpm2_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub luks_pass_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub luks_entropy_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub luks_entropy_bar: TemplateChild<gtk4::LevelBar>,
        #[template_child]
        pub luks_entropy_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub erase_lvm_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub erase_vg_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub erase_raid_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub erase_raid_backend_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub erase_raid_native_profile_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub erase_raid_native_restrictions_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub erase_raid_native_notice_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub erase_raid_level_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub erase_raid_disks_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub erase_raid_disks_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub erase_bootloader_notice_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub erase_preview_row: TemplateChild<adw::ActionRow>,

        #[template_child]
        pub alongside_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub alongside_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub alongside_target_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub alongside_hibernation_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub alongside_fs_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub alongside_esp_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub alongside_alloc_title: TemplateChild<gtk4::Label>,
        #[template_child]
        pub alongside_labels_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub alongside_left_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub alongside_right_label: TemplateChild<gtk4::Label>,
        #[template_child]
        pub alongside_split_bar: TemplateChild<gtk4::DrawingArea>,
        #[template_child]
        pub alongside_scale: TemplateChild<gtk4::Scale>,
        #[template_child]
        pub alongside_spin_row: TemplateChild<adw::SpinRow>,

        #[template_child]
        pub refresh_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub refresh_root_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub refresh_efi_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub refresh_home_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub refresh_migrate_home_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub refresh_home_check_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub refresh_home_target_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub refresh_home_size_row: TemplateChild<adw::SpinRow>,

        #[template_child]
        pub manual_box: TemplateChild<gtk4::Box>,
        #[template_child]
        pub manual_editor_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub manual_disk_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub manual_disk_meta_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub manual_partition_bar: TemplateChild<gtk4::DrawingArea>,
        #[template_child]
        pub manual_bar_hint: TemplateChild<gtk4::Label>,
        #[template_child]
        pub new_table_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub create_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub edit_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub resize_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub delete_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub revert_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub partitions_list: TemplateChild<gtk4::ListBox>,
        #[template_child]
        pub manual_lvm_raid_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub manual_lvm_raid_summary_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub manual_raid_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub manual_vg_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub manual_lv_btn: TemplateChild<gtk4::Button>,
        #[template_child]
        pub manual_check_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub pending_ops_group: TemplateChild<adw::PreferencesGroup>,

        pub disks: RefCell<Vec<DiskInfo>>,
        pub eligible_disks: RefCell<Vec<DiskInfo>>,
        pub part_choices: RefCell<Vec<String>>,
        pub disk_slots: RefCell<BTreeMap<String, Vec<DiskSlot>>>,
        pub disk_tables: RefCell<BTreeMap<String, String>>,
        pub disk_extended: RefCell<BTreeMap<String, ExtendedContainer>>,
        pub selected_slot_idx: Cell<isize>,
        pub(crate) rendered_segments: RefCell<Vec<RenderedSegment>>,
        pub op_rows: RefCell<Vec<adw::ActionRow>>,
        pub(crate) alongside_options: RefCell<Vec<AlongsideOption>>,
        pub syncing_alongside: Cell<bool>,
        pub syncing_erase_home: Cell<bool>,
        pub(crate) refresh_home_targets: RefCell<Vec<RefreshHomeTargetOption>>,
        pub refresh_home_probes: RefCell<BTreeMap<String, RefreshHomeProbe>>,
        pub refresh_home_probing: RefCell<Option<String>>,
        pub syncing_refresh_home: Cell<bool>,
        pub syncing_ui: Cell<bool>,
        pub syncing_raid_controls: Cell<bool>,
        pub refresh_home_feasible: Cell<bool>,
        pub refresh_home_status_reason: RefCell<String>,
        pub refresh_home_status_pill: RefCell<Option<gtk4::Label>>,
        pub drag_preview: RefCell<Option<DragPreview>>,
        pub raid_selected_disks: RefCell<BTreeSet<String>>,
        pub raid_disk_checkboxes: RefCell<Vec<(String, gtk4::CheckButton)>>,
        pub(crate) raid_notice: RefCell<Option<super::raid::RaidBackendNotice>>,
        pub manual_lv_mounts: RefCell<BTreeMap<String, (String, String)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PartitionPage {
        const NAME: &'static str = "ParchPartitionPage";
        type Type = super::PartitionPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }
    impl ObjectImpl for PartitionPage {}
    impl WidgetImpl for PartitionPage {}
    impl BinImpl for PartitionPage {}
}

glib::wrapper! {
    pub struct PartitionPage(ObjectSubclass<imp::PartitionPage>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

pub(super) fn password_entropy_bits(pw: &str) -> (f64, u8, &'static str) {
    let char_count = pw.chars().count();
    if char_count == 0 {
        return (0.0, 0, "users-pw-empty");
    }
    let mut pool: u32 = 0;
    if pw.chars().any(|c| c.is_ascii_lowercase()) {
        pool += 26;
    }
    if pw.chars().any(|c| c.is_ascii_uppercase()) {
        pool += 26;
    }
    if pw.chars().any(|c| c.is_ascii_digit()) {
        pool += 10;
    }
    if pw.chars().any(|c| c.is_ascii_punctuation() || c == ' ') {
        pool += 33;
    }
    if !pw.is_ascii() {
        pool += 128;
    }
    let bits = if pool > 0 {
        char_count as f64 * (pool as f64).log2()
    } else {
        0.0
    };
    let (level, key) = if bits < 36.0 {
        (1, "users-pw-weak")
    } else if bits < 60.0 {
        (2, "users-pw-fair")
    } else if bits < 80.0 {
        (3, "users-pw-good")
    } else {
        (4, "users-pw-strong")
    };
    (bits, level, key)
}

impl PartitionPage {
    pub fn new<F: Fn() + 'static>(state: SharedState, on_refresh_disks: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        configure_combo_row(&imp.mode_row, false);
        for row in [
            &*imp.disk_row,
            &*imp.fs_row,
            &*imp.swap_row,
            &*imp.erase_raid_backend_row,
            &*imp.erase_raid_level_row,
            &*imp.alongside_target_row,
            &*imp.alongside_fs_row,
            &*imp.refresh_root_row,
            &*imp.refresh_efi_row,
            &*imp.refresh_home_row,
            &*imp.refresh_home_target_row,
            &*imp.manual_disk_row,
        ] {
            configure_combo_row(row, true);
        }

        let rh_pill = gtk4::Label::builder()
            .label("Pending")
            .valign(gtk4::Align::Center)
            .build();
        rh_pill.add_css_class("status-pill");
        rh_pill.add_css_class("status-info");
        imp.refresh_home_check_row.add_suffix(&rh_pill);
        *imp.refresh_home_status_pill.borrow_mut() = Some(rh_pill);

        {
            let mut st = state.borrow_mut();
            let def_mode = match get_str(&st.cfg, "partition", "default_mode", "erase") {
                "alongside" => PartitionMode::Alongside,
                "refresh" => PartitionMode::Refresh,
                "manual" => PartitionMode::Manual,
                _ => PartitionMode::Erase,
            };
            let def_fs = match get_str(&st.cfg, "partition", "default_filesystem", "btrfs") {
                "ext4" => FilesystemType::Ext4,
                _ => FilesystemType::Btrfs,
            };
            let def_swap = match get_str(&st.cfg, "partition", "default_swap_mode", "file") {
                "none" => SwapMode::None,
                "file-hibernate" => SwapMode::FileHibernate,
                "partition" => SwapMode::Partition,
                "partition-hibernate" => SwapMode::PartitionHibernate,
                _ => SwapMode::File,
            };
            st.request.storage.mode = def_mode;
            st.request.storage.filesystem = def_fs;
            st.request.storage.swap_mode = def_swap;
        }

        let mode_labels: Vec<&str> = MODE_ENTRIES.iter().map(|m| m.1).collect();
        imp.mode_row
            .set_model(Some(&gtk4::StringList::new(&mode_labels)));
        let init_idx = MODE_ENTRIES
            .iter()
            .position(|m| m.0 == state.borrow().request.storage.mode)
            .unwrap_or(0) as u32;
        imp.mode_row.set_selected(init_idx);

        let fs_labels = [
            "Btrfs (with @, @home, @cache, @log subvolumes)",
            "ext4 (classic Linux filesystem)",
        ];
        imp.fs_row
            .set_model(Some(&gtk4::StringList::new(&fs_labels)));
        imp.alongside_fs_row
            .set_model(Some(&gtk4::StringList::new(&fs_labels)));
        let fs_idx = match state.borrow().request.storage.filesystem {
            FilesystemType::Btrfs => 0,
            FilesystemType::Ext4 => 1,
        };
        imp.fs_row.set_selected(fs_idx);
        imp.alongside_fs_row.set_selected(fs_idx);

        let swap_labels = [
            "Swapfile (recommended)",
            "Swapfile with Hibernate (auto-sized to RAM)",
            "Swap Partition",
            "Swap Partition with Hibernate (auto-sized to RAM)",
            "No Swap",
        ];
        imp.swap_row
            .set_model(Some(&gtk4::StringList::new(&swap_labels)));
        let swap_idx = match state.borrow().request.storage.swap_mode {
            SwapMode::File => 0,
            SwapMode::FileHibernate => 1,
            SwapMode::Partition => 2,
            SwapMode::PartitionHibernate => 3,
            SwapMode::None => 4,
        };
        imp.swap_row.set_selected(swap_idx);

        imp.alongside_labels_box
            .set_direction(gtk4::TextDirection::Ltr);
        imp.alongside_split_bar
            .set_direction(gtk4::TextDirection::Ltr);
        imp.alongside_scale.set_direction(gtk4::TextDirection::Ltr);
        imp.manual_partition_bar
            .set_direction(gtk4::TextDirection::Ltr);
        imp.refresh_disks_btn
            .connect_clicked(move |_| on_refresh_disks());

        obj.refresh_mode_visibility(&state.borrow());
        obj.setup_alongside_bar(&state);
        obj.setup_manual_bar(&state);

        // Wire signals
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.mode_row.connect_selected_notify(move |r| {
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                if let Some(&(mode, _, _)) = MODE_ENTRIES.get(r.selected() as usize) {
                    st_c.borrow_mut().request.storage.mode = mode;
                    obj_c.refresh_mode_visibility(&st_c.borrow());
                    obj_c.sync_targets(&st_c);
                }
            });
        }

        for combo in [&*imp.fs_row, &*imp.refresh_efi_row, &*imp.alongside_fs_row] {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            combo.connect_selected_notify(move |_| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                obj_c.sync_targets(&st_c);
            });
        }

        for combo in [&*imp.disk_row, &*imp.swap_row] {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            combo.connect_selected_notify(move |_| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                obj_c.configure_erase_home_slider(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_home_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                obj_c.imp().erase_root_size_row.set_visible(r.is_active());
                obj_c.configure_erase_home_slider(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_root_size_row.connect_value_notify(move |_| {
                if obj_c.imp().syncing_erase_home.get() {
                    return;
                }
                obj_c.sync_targets(&st_c);
            });
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.refresh_root_row.connect_selected_notify(move |_| {
                obj_c.rebuild_refresh_home_targets(&st_c);
                if obj_c.imp().refresh_migrate_home_row.is_active() {
                    obj_c.trigger_refresh_home_probe(&st_c);
                }
                obj_c.update_refresh_home_ui(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.refresh_home_row.connect_selected_notify(move |_| {
                obj_c.update_refresh_home_ui(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.refresh_migrate_home_row
                .connect_active_notify(move |sw| {
                    if sw.is_active() {
                        obj_c.rebuild_refresh_home_targets(&st_c);
                        obj_c.trigger_refresh_home_probe(&st_c);
                    }
                    obj_c.update_refresh_home_ui(&st_c);
                    obj_c.sync_targets(&st_c);
                });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.refresh_home_target_row
                .connect_selected_notify(move |_| {
                    obj_c.configure_refresh_home_slider(&st_c);
                    obj_c.update_refresh_home_ui(&st_c);
                    obj_c.sync_targets(&st_c);
                });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.refresh_home_size_row.connect_value_notify(move |_| {
                if obj_c.imp().syncing_refresh_home.get() {
                    return;
                }
                obj_c.update_refresh_home_ui(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.encrypt_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                let active = r.is_active();
                let tpm2_active = obj_c.imp().luks_tpm2_row.is_active();
                obj_c.imp().luks_tpm2_row.set_visible(active);
                let show_pass = active && !tpm2_active;
                obj_c.imp().luks_pass_row.set_visible(show_pass);
                obj_c.imp().luks_entropy_box.set_visible(show_pass);
                obj_c.update_luks_entropy();
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.luks_tpm2_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                let show_pass = obj_c.imp().encrypt_row.is_active() && !r.is_active();
                obj_c.imp().luks_pass_row.set_visible(show_pass);
                obj_c.imp().luks_entropy_box.set_visible(show_pass);
                obj_c.update_luks_entropy();
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.luks_pass_row.connect_changed(move |_| {
                obj_c.update_luks_entropy();
                obj_c.sync_targets(&st_c);
            });
        }

        imp.erase_raid_backend_row
            .set_model(Some(&gtk4::StringList::new(&[
                "mdadm Software RAID (RAID 0/1/5/6/10)",
                "Native Btrfs RAID1 (2-disk mirror, data + metadata)",
            ])));
        imp.erase_raid_backend_row.set_selected(
            if state.borrow().request.storage.raid_backend == RaidBackend::Btrfs {
                1
            } else {
                0
            },
        );
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_raid_backend_row
                .connect_selected_notify(move |row| {
                    if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                        return;
                    }
                    let backend = raid::selected_raid_backend(row);
                    obj_c.on_raid_backend_selected(&st_c, backend);
                });
        }

        {
            let (default_use_lvm, default_vg_name, allow_software_raid) = {
                let st = state.borrow();
                (
                    get_bool(&st.cfg, "partition", "default_use_lvm", false),
                    get_str(&st.cfg, "partition", "default_vg_name", "vgparch").to_string(),
                    get_bool(&st.cfg, "partition", "allow_software_raid", true),
                )
            };
            imp.erase_lvm_row.set_active(default_use_lvm);
            imp.erase_vg_name_row.set_text(&default_vg_name);
            imp.erase_vg_name_row.set_visible(default_use_lvm);
            imp.erase_raid_row.set_visible(allow_software_raid);

            let raid_labels: Vec<&str> =
                RaidLevel::SELECTABLE.iter().map(RaidLevel::label).collect();
            imp.erase_raid_level_row
                .set_model(Some(&gtk4::StringList::new(&raid_labels)));
            imp.erase_raid_level_row.set_selected(1); // Default to RAID 1 (Mirroring)
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_lvm_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                obj_c.imp().erase_vg_name_row.set_visible(r.is_active());
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_vg_name_row.connect_changed(move |entry| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                let text = entry.text();
                let valid = text.trim().is_empty()
                    || parch_installer_core::disk::validate_lvm_vg_name(&text).is_ok();
                if valid {
                    entry.remove_css_class("error");
                } else {
                    entry.add_css_class("error");
                }
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_raid_row.connect_active_notify(move |r| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                if r.is_active() {
                    obj_c.rebuild_raid_disk_checkboxes(&st_c);
                }
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_raid_level_row.connect_selected_notify(move |_| {
                if obj_c.imp().syncing_ui.get() || obj_c.imp().syncing_raid_controls.get() {
                    return;
                }
                obj_c.sync_targets(&st_c);
            });
        }

        // Dual-boot target & slider synchronization
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.alongside_target_row.connect_selected_notify(move |_| {
                obj_c.configure_alongside_slider(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.alongside_scale.connect_value_changed(move |sc| {
                let imp = obj_c.imp();
                if imp.syncing_alongside.get() {
                    return;
                }
                imp.syncing_alongside.set(true);
                imp.alongside_spin_row.set_value(sc.value());
                imp.syncing_alongside.set(false);
                obj_c.update_alongside_split_labels(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.alongside_spin_row.connect_value_notify(move |sp| {
                let imp = obj_c.imp();
                if imp.syncing_alongside.get() {
                    return;
                }
                imp.syncing_alongside.set(true);
                imp.alongside_scale.set_value(sp.value());
                imp.syncing_alongside.set(false);
                obj_c.update_alongside_split_labels(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        // Manual editor signals
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.manual_disk_row.connect_selected_notify(move |_| {
                obj_c.imp().selected_slot_idx.set(-1);
                obj_c.render_manual_editor(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.partitions_list.connect_row_selected(move |_, row| {
                let idx = row.map(|r| r.index() as isize).unwrap_or(-1);
                obj_c.select_slot_visual_only(idx, &st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.new_table_btn
                .connect_clicked(move |_| obj_c.prompt_new_table(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.create_btn
                .connect_clicked(move |_| obj_c.prompt_create_partition(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.edit_btn
                .connect_clicked(move |_| obj_c.prompt_edit_partition(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.resize_btn
                .connect_clicked(move |_| obj_c.prompt_resize_partition(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.delete_btn
                .connect_clicked(move |_| obj_c.delete_selected_partition(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.revert_btn
                .connect_clicked(move |_| obj_c.revert_changes(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.manual_raid_btn
                .connect_clicked(move |_| obj_c.open_manual_raid_dialog(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.manual_vg_btn
                .connect_clicked(move |_| obj_c.open_manual_vg_dialog(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.manual_lv_btn
                .connect_clicked(move |_| obj_c.open_manual_lv_dialog(&st_c));
        }

        obj.apply_translations(&state);
        obj
    }
    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    pub(super) fn update_luks_entropy(&self) {
        let imp = self.imp();
        let pw = imp.luks_pass_row.text();
        let (bits, level, lbl_key) = password_entropy_bits(&pw);
        imp.luks_entropy_bar.set_value(level as f64);
        imp.luks_entropy_bar.remove_css_class("pw-level-weak");
        imp.luks_entropy_bar.remove_css_class("pw-level-fair");
        imp.luks_entropy_bar.remove_css_class("pw-level-good");
        imp.luks_entropy_bar.remove_css_class("pw-level-strong");
        match level {
            1 => imp.luks_entropy_bar.add_css_class("pw-level-weak"),
            2 => imp.luks_entropy_bar.add_css_class("pw-level-fair"),
            3 => imp.luks_entropy_bar.add_css_class("pw-level-good"),
            4 => imp.luks_entropy_bar.add_css_class("pw-level-strong"),
            _ => {}
        }
        let strength = crate::tr(lbl_key);
        let bits_str = format!("{}", bits.round() as u32);
        imp.luks_entropy_label.set_text(&crate::tr_args(
            "part-luks-entropy",
            &[("bits", &bits_str), ("level", &strength)],
        ));
    }

    fn refresh_mode_visibility(&self, st: &crate::InstallerState) {
        let imp = self.imp();
        let mode = st.request.storage.mode;
        let desc_key = match mode {
            PartitionMode::Erase => "part-mode-erase-desc",
            PartitionMode::Alongside => "part-mode-alongside-desc",
            PartitionMode::Refresh => "part-mode-refresh-desc",
            PartitionMode::Manual => "part-mode-manual-desc",
        };
        imp.mode_row.set_subtitle(&crate::tr(desc_key));
        imp.erase_group.set_visible(mode == PartitionMode::Erase);
        imp.alongside_box
            .set_visible(mode == PartitionMode::Alongside);
        imp.refresh_group
            .set_visible(mode == PartitionMode::Refresh);
        imp.manual_box.set_visible(mode == PartitionMode::Manual);
    }

    pub fn refresh_for_bootloader(&self, state: &SharedState) {
        self.configure_alongside_slider(state);
        self.configure_erase_home_slider(state);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }
}
