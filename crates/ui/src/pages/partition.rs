use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::FRAC_PI_2;
use std::rc::Rc;

use crate::{configure_combo_row, format_gib, format_mib, set_a11y_label, SharedState};
use parch_installer_core::config::{get_bool, get_f64, get_str, get_u64};
use parch_installer_core::disk::{
    effective_swap_mib, parent_disk_path, partition_path, sanitize_md_name,
};
use parch_installer_core::model::{
    is_extended_part_type, is_mbr_table, AlongsideConfig, BootloaderBackend, DiskInfo,
    FilesystemType, ManualLvmOp, ManualPartitionConfig, ManualRaidOp, PartitionInfo, PartitionMode,
    PartitionOpKind, PartitionOperation, RaidLevel, RefreshHomeMigration, RefreshHomeProbe,
    SwapMode, SystemProbe,
};
use parch_installer_core::probe::{
    probe_refresh_home, recommended_home_partition_bytes, MIN_SPLIT_REFRESH_ROOT_MIB,
};

#[derive(Debug, Clone)]
pub struct DiskSlot {
    pub disk_path: String,
    pub start_mib: u64,
    pub size_mib: u64,
    pub is_free: bool,
    pub partition_path: String,
    pub number: u32,
    pub filesystem: String,
    pub label: String,
    pub mountpoint: String,
    pub format_pending: bool,
    pub is_new: bool,
    pub flags: Vec<String>,
    pub part_type: String,
    pub in_extended: bool,
}

impl DiskSlot {
    fn free(disk_path: &str, start_mib: u64, size_mib: u64, in_extended: bool) -> Self {
        Self {
            disk_path: disk_path.to_string(),
            start_mib,
            size_mib,
            is_free: true,
            partition_path: String::new(),
            number: 0,
            filesystem: String::new(),
            label: String::new(),
            mountpoint: String::new(),
            format_pending: false,
            is_new: false,
            flags: Vec::new(),
            part_type: String::new(),
            in_extended,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExtendedContainer {
    pub number: u32,
    pub path: String,
    pub start_mib: u64,
    pub end_mib: u64,
    pub is_new: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct AlongsideOption {
    disk: DiskInfo,
    part: Option<PartitionInfo>,
    efi_partition: String,
    efi_from_other_disk: bool,
    shrink_start_mib: u64,
    orig_mib: u64,
    min_existing_mib: u64,
    new_root_number: u32,
    part_type: String,
    mbr_slots_full: bool,
    hibernated: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RefreshHomeTargetOption {
    disk: DiskInfo,
    part: Option<PartitionInfo>,
    start_mib: u64,
    orig_mib: u64,
    new_home_number: u32,
    part_type: String,
    mbr_slots_full: bool,
    hibernated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragPreview {
    pub slot_idx: usize,
    pub edge: ResizeEdge,
    pub start_mib: u64,
    pub size_mib: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedSegment {
    slot_idx: usize,
    x0: f64,
    x1: f64,
    slot: DiskSlot,
    can_resize_left: bool,
    can_resize_right: bool,
}

fn draw_rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let radius = r.min(w / 2.0).min(h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - radius, y + radius, radius, -FRAC_PI_2, 0.0);
    cr.arc(x + w - radius, y + h - radius, radius, 0.0, FRAC_PI_2);
    cr.arc(
        x + radius,
        y + h - radius,
        radius,
        FRAC_PI_2,
        std::f64::consts::PI,
    );
    cr.arc(
        x + radius,
        y + radius,
        radius,
        std::f64::consts::PI,
        3.0 * FRAC_PI_2,
    );
    cr.close_path();
}

fn fs_rgba(slot: &DiskSlot) -> (f64, f64, f64, f64) {
    if slot.is_free {
        return (0.48, 0.50, 0.54, 0.16);
    }
    match slot.filesystem.to_lowercase().as_str() {
        "btrfs" => (0.18, 0.76, 0.49, 0.42),
        fs if fs.starts_with("ext") && fs != "extended" => (0.21, 0.52, 0.89, 0.42),
        "extended" => (0.18, 0.58, 0.72, 0.24),
        "fat32" | "vfat" => (0.90, 0.65, 0.04, 0.42),
        fs if fs.contains("swap") => (0.75, 0.38, 0.80, 0.42),
        "ntfs" | "ntfs3" => (0.85, 0.48, 0.18, 0.38),
        _ => (0.55, 0.55, 0.58, 0.36),
    }
}

mod imp {
    use super::*;

    #[derive(Default, gtk4::CompositeTemplate)]
    #[template(resource = "/org/parchlinux/Installer/ui/partition_page.ui")]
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
        pub luks_pass_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub erase_lvm_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub erase_vg_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub erase_raid_row: TemplateChild<adw::SwitchRow>,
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
        pub refresh_home_feasible: Cell<bool>,
        pub refresh_home_status_reason: RefCell<String>,
        pub refresh_home_status_pill: RefCell<Option<gtk4::Label>>,
        pub drag_preview: RefCell<Option<DragPreview>>,
        pub raid_selected_disks: RefCell<BTreeSet<String>>,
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

const MODE_ENTRIES: &[(PartitionMode, &str, &str)] = &[
    (
        PartitionMode::Erase,
        "Erase Disk",
        "Wipe an entire disk and create a clean Partition + Subvolume layout.",
    ),
    (
        PartitionMode::Alongside,
        "Dual-Boot (Alongside)",
        "Shrink an existing Windows/Linux partition or use free space while keeping your OS & EFI intact.",
    ),
    (
        PartitionMode::Refresh,
        "Refresh System",
        "Reinstall system files while keeping /home user data intact.",
    ),
    (
        PartitionMode::Manual,
        "Manual Partitioning",
        "Manage partitions visually and assign custom mountpoints.",
    ),
];

impl PartitionPage {
    pub fn new<F: Fn() + 'static>(state: SharedState, on_refresh_disks: F) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();

        configure_combo_row(&imp.mode_row, false);
        for row in [
            &*imp.disk_row,
            &*imp.fs_row,
            &*imp.swap_row,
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
                if obj_c.imp().syncing_ui.get() {
                    return;
                }
                obj_c.sync_targets(&st_c);
            });
        }

        for combo in [&*imp.disk_row, &*imp.swap_row] {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            combo.connect_selected_notify(move |_| {
                if obj_c.imp().syncing_ui.get() {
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
                obj_c.imp().luks_pass_row.set_visible(r.is_active());
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.luks_pass_row
                .connect_changed(move |_| obj_c.sync_targets(&st_c));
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
                obj_c.imp().erase_vg_name_row.set_visible(r.is_active());
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_vg_name_row
                .connect_changed(move |_| obj_c.sync_targets(&st_c));
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_raid_row.connect_active_notify(move |r| {
                let active = r.is_active();
                let imp = obj_c.imp();
                imp.disk_row.set_sensitive(!active);
                imp.erase_raid_level_row.set_visible(active);
                imp.erase_raid_disks_row.set_visible(active);
                if active {
                    obj_c.rebuild_raid_disk_checkboxes(&st_c);
                }
                obj_c.sync_targets(&st_c);
            });
        }
        {
            let obj_c = obj.clone();
            let st_c = Rc::clone(&state);
            imp.erase_raid_level_row
                .connect_selected_notify(move |_| obj_c.sync_targets(&st_c));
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
        imp.luks_pass_row.set_title(&crate::tr("part-luks-pass"));
        imp.erase_lvm_row.set_title(&crate::tr("part-lvm-title"));
        imp.erase_lvm_row.set_subtitle(&crate::tr("part-lvm-sub"));
        imp.erase_vg_name_row.set_title(&crate::tr("part-vg-name"));
        imp.erase_raid_row.set_title(&crate::tr("part-raid-title"));
        imp.erase_raid_row.set_subtitle(&crate::tr("part-raid-sub"));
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

        let (cur_mode, cur_swap) = {
            let st = state.borrow();
            (st.request.storage.mode, st.request.storage.swap_mode)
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

    pub fn focus_target(&self) -> gtk4::Widget {
        self.imp().title_label.clone().upcast()
    }

    fn setup_alongside_bar(&self, _state: &SharedState) {
        let obj_c = self.clone();
        self.imp()
            .alongside_split_bar
            .set_draw_func(move |_da, cr, w, h| {
                let wf = w as f64;
                let hf = h as f64;
                let imp = obj_c.imp();
                let opts = imp.alongside_options.borrow();
                let idx = imp.alongside_target_row.selected() as usize;
                let Some(opt) = opts.get(idx) else {
                    draw_rounded_rect(cr, 0.0, 2.0, wf, hf - 4.0, 10.0);
                    cr.set_source_rgba(0.5, 0.5, 0.54, 0.20);
                    let _ = cr.fill();
                    return;
                };

                let total_gib = (opt.orig_mib as f64 / 1024.0).max(1.0);
                let parch_gib = imp.alongside_spin_row.value().clamp(1.0, total_gib);
                let left_gib = (total_gib - parch_gib).max(0.0);
                let left_ratio = if opt.part.is_some() {
                    (left_gib / total_gib).clamp(0.03, 0.97)
                } else {
                    (left_gib / total_gib).clamp(0.0, 0.97)
                };

                let gap = 10.0;
                let usable_w = (wf - gap).max(20.0);
                let left_w = usable_w * left_ratio;
                let right_x = left_w + gap;
                let right_w = (wf - right_x).max(10.0);
                let bar_y = 4.0;
                let bar_h = hf - 8.0;

                // Left segment (Existing OS / Remaining free)
                if left_w >= 2.0 {
                    draw_rounded_rect(cr, 0.0, bar_y, left_w, bar_h, 10.0);
                    cr.set_source_rgba(0.90, 0.65, 0.04, 0.34);
                    let _ = cr.fill_preserve();
                    cr.set_source_rgba(0.90, 0.65, 0.04, 0.85);
                    cr.set_line_width(1.5);
                    let _ = cr.stroke();
                }

                // Right segment (Parch Linux)
                draw_rounded_rect(cr, right_x, bar_y, right_w, bar_h, 10.0);
                cr.set_source_rgba(0.18, 0.76, 0.49, 0.36);
                let _ = cr.fill_preserve();
                cr.set_source_rgba(0.18, 0.76, 0.49, 0.90);
                cr.set_line_width(1.5);
                let _ = cr.stroke();

                // Interactive drag handle pill between bars
                let hx = left_w + 1.5;
                let hw = gap - 3.0;
                draw_rounded_rect(cr, hx, bar_y + 4.0, hw, bar_h - 8.0, 4.0);
                cr.set_source_rgba(0.85, 0.88, 0.94, 0.90);
                let _ = cr.fill();

                // Text labels inside bars
                cr.set_font_size(12.5);
                let left_text = if opt.part.is_some() {
                    format!("{left_gib:.1} GiB")
                } else {
                    format!("Free {left_gib:.1} GiB")
                };
                let right_text = format!("Parch {parch_gib:.1} GiB");

                cr.set_source_rgba(0.96, 0.96, 0.98, 0.95);
                if let Ok(ext) = cr.text_extents(&left_text) {
                    if ext.width() + 14.0 < left_w {
                        cr.move_to((left_w - ext.width()) / 2.0, bar_y + bar_h / 2.0 + 4.5);
                        let _ = cr.show_text(&left_text);
                    }
                }
                if let Ok(ext) = cr.text_extents(&right_text) {
                    if ext.width() + 14.0 < right_w {
                        cr.move_to(
                            right_x + (right_w - ext.width()) / 2.0,
                            bar_y + bar_h / 2.0 + 4.5,
                        );
                        let _ = cr.show_text(&right_text);
                    }
                }
            });

        // Mouse drag support on Alongside bar
        self.imp()
            .alongside_split_bar
            .set_cursor_from_name(Some("ew-resize"));
        let drag = gtk4::GestureDrag::new();
        let drag_start_parch = Rc::new(Cell::new(0.0_f64));
        {
            let obj_c = self.clone();
            let sp_c = Rc::clone(&drag_start_parch);
            drag.connect_drag_begin(move |_, _, _| {
                sp_c.set(obj_c.imp().alongside_spin_row.value());
            });
        }
        {
            let obj_c = self.clone();
            let sp_c = Rc::clone(&drag_start_parch);
            drag.connect_drag_update(move |_, offset_x, _| {
                let imp = obj_c.imp();
                let w = imp.alongside_split_bar.width().max(100) as f64;
                let opts = imp.alongside_options.borrow();
                let idx = imp.alongside_target_row.selected() as usize;
                let Some(opt) = opts.get(idx) else {
                    return;
                };
                let total_gib = (opt.orig_mib as f64 / 1024.0).max(1.0);
                // Dragging right grows Left (shrinks Parch); dragging left grows Parch
                let delta_gib = -(offset_x / w) * total_gib;
                let adj = imp.alongside_spin_row.adjustment();
                let clamped = (sp_c.get() + delta_gib).clamp(adj.lower(), adj.upper());
                drop(opts);
                imp.alongside_spin_row
                    .set_value((clamped * 10.0).round() / 10.0);
            });
        }
        self.imp().alongside_split_bar.add_controller(drag);
    }

    fn is_fs_or_slot_resizable(slot: &DiskSlot) -> bool {
        if slot.is_free || slot.part_type == "extended" {
            return false;
        }
        slot.is_new
            || slot.format_pending
            || matches!(
                slot.filesystem.to_lowercase().as_str(),
                "btrfs"
                    | "ext4"
                    | "ext3"
                    | "ext2"
                    | "ntfs"
                    | "ntfs3"
                    | "fat32"
                    | "vfat"
                    | "unformatted"
                    | "linux-swap"
                    | "swap"
            )
    }

    fn can_resize_left(disk_slots: &[DiskSlot], idx: usize) -> bool {
        let Some(s) = disk_slots.get(idx) else {
            return false;
        };
        let prev_free = idx > 0
            && disk_slots
                .get(idx - 1)
                .is_some_and(|p| p.is_free && p.in_extended == s.in_extended);
        Self::is_fs_or_slot_resizable(s) && prev_free
    }

    fn can_resize_right(disk_slots: &[DiskSlot], idx: usize) -> bool {
        let Some(s) = disk_slots.get(idx) else {
            return false;
        };
        let next_free = disk_slots
            .get(idx + 1)
            .is_some_and(|n| n.is_free && n.in_extended == s.in_extended);
        Self::is_fs_or_slot_resizable(s) && (s.size_mib > 128 || next_free)
    }

    fn is_slot_resizable(disk_slots: &[DiskSlot], idx: usize) -> bool {
        Self::can_resize_left(disk_slots, idx) || Self::can_resize_right(disk_slots, idx)
    }

    fn hit_resize_edge(
        segs: &[RenderedSegment],
        mx: f64,
        sel: isize,
        selected_only: bool,
    ) -> Option<(RenderedSegment, ResizeEdge)> {
        let check_seg = |seg: &RenderedSegment| -> Option<ResizeEdge> {
            if seg.slot.is_free {
                return None;
            }
            let dl = if seg.can_resize_left {
                (mx - seg.x0).abs()
            } else {
                f64::INFINITY
            };
            let dr = if seg.can_resize_right {
                (mx - seg.x1).abs()
            } else {
                f64::INFINITY
            };
            if dl <= 10.0 && dl <= dr {
                Some(ResizeEdge::Left)
            } else if dr <= 10.0 {
                Some(ResizeEdge::Right)
            } else {
                None
            }
        };

        if let Some(seg) = segs.iter().find(|s| s.slot_idx as isize == sel) {
            if let Some(edge) = check_seg(seg) {
                return Some((seg.clone(), edge));
            }
        }
        if selected_only {
            return None;
        }
        for seg in segs {
            if let Some(edge) = check_seg(seg) {
                return Some((seg.clone(), edge));
            }
        }
        None
    }

    fn setup_manual_bar(&self, state: &SharedState) {
        let obj_c = self.clone();
        self.imp()
            .manual_partition_bar
            .set_draw_func(move |_da, cr, w, h| {
                let wf = w as f64;
                let hf = h as f64;
                let imp = obj_c.imp();

                // Background trough
                draw_rounded_rect(cr, 0.0, 2.0, wf, hf - 4.0, 10.0);
                cr.set_source_rgba(0.45, 0.46, 0.50, 0.14);
                let _ = cr.fill();

                let Some(disk) = obj_c.active_manual_disk() else {
                    return;
                };
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_default();
                if slots.is_empty() {
                    return;
                }

                struct DrawItem {
                    real_idx: Option<usize>,
                    slot: DiskSlot,
                    eff_size: u64,
                    can_l: bool,
                    can_r: bool,
                }

                let drag_ov = *imp.drag_preview.borrow();
                let mut items: Vec<DrawItem> = Vec::with_capacity(slots.len() + 1);
                for (i, s) in slots.iter().enumerate() {
                    let can_l = Self::can_resize_left(&slots, i);
                    let can_r = Self::can_resize_right(&slots, i);
                    if let Some(ov) = drag_ov {
                        if ov.edge == ResizeEdge::Left && i + 1 == ov.slot_idx && s.is_free {
                            let combined = s.size_mib + slots[ov.slot_idx].size_mib;
                            let rem_free = combined.saturating_sub(ov.size_mib);
                            if rem_free > 0 {
                                items.push(DrawItem {
                                    real_idx: Some(i),
                                    slot: s.clone(),
                                    eff_size: rem_free,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                        if ov.edge == ResizeEdge::Left
                            && i == ov.slot_idx
                            && (i == 0 || !slots[i - 1].is_free)
                            && ov.size_mib < s.size_mib
                        {
                            let virt = DiskSlot::free(
                                &disk.path,
                                s.start_mib,
                                s.size_mib - ov.size_mib,
                                s.in_extended,
                            );
                            items.push(DrawItem {
                                real_idx: None,
                                eff_size: virt.size_mib,
                                slot: virt,
                                can_l: false,
                                can_r: false,
                            });
                        }
                        if i == ov.slot_idx {
                            items.push(DrawItem {
                                real_idx: Some(i),
                                slot: s.clone(),
                                eff_size: ov.size_mib.max(1),
                                can_l,
                                can_r,
                            });
                            let has_next_free = slots.get(i + 1).is_some_and(|n| n.is_free);
                            if ov.edge == ResizeEdge::Right
                                && !has_next_free
                                && ov.size_mib < s.size_mib
                            {
                                let virt = DiskSlot::free(
                                    &disk.path,
                                    s.start_mib + ov.size_mib,
                                    s.size_mib - ov.size_mib,
                                    s.in_extended,
                                );
                                items.push(DrawItem {
                                    real_idx: None,
                                    eff_size: virt.size_mib,
                                    slot: virt,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                        if ov.edge == ResizeEdge::Right && i == ov.slot_idx + 1 && s.is_free {
                            let combined = slots[ov.slot_idx].size_mib + s.size_mib;
                            let rem_free = combined.saturating_sub(ov.size_mib);
                            if rem_free > 0 {
                                items.push(DrawItem {
                                    real_idx: Some(i),
                                    slot: s.clone(),
                                    eff_size: rem_free,
                                    can_l: false,
                                    can_r: false,
                                });
                            }
                            continue;
                        }
                    }
                    items.push(DrawItem {
                        real_idx: Some(i),
                        slot: s.clone(),
                        eff_size: s.size_mib,
                        can_l,
                        can_r,
                    });
                }

                let total_mib = items.iter().map(|it| it.eff_size).sum::<u64>().max(1);
                let pad_x = 4.0;
                let bar_w = (wf - 2.0 * pad_x).max(20.0);
                let gap = 3.0;
                let n = items.len();
                let avail_w = (bar_w - gap * (n.saturating_sub(1) as f64)).max(20.0);
                let min_seg = 18.0_f64.min(avail_w / n as f64);

                // Compute proportional pixel widths with small visual floor for tiny EFI slices
                let raw_ws: Vec<f64> = items
                    .iter()
                    .map(|it| avail_w * (it.eff_size as f64 / total_mib as f64))
                    .collect();
                let deficit: f64 = raw_ws.iter().map(|&r| (min_seg - r).max(0.0)).sum();
                let surplus: f64 = raw_ws.iter().map(|&r| (r - min_seg).max(0.0)).sum();

                let mut segs = Vec::with_capacity(slots.len());
                let mut x = pad_x;
                let right_edge_limit = wf - pad_x;
                let sel_idx = imp.selected_slot_idx.get();

                let draw_grip = |gx: f64, bar_y: f64, bar_h: f64| {
                    let pill_w = 3.6;
                    let pill_h = (bar_h - 14.0).max(10.0);
                    let pill_y = bar_y + (bar_h - pill_h) / 2.0;
                    draw_rounded_rect(cr, gx - 0.8, pill_y - 0.8, pill_w + 1.6, pill_h + 1.6, 2.4);
                    cr.set_source_rgba(0.04, 0.07, 0.12, 0.55);
                    let _ = cr.fill();
                    draw_rounded_rect(cr, gx, pill_y, pill_w, pill_h, 1.8);
                    cr.set_source_rgba(0.97, 0.98, 1.0, 0.98);
                    let _ = cr.fill();
                };

                for (pos, item) in items.iter().enumerate() {
                    let mut seg_w = if raw_ws[pos] <= min_seg {
                        min_seg
                    } else if surplus > 0.0 {
                        raw_ws[pos] - deficit * ((raw_ws[pos] - min_seg) / surplus)
                    } else {
                        raw_ws[pos]
                    };
                    if pos + 1 == n {
                        seg_w = (right_edge_limit - x).max(min_seg);
                    }

                    let bar_y = 4.0;
                    let bar_h = hf - 8.0;
                    let slot = &item.slot;
                    let (r, g, b, a) = fs_rgba(slot);
                    draw_rounded_rect(cr, x, bar_y, seg_w, bar_h, 7.0);
                    cr.set_source_rgba(r, g, b, a);
                    let _ = cr.fill_preserve();

                    let is_selected = item.real_idx.is_some_and(|idx| sel_idx == idx as isize);
                    if is_selected {
                        cr.set_source_rgba(0.42, 0.72, 1.0, 0.98);
                        cr.set_line_width(2.2);
                    } else if slot.part_type == "extended" {
                        cr.set_source_rgba(0.24, 0.78, 0.92, 0.75);
                        cr.set_dash(&[5.0, 3.0], 0.0);
                        cr.set_line_width(1.6);
                    } else if slot.is_free {
                        cr.set_source_rgba(0.60, 0.62, 0.66, 0.45);
                        cr.set_dash(&[4.0, 3.0], 0.0);
                        cr.set_line_width(1.2);
                    } else {
                        cr.set_source_rgba(r, g, b, 0.80);
                        cr.set_line_width(1.2);
                    }
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);

                    // Visual indicator bar for Logical / Free-in-Extended container slots
                    if slot.in_extended && seg_w >= 8.0 {
                        cr.set_source_rgba(0.24, 0.78, 0.92, 0.85);
                        cr.rectangle(x + 2.0, bar_y + bar_h - 3.5, (seg_w - 4.0).max(2.0), 2.5);
                        let _ = cr.fill();
                    }

                    // Draw drag grip handle(s) on selected resizable partition
                    if is_selected && seg_w >= 18.0 {
                        if item.can_l {
                            let gx = x + if seg_w >= 26.0 { 5.0 } else { 3.5 };
                            draw_grip(gx, bar_y, bar_h);
                        }
                        if item.can_r {
                            let gx = x + seg_w - if seg_w >= 26.0 { 8.6 } else { 7.1 };
                            draw_grip(gx, bar_y, bar_h);
                        }
                    }

                    // Label
                    let lbl = if slot.is_free {
                        if slot.in_extended {
                            format!("Free [Ext] ({})", format_mib(item.eff_size))
                        } else {
                            format!("Free ({})", format_mib(item.eff_size))
                        }
                    } else if slot.part_type == "extended" {
                        format!(
                            "Extended {} ({})",
                            slot.partition_path.rsplit('/').next().unwrap_or("Ext"),
                            format_mib(item.eff_size)
                        )
                    } else if !slot.mountpoint.is_empty() {
                        format!("{} ({})", slot.mountpoint, format_mib(item.eff_size))
                    } else {
                        format!(
                            "{} ({})",
                            slot.partition_path.rsplit('/').next().unwrap_or("Part"),
                            format_mib(item.eff_size)
                        )
                    };
                    cr.set_font_size(11.5);
                    cr.set_source_rgba(0.96, 0.97, 0.99, 0.95);
                    if let Ok(ext) = cr.text_extents(&lbl) {
                        let inset = if is_selected && (item.can_l || item.can_r) {
                            22.0
                        } else {
                            12.0
                        };
                        if ext.width() + inset < seg_w {
                            cr.move_to(x + (seg_w - ext.width()) / 2.0, bar_y + bar_h / 2.0 + 4.0);
                            let _ = cr.show_text(&lbl);
                        }
                    }

                    if let Some(real_idx) = item.real_idx {
                        segs.push(RenderedSegment {
                            slot_idx: real_idx,
                            x0: x,
                            x1: x + seg_w,
                            slot: slot.clone(),
                            can_resize_left: item.can_l,
                            can_resize_right: item.can_r,
                        });
                    }
                    x += seg_w + gap;
                }

                *imp.rendered_segments.borrow_mut() = segs;
            });

        // Motion cursor feedback (`ew-resize` near resizable border of selected partition)
        let motion = gtk4::EventControllerMotion::new();
        {
            let obj_c = self.clone();
            motion.connect_motion(move |_, mx, _| {
                let imp = obj_c.imp();
                let segs = imp.rendered_segments.borrow();
                let sel = imp.selected_slot_idx.get();
                let on_edge = Self::hit_resize_edge(&segs, mx, sel, true).is_some();
                imp.manual_partition_bar.set_cursor_from_name(if on_edge {
                    Some("ew-resize")
                } else {
                    Some("pointer")
                });
            });
        }
        self.imp().manual_partition_bar.add_controller(motion);

        // Click to select partition / free space
        let click = gtk4::GestureClick::new();
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            click.connect_pressed(move |_, n_press, x, _| {
                let seg_idx = obj_c
                    .imp()
                    .rendered_segments
                    .borrow()
                    .iter()
                    .find(|s| x >= s.x0 && x <= s.x1)
                    .map(|s| s.slot_idx);
                if let Some(i) = seg_idx {
                    obj_c.imp().selected_slot_idx.set(i as isize);
                    if let Some(row) = obj_c.imp().partitions_list.row_at_index(i as i32) {
                        obj_c.imp().partitions_list.select_row(Some(&row));
                    }
                    obj_c.select_slot_visual_only(i as isize, &st_c);
                    if n_press == 2 {
                        if obj_c.selected_slot().is_some_and(|s| s.is_free) {
                            obj_c.prompt_create_partition(&st_c);
                        } else {
                            obj_c.prompt_edit_partition(&st_c);
                        }
                    }
                }
            });
        }
        self.imp().manual_partition_bar.add_controller(click);

        // Drag left or right border handle on Manual bar to resize visually with mouse!
        let drag = gtk4::GestureDrag::new();
        struct DragCtx {
            slot_idx: usize,
            edge: ResizeEdge,
            orig_start: u64,
            orig_size: u64,
            min_mib: u64,
            max_mib: u64,
            px_per_mib: f64,
            disk: DiskInfo,
        }
        let drag_ctx: Rc<RefCell<Option<DragCtx>>> = Rc::new(RefCell::new(None));
        {
            let obj_c = self.clone();
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_begin(move |_, start_x, _| {
                *dc.borrow_mut() = None;
                let Some(disk) = obj_c.active_manual_disk() else {
                    return;
                };
                let imp = obj_c.imp();
                let segs = imp.rendered_segments.borrow();
                let sel = imp.selected_slot_idx.get();
                let hit = Self::hit_resize_edge(&segs, start_x, sel, false);
                drop(segs);
                let Some((seg, edge)) = hit else {
                    return;
                };
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_default();
                let allowed = match edge {
                    ResizeEdge::Left => Self::can_resize_left(&slots, seg.slot_idx),
                    ResizeEdge::Right => Self::can_resize_right(&slots, seg.slot_idx),
                };
                if !allowed {
                    return;
                }
                let max_mib = match edge {
                    ResizeEdge::Right => obj_c.max_partition_size_mib(&disk.path, seg.slot_idx),
                    ResizeEdge::Left => {
                        let prev_free = if seg.slot_idx > 0
                            && slots.get(seg.slot_idx - 1).is_some_and(|p| p.is_free)
                        {
                            slots[seg.slot_idx - 1].size_mib
                        } else {
                            0
                        };
                        seg.slot.size_mib + prev_free
                    }
                };
                let part_meta = disk
                    .partitions
                    .iter()
                    .find(|p| p.path == seg.slot.partition_path)
                    .cloned();
                let probed_min_mib = if !seg.slot.is_new && !seg.slot.format_pending {
                    part_meta
                        .as_ref()
                        .and_then(|p| p.estimated_min_bytes)
                        .map(|b| b.div_ceil(1024 * 1024).max(128))
                } else {
                    None
                };
                let hib_locked = !seg.slot.is_new
                    && !seg.slot.format_pending
                    && part_meta.as_ref().is_some_and(|p| p.hibernated_ntfs);
                let mut min_mib =
                    seg.slot
                        .size_mib
                        .min(if seg.slot.size_mib > 256 { 128 } else { 32 });
                if let Some(p_min) = probed_min_mib {
                    min_mib = min_mib.max(p_min.min(seg.slot.size_mib));
                }
                if hib_locked {
                    min_mib = seg.slot.size_mib;
                }
                let total_mib = slots.iter().map(|s| s.size_mib).sum::<u64>().max(1);
                let px_per_mib =
                    ((imp.manual_partition_bar.width().max(200) - 8) as f64) / (total_mib as f64);

                imp.selected_slot_idx.set(seg.slot_idx as isize);
                if let Some(row) = imp.partitions_list.row_at_index(seg.slot_idx as i32) {
                    imp.partitions_list.select_row(Some(&row));
                }
                *dc.borrow_mut() = Some(DragCtx {
                    slot_idx: seg.slot_idx,
                    edge,
                    orig_start: seg.slot.start_mib,
                    orig_size: seg.slot.size_mib,
                    min_mib,
                    max_mib,
                    px_per_mib,
                    disk,
                });
            });
        }
        {
            let obj_c = self.clone();
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_update(move |_, offset_x, _| {
                let guard = dc.borrow();
                let Some(ctx) = guard.as_ref() else {
                    return;
                };
                let delta_mib = (offset_x / ctx.px_per_mib).round() as i64;
                let (target_start, target_size) = match ctx.edge {
                    ResizeEdge::Right => {
                        let sz = ctx
                            .orig_size
                            .saturating_add_signed(delta_mib)
                            .clamp(ctx.min_mib, ctx.max_mib);
                        (ctx.orig_start, sz)
                    }
                    ResizeEdge::Left => {
                        let orig_end = ctx.orig_start + ctx.orig_size;
                        let sz = ctx
                            .orig_size
                            .saturating_add_signed(-delta_mib)
                            .clamp(ctx.min_mib, ctx.max_mib);
                        (orig_end.saturating_sub(sz).max(1), sz)
                    }
                };
                let imp = obj_c.imp();
                *imp.drag_preview.borrow_mut() = Some(DragPreview {
                    slot_idx: ctx.slot_idx,
                    edge: ctx.edge,
                    start_mib: target_start,
                    size_mib: target_size,
                });
                imp.manual_bar_hint.set_text(&format!(
                    "Resizing partition #{}: {} -> {} (release mouse to apply)",
                    ctx.slot_idx + 1,
                    format_mib(ctx.orig_size),
                    format_mib(target_size)
                ));
                imp.manual_partition_bar.queue_draw();
            });
        }
        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let dc = Rc::clone(&drag_ctx);
            drag.connect_drag_end(move |_, _, _| {
                let taken = dc.borrow_mut().take();
                let preview = obj_c.imp().drag_preview.borrow_mut().take();
                obj_c
                    .imp()
                    .manual_bar_hint
                    .set_text(&crate::tr("part-manual-hint"));
                if let (Some(ctx), Some(ov)) = (taken, preview) {
                    obj_c.apply_manual_resize(
                        &st_c,
                        &ctx.disk,
                        ctx.slot_idx,
                        ov.start_mib,
                        ov.size_mib,
                    );
                } else {
                    obj_c.imp().manual_partition_bar.queue_draw();
                }
            });
        }
        self.imp().manual_partition_bar.add_controller(drag);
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

    fn build_initial_slots(&self, disk: &DiskInfo) -> Vec<DiskSlot> {
        self.build_initial_slots_with_ext(disk).0
    }

    fn slot_from_part(
        disk: &DiskInfo,
        p: &PartitionInfo,
        part_type: &str,
        in_extended: bool,
    ) -> DiskSlot {
        let p_start = (p.start_bytes / (1024 * 1024)).max(1);
        let p_size = (p.size_bytes / (1024 * 1024)).max(1);
        DiskSlot {
            disk_path: disk.path.clone(),
            start_mib: p_start,
            size_mib: p_size,
            is_free: false,
            partition_path: p.path.clone(),
            number: p.number,
            filesystem: if part_type == "extended" {
                "extended".into()
            } else if p.fs_type.is_empty() {
                "unformatted".into()
            } else {
                p.fs_type.clone()
            },
            label: p.label.clone(),
            mountpoint: String::new(),
            format_pending: false,
            is_new: false,
            flags: p.flags.clone(),
            part_type: part_type.to_string(),
            in_extended,
        }
    }

    fn build_initial_slots_with_ext(
        &self,
        disk: &DiskInfo,
    ) -> (Vec<DiskSlot>, Option<ExtendedContainer>) {
        let total_mib = (disk.size_bytes / (1024 * 1024)).saturating_sub(1).max(2);
        let is_mbr = is_mbr_table(&disk.partition_table);
        let mut slots = Vec::new();
        let mut cursor = 1u64;
        let mut parts = disk.partitions.clone();
        parts.sort_by_key(|p| p.start_bytes);

        let ext_part = if is_mbr {
            parts
                .iter()
                .find(|p| is_extended_part_type(&p.part_type))
                .cloned()
        } else {
            None
        };

        let ext_container = ext_part.as_ref().map(|ep| {
            let s = (ep.start_bytes / (1024 * 1024)).max(1);
            let sz = (ep.size_bytes / (1024 * 1024)).max(1);
            ExtendedContainer {
                number: ep.number,
                path: ep.path.clone(),
                start_mib: s,
                end_mib: s + sz,
                is_new: false,
            }
        });

        let mut inner_parts: Vec<PartitionInfo> = Vec::new();
        let mut outer_items: Vec<(u64, bool, PartitionInfo)> = Vec::new();
        if let Some(ref ext) = ext_part {
            let ext_s = (ext.start_bytes / (1024 * 1024)).max(1);
            let ext_e = ext_s + (ext.size_bytes / (1024 * 1024)).max(1);
            outer_items.push((ext_s, true, ext.clone()));
            for p in &parts {
                if p.path == ext.path || is_extended_part_type(&p.part_type) {
                    continue;
                }
                let ps = (p.start_bytes / (1024 * 1024)).max(1);
                if p.number >= 5 || (ps >= ext_s && ps < ext_e) {
                    inner_parts.push(p.clone());
                } else {
                    outer_items.push((ps, false, p.clone()));
                }
            }
            outer_items.sort_by_key(|(s, _, _)| *s);
        } else {
            for p in &parts {
                let ps = (p.start_bytes / (1024 * 1024)).max(1);
                outer_items.push((ps, false, p.clone()));
            }
        }

        for (p_start, is_ext, p) in outer_items {
            let p_size = (p.size_bytes / (1024 * 1024)).max(1);
            if p_start > cursor && (p_start - cursor) >= 16 {
                slots.push(DiskSlot::free(&disk.path, cursor, p_start - cursor, false));
            }
            if is_ext {
                let ext_end = p_start + p_size;
                if inner_parts.is_empty() {
                    slots.push(Self::slot_from_part(disk, &p, "extended", false));
                } else {
                    let mut inner_cur = (p_start + 1).min(ext_end);
                    let mut max_inner_end = p_start + p_size;
                    for lp in &inner_parts {
                        let ls = (lp.start_bytes / (1024 * 1024)).max(1);
                        let lsz = (lp.size_bytes / (1024 * 1024)).max(1);
                        if ls > inner_cur && (ls - inner_cur) >= 16 {
                            slots.push(DiskSlot::free(&disk.path, inner_cur, ls - inner_cur, true));
                        }
                        slots.push(Self::slot_from_part(disk, lp, "logical", true));
                        inner_cur = inner_cur.max(ls + lsz + 1);
                        max_inner_end = max_inner_end.max(ls + lsz);
                    }
                    if ext_end > inner_cur && (ext_end - inner_cur) >= 16 {
                        slots.push(DiskSlot::free(
                            &disk.path,
                            inner_cur,
                            ext_end - inner_cur,
                            true,
                        ));
                    }
                    cursor = cursor.max(max_inner_end);
                }
                cursor = cursor.max(ext_end);
            } else {
                let pt = if is_mbr { "primary" } else { "" };
                slots.push(Self::slot_from_part(disk, &p, pt, false));
                cursor = cursor.max(p_start + p_size);
            }
        }

        if total_mib > cursor && (total_mib - cursor) >= 16 {
            slots.push(DiskSlot::free(
                &disk.path,
                cursor,
                total_mib - cursor,
                false,
            ));
        }

        if slots.is_empty() && total_mib > 2 {
            slots.push(DiskSlot::free(&disk.path, 1, total_mib - 1, false));
        }
        (slots, ext_container)
    }

    fn coalesce_free(&self, slots: Vec<DiskSlot>) -> Vec<DiskSlot> {
        let mut merged: Vec<DiskSlot> = Vec::new();
        for s in slots {
            if let Some(last) = merged.last_mut() {
                if last.is_free && s.is_free && last.in_extended == s.in_extended {
                    last.size_mib += s.size_mib;
                    continue;
                }
            }
            if !s.is_free || s.size_mib >= 1 {
                merged.push(s);
            }
        }
        merged
    }

    fn next_partition_alloc(disk: &DiskInfo, in_extended: bool) -> (u32, String, bool) {
        let used_nums: BTreeSet<u32> = disk
            .partitions
            .iter()
            .filter(|p| p.number > 0)
            .map(|p| p.number)
            .collect();
        if is_mbr_table(&disk.partition_table) {
            if in_extended {
                let mut n = 5u32;
                while used_nums.contains(&n) {
                    n += 1;
                }
                return (n, "logical".to_string(), false);
            }
            let used_prim_cnt = disk
                .partitions
                .iter()
                .filter(|p| (1..=4).contains(&p.number))
                .count();
            if used_prim_cnt >= 4 {
                return (0, "primary".to_string(), true);
            }
            let mut n = 1u32;
            while n <= 4 && used_nums.contains(&n) {
                n += 1;
            }
            return (n, "primary".to_string(), false);
        }
        let mut n = 1u32;
        while used_nums.contains(&n) {
            n += 1;
        }
        (n, String::new(), false)
    }

    pub fn refresh_for_bootloader(&self, state: &SharedState) {
        self.configure_alongside_slider(state);
        self.configure_erase_home_slider(state);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }

    pub fn sync_from_probe(&self, probe: &SystemProbe, state: &SharedState) {
        let imp = self.imp();
        *imp.disks.borrow_mut() = probe.disks.clone();
        let eligible: Vec<DiskInfo> = probe
            .disks
            .iter()
            .filter(|d| !d.is_live_media)
            .cloned()
            .collect();
        *imp.eligible_disks.borrow_mut() = eligible.clone();

        let is_esp_part = |p: &PartitionInfo| {
            p.part_type
                .eq_ignore_ascii_case("c12a7328-f81f-11d2-ba4b-00a0c93ec93b")
                || p.flags
                    .iter()
                    .any(|f| f.eq_ignore_ascii_case("esp") || f.eq_ignore_ascii_case("boot"))
        };
        let is_vfat_efi_candidate = |p: &PartitionInfo| {
            p.fs_type.eq_ignore_ascii_case("vfat") && p.size_bytes <= 2 * 1024 * 1024 * 1024
        };
        let system_efi = eligible
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| is_vfat_efi_candidate(p) && is_esp_part(p))
            .or_else(|| {
                eligible
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| is_vfat_efi_candidate(p))
            })
            .map(|p| p.path.clone());

        let mut d_labels = Vec::new();
        let mut part_choices = vec![String::new()];
        let mut part_labels = vec!["(None)".to_string()];

        imp.disk_slots.borrow_mut().clear();
        imp.disk_tables.borrow_mut().clear();
        imp.disk_extended.borrow_mut().clear();
        imp.alongside_options.borrow_mut().clear();
        imp.selected_slot_idx.set(-1);
        {
            let mut st = state.borrow_mut();
            st.request.storage.operations.clear();
            st.request.storage.alongside = None;
            st.request.storage.manual = None;
        }

        for d in &eligible {
            let kind = if d.is_rotational { "HDD" } else { "SSD/NVMe" };
            d_labels.push(format!(
                "{} — {} ({}, {kind})",
                d.path,
                d.model,
                format_gib(d.size_bytes)
            ));
            let (init_slots, ext_info) = self.build_initial_slots_with_ext(d);
            imp.disk_slots
                .borrow_mut()
                .insert(d.path.clone(), init_slots);
            if let Some(ext) = ext_info {
                imp.disk_extended.borrow_mut().insert(d.path.clone(), ext);
            }
            imp.disk_tables.borrow_mut().insert(
                d.path.clone(),
                if d.partition_table.is_empty() {
                    "none".into()
                } else {
                    d.partition_table.clone()
                },
            );

            let efi_on_disk = d
                .partitions
                .iter()
                .find(|p| is_vfat_efi_candidate(p) && is_esp_part(p))
                .or_else(|| d.partitions.iter().find(|p| is_vfat_efi_candidate(p)))
                .map(|p| p.path.clone());

            let (chosen_efi, from_other) = match (&efi_on_disk, &system_efi) {
                (Some(local), _) => (local.clone(), false),
                (None, Some(sys)) => (sys.clone(), true),
                (None, None) => (String::new(), false),
            };

            let slots = self.build_initial_slots(d);
            for s in slots {
                if s.is_free && s.size_mib >= 10_240 && !d.partitions.is_empty() {
                    let (new_root_number, part_type, mbr_slots_full) =
                        Self::next_partition_alloc(d, s.in_extended);
                    imp.alongside_options.borrow_mut().push(AlongsideOption {
                        disk: d.clone(),
                        part: None,
                        efi_partition: chosen_efi.clone(),
                        efi_from_other_disk: from_other,
                        shrink_start_mib: s.start_mib,
                        orig_mib: s.size_mib,
                        min_existing_mib: 0,
                        new_root_number,
                        part_type,
                        mbr_slots_full,
                        hibernated: false,
                    });
                }
            }

            for p in &d.partitions {
                let p_in_ext = is_mbr_table(&d.partition_table) && p.number >= 5;
                let (new_root_number, part_type, mbr_slots_full) =
                    Self::next_partition_alloc(d, p_in_ext);
                let fs_desc = if p.fs_type.is_empty() {
                    "unformatted"
                } else {
                    &p.fs_type
                };
                part_choices.push(p.path.clone());
                part_labels.push(format!(
                    "{} ({}, {fs_desc})",
                    p.path,
                    format_gib(p.size_bytes)
                ));

                let p_mib = p.size_bytes / (1024 * 1024);
                let shrinkable_fs = matches!(
                    p.fs_type.to_lowercase().as_str(),
                    "ntfs" | "ntfs3" | "ext4" | "btrfs"
                );
                if shrinkable_fs && p_mib >= 20_480 {
                    let min_bytes = p
                        .estimated_min_bytes
                        .unwrap_or((p.size_bytes / 2).max(10 * 1024 * 1024 * 1024));
                    let min_mib = (min_bytes / (1024 * 1024)).max(8_192);
                    if p_mib >= min_mib + 10_240 {
                        imp.alongside_options.borrow_mut().push(AlongsideOption {
                            disk: d.clone(),
                            part: Some(p.clone()),
                            efi_partition: chosen_efi.clone(),
                            efi_from_other_disk: from_other,
                            shrink_start_mib: (p.start_bytes / (1024 * 1024)).max(1),
                            orig_mib: p_mib,
                            min_existing_mib: min_mib,
                            new_root_number,
                            part_type: part_type.clone(),
                            mbr_slots_full,
                            hibernated: p.hibernated_ntfs,
                        });
                    }
                }
            }
        }

        if d_labels.is_empty() {
            d_labels.push("No eligible non-live disks detected".to_string());
        }
        let d_refs: Vec<&str> = d_labels.iter().map(String::as_str).collect();
        imp.syncing_ui.set(true);
        imp.disk_row
            .set_model(Some(&gtk4::StringList::new(&d_refs)));
        imp.manual_disk_row
            .set_model(Some(&gtk4::StringList::new(&d_refs)));
        let can_raid = imp.eligible_disks.borrow().len() >= 2;
        imp.erase_raid_row.set_sensitive(can_raid);
        if !can_raid {
            imp.erase_raid_row.set_active(false);
            imp.erase_raid_row
                .set_subtitle(&crate::tr("part-raid-need-more"));
        } else {
            imp.erase_raid_row.set_subtitle(&crate::tr("part-raid-sub"));
        }
        self.rebuild_raid_disk_checkboxes(state);

        *imp.part_choices.borrow_mut() = part_choices;
        let p_refs: Vec<&str> = part_labels.iter().map(String::as_str).collect();
        let p_model = gtk4::StringList::new(&p_refs);
        imp.refresh_root_row.set_model(Some(&p_model));
        imp.refresh_efi_row.set_model(Some(&p_model));
        imp.refresh_home_row.set_model(Some(&p_model));

        let al_opts = imp.alongside_options.borrow();
        let al_labels: Vec<String> = if al_opts.is_empty() {
            vec!["No shrinkable OS partition or free dual-boot space detected".to_string()]
        } else {
            al_opts
                .iter()
                .map(|o| {
                    if let Some(ref p) = o.part {
                        let os = if p.os_hint.is_empty() {
                            &p.fs_type
                        } else {
                            &p.os_hint
                        };
                        format!(
                            "Shrink {} — {} ({}, min {:.1} GiB)",
                            p.path,
                            os,
                            format_gib(p.size_bytes),
                            o.min_existing_mib as f64 / 1024.0
                        )
                    } else {
                        format!(
                            "Use Free Space on {} ({:.1} GiB unallocated)",
                            o.disk.path,
                            o.orig_mib as f64 / 1024.0
                        )
                    }
                })
                .collect()
        };
        drop(al_opts);
        let al_refs: Vec<&str> = al_labels.iter().map(String::as_str).collect();
        imp.alongside_target_row
            .set_model(Some(&gtk4::StringList::new(&al_refs)));
        imp.syncing_ui.set(false);

        self.configure_alongside_slider(state);
        self.configure_erase_home_slider(state);
        imp.refresh_home_probes.borrow_mut().clear();
        *imp.refresh_home_probing.borrow_mut() = None;
        self.rebuild_refresh_home_targets(state);
        self.update_refresh_home_ui(state);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }

    fn resolve_worker_bin(config_dir: Option<&std::path::Path>) -> Vec<String> {
        let on_path = std::env::var("PATH")
            .ok()
            .and_then(|paths| {
                paths
                    .split(':')
                    .map(|dir| std::path::Path::new(dir).join("parch-worker"))
                    .find(|p| p.is_file())
            })
            .is_some();
        let exe = if on_path {
            "parch-worker".to_string()
        } else if let Ok(cur) = std::env::current_exe() {
            let mut found = None;
            for anc in cur.ancestors().skip(1).take(6) {
                for cand in [anc.join("parch-worker"), anc.join("debug/parch-worker")] {
                    if cand.is_file() {
                        found = Some(cand.to_string_lossy().to_string());
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            found.unwrap_or_else(|| "parch-worker".to_string())
        } else {
            "parch-worker".to_string()
        };
        let mut cmd = vec![exe];
        if let Some(cdir) = config_dir {
            cmd.push("--config-dir".into());
            cmd.push(cdir.to_string_lossy().to_string());
        }
        cmd
    }

    fn set_refresh_home_status(
        &self,
        pill_label: &str,
        css_class: &str,
        subtitle: &str,
        feasible: bool,
        reason: &str,
    ) {
        let imp = self.imp();
        imp.refresh_home_check_row.set_subtitle(subtitle);
        imp.refresh_home_feasible.set(feasible);
        *imp.refresh_home_status_reason.borrow_mut() = reason.to_string();
        if let Some(ref pill) = *imp.refresh_home_status_pill.borrow() {
            pill.set_text(pill_label);
            for cls in ["status-pass", "status-warn", "status-fail", "status-info"] {
                pill.remove_css_class(cls);
            }
            pill.add_css_class(css_class);
        }
    }

    fn compute_target_max_avail_mib(
        &self,
        opt: &RefreshHomeTargetOption,
        root_part: &str,
        cached_probe: Option<&RefreshHomeProbe>,
    ) -> (u64, u64) {
        let Some(ref p) = opt.part else {
            return (0, opt.orig_mib);
        };
        let mib = 1024 * 1024;
        let is_btrfs = p.fs_type.eq_ignore_ascii_case("btrfs");
        let fs_floor_mib = if p.path == root_part {
            let probe_used = cached_probe
                .filter(|pr| pr.root_used_bytes > 0)
                .map(|pr| pr.root_used_bytes);
            let headroom = if is_btrfs { 1536 * mib } else { 512 * mib };
            let raw_min = probe_used
                .map(|u| u.saturating_add(headroom))
                .or(p.estimated_min_bytes)
                .unwrap_or_else(|| (p.size_bytes / 2).max(MIN_SPLIT_REFRESH_ROOT_MIB * mib));
            (raw_min.div_ceil(mib)).max(MIN_SPLIT_REFRESH_ROOT_MIB)
        } else {
            let raw_min = p
                .estimated_min_bytes
                .unwrap_or_else(|| (p.size_bytes / 2).max(4096 * mib));
            (raw_min.div_ceil(mib)).max(4096)
        };
        let avail = opt.orig_mib.saturating_sub(fs_floor_mib);
        (fs_floor_mib, avail)
    }

    fn rebuild_refresh_home_targets(&self, state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let eligible = imp.eligible_disks.borrow().clone();

        let mut free_opts = Vec::new();
        let mut root_opts = Vec::new();
        let mut other_part_opts = Vec::new();

        for d in &eligible {
            if !d.partitions.is_empty() {
                for slot in self.build_initial_slots(d) {
                    if slot.is_free && slot.size_mib >= 2048 {
                        let (new_home_number, part_type, mbr_slots_full) =
                            Self::next_partition_alloc(d, slot.in_extended);
                        free_opts.push(RefreshHomeTargetOption {
                            disk: d.clone(),
                            part: None,
                            start_mib: slot.start_mib,
                            orig_mib: slot.size_mib,
                            new_home_number,
                            part_type,
                            mbr_slots_full,
                            hibernated: false,
                        });
                    }
                }
            }

            for p in &d.partitions {
                let p_in_ext = is_mbr_table(&d.partition_table) && p.number >= 5;
                let (new_home_number, part_type, mbr_slots_full) =
                    Self::next_partition_alloc(d, p_in_ext);
                let p_mib = p.size_bytes / (1024 * 1024);
                let shrinkable = matches!(
                    p.fs_type.to_lowercase().as_str(),
                    "btrfs" | "ext4" | "ntfs" | "ntfs3"
                );
                if shrinkable && p_mib >= 6144 {
                    let opt = RefreshHomeTargetOption {
                        disk: d.clone(),
                        part: Some(p.clone()),
                        start_mib: (p.start_bytes / (1024 * 1024)).max(1),
                        orig_mib: p_mib,
                        new_home_number,
                        part_type: part_type.clone(),
                        mbr_slots_full,
                        hibernated: p.hibernated_ntfs,
                    };
                    if p.path == root_part {
                        root_opts.push(opt);
                    } else {
                        other_part_opts.push(opt);
                    }
                }
            }
        }

        let mut all = Vec::new();
        all.extend(free_opts);
        all.extend(root_opts);
        all.extend(other_part_opts);

        let probes = imp.refresh_home_probes.borrow();
        let cached_probe = probes.get(&root_part);
        let labels: Vec<String> = if all.is_empty() {
            vec!["No free space or shrinkable partition detected".to_string()]
        } else {
            all.iter()
                .map(|o| {
                    let (_, avail_mib) =
                        self.compute_target_max_avail_mib(o, &root_part, cached_probe);
                    if let Some(ref p) = o.part {
                        let role = if p.path == root_part {
                            "current Root"
                        } else if p.os_hint.is_empty() {
                            &p.fs_type
                        } else {
                            &p.os_hint
                        };
                        format!(
                            "Shrink {} ({role}, {} total — up to {:.1} GiB free for /home)",
                            p.path,
                            format_gib(p.size_bytes),
                            avail_mib as f64 / 1024.0
                        )
                    } else {
                        format!(
                            "Use Unallocated Free Space on {} ({:.1} GiB free)",
                            o.disk.path,
                            avail_mib as f64 / 1024.0
                        )
                    }
                })
                .collect()
        };
        drop(probes);

        let prev_key = {
            let cur = imp.refresh_home_targets.borrow();
            cur.get(imp.refresh_home_target_row.selected() as usize)
                .map(|o| {
                    o.part
                        .as_ref()
                        .map(|p| format!("part:{}", p.path))
                        .unwrap_or_else(|| format!("free:{}:{}", o.disk.path, o.start_mib))
                })
        };

        let restore_idx = prev_key.as_ref().and_then(|key| {
            all.iter().position(|o| {
                let k = o
                    .part
                    .as_ref()
                    .map(|p| format!("part:{}", p.path))
                    .unwrap_or_else(|| format!("free:{}:{}", o.disk.path, o.start_mib));
                &k == key
            })
        });

        *imp.refresh_home_targets.borrow_mut() = all;
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        imp.refresh_home_target_row
            .set_model(Some(&gtk4::StringList::new(&refs)));
        if let Some(idx) = restore_idx {
            imp.refresh_home_target_row.set_selected(idx as u32);
        }
        self.configure_refresh_home_slider(state);
    }

    fn trigger_refresh_home_probe(&self, state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        if root_part.is_empty() {
            return;
        }
        if imp.refresh_home_probes.borrow().contains_key(&root_part) {
            return;
        }
        if imp.refresh_home_probing.borrow().as_deref() == Some(root_part.as_str()) {
            return;
        }

        let st = state.borrow();
        let dry = st.dry_run;
        let part_meta = st
            .probe
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == root_part)
            .cloned();
        let worker_cmd = Self::resolve_worker_bin(st.config_dir.as_deref());
        drop(st);

        *imp.refresh_home_probing.borrow_mut() = Some(root_part.clone());
        let (tx, rx) = std::sync::mpsc::channel::<RefreshHomeProbe>();
        let root_c = root_part.clone();

        std::thread::spawn(move || {
            let res = if nix::unistd::geteuid().is_root() {
                probe_refresh_home(&root_c)
            } else if dry {
                let total = part_meta
                    .as_ref()
                    .map(|p| p.size_bytes)
                    .unwrap_or(40 * 1024 * 1024 * 1024);
                let used_home = 2 * 1024 * 1024 * 1024;
                let root_used = part_meta
                    .as_ref()
                    .and_then(|p| p.estimated_min_bytes)
                    .unwrap_or(10 * 1024 * 1024 * 1024);
                RefreshHomeProbe {
                    root_partition: root_c.clone(),
                    root_fs: part_meta
                        .as_ref()
                        .map(|p| p.fs_type.to_lowercase())
                        .unwrap_or_else(|| "btrfs".into()),
                    root_total_bytes: total,
                    has_home_dir: true,
                    home_source_subpath: "@home".into(),
                    home_used_bytes: used_home,
                    min_recommended_home_bytes: recommended_home_partition_bytes(used_home),
                    root_used_bytes: root_used,
                    error: String::new(),
                }
            } else {
                let has_pkexec = std::env::var("PATH")
                    .ok()
                    .and_then(|paths| {
                        paths
                            .split(':')
                            .map(|dir| std::path::Path::new(dir).join("pkexec"))
                            .find(|p| p.is_file())
                    })
                    .is_some();
                let mut cmd = if has_pkexec {
                    let mut c = std::process::Command::new("pkexec");
                    c.args(&worker_cmd);
                    c
                } else {
                    let mut c = std::process::Command::new(&worker_cmd[0]);
                    c.args(&worker_cmd[1..]);
                    c
                };
                cmd.args(["--probe-refresh-home", &root_c]);
                match cmd.output() {
                    Ok(o) if o.status.success() => {
                        serde_json::from_slice::<RefreshHomeProbe>(&o.stdout).unwrap_or_else(|e| {
                            RefreshHomeProbe {
                                root_partition: root_c.clone(),
                                error: format!("Failed to parse /home inspection output: {e}"),
                                ..Default::default()
                            }
                        })
                    }
                    Ok(o) => {
                        let err_s = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        RefreshHomeProbe {
                            root_partition: root_c.clone(),
                            error: if err_s.is_empty() {
                                "Authorization cancelled or failed while inspecting /home partition.".into()
                            } else {
                                format!("Could not inspect {root_c}: {err_s}")
                            },
                            ..Default::default()
                        }
                    }
                    Err(e) => RefreshHomeProbe {
                        root_partition: root_c.clone(),
                        error: format!("Failed to launch disk inspector: {e}"),
                        ..Default::default()
                    },
                }
            };
            let _ = tx.send(res);
        });

        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        let req_root = root_part;
        glib::timeout_add_local(std::time::Duration::from_millis(60), move || {
            match rx.try_recv() {
                Ok(pr) => {
                    let imp = obj_c.imp();
                    let inspected = pr.root_partition.clone();
                    imp.refresh_home_probes
                        .borrow_mut()
                        .insert(inspected.clone(), pr);
                    if imp.refresh_home_probing.borrow().as_deref() == Some(inspected.as_str()) {
                        *imp.refresh_home_probing.borrow_mut() = None;
                    }
                    obj_c.rebuild_refresh_home_targets(&st_c);
                    obj_c.update_refresh_home_ui(&st_c);
                    obj_c.sync_targets(&st_c);
                    glib::ControlFlow::Break
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let imp = obj_c.imp();
                    if imp.refresh_home_probing.borrow().as_deref() == Some(req_root.as_str()) {
                        *imp.refresh_home_probing.borrow_mut() = None;
                    }
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn configure_refresh_home_slider(&self, _state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let targets = imp.refresh_home_targets.borrow();
        let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize) else {
            imp.refresh_home_size_row.set_sensitive(false);
            return;
        };
        let probes = imp.refresh_home_probes.borrow();
        let cached_probe = probes.get(&root_part);
        let (_, avail_mib) = self.compute_target_max_avail_mib(opt, &root_part, cached_probe);
        let min_needed_mib = cached_probe
            .map(|pr| (pr.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048))
            .unwrap_or(2048);

        let min_gib = (((min_needed_mib as f64) / 1024.0) * 10.0).ceil() / 10.0;
        let max_gib = (((avail_mib as f64) / 1024.0) * 10.0).floor() / 10.0;

        if avail_mib >= min_needed_mib && max_gib >= min_gib {
            let def_gib = if opt.part.is_none() {
                max_gib
            } else {
                ((min_gib * 1.25).max(min_gib)).min(max_gib)
            };
            let def_gib = (def_gib * 10.0).round() / 10.0;
            imp.syncing_refresh_home.set(true);
            let adj = gtk4::Adjustment::new(def_gib, min_gib, max_gib, 0.5, 2.0, 0.0);
            imp.refresh_home_size_row.set_digits(1);
            imp.refresh_home_size_row.set_adjustment(Some(&adj));
            imp.refresh_home_size_row.set_sensitive(true);
            imp.syncing_refresh_home.set(false);
        } else {
            imp.syncing_refresh_home.set(true);
            let adj = gtk4::Adjustment::new(max_gib.max(0.0), 0.0, max_gib.max(0.1), 0.5, 2.0, 0.0);
            imp.refresh_home_size_row.set_digits(1);
            imp.refresh_home_size_row.set_adjustment(Some(&adj));
            imp.refresh_home_size_row.set_sensitive(false);
            imp.syncing_refresh_home.set(false);
        }
    }

    fn update_refresh_home_ui(&self, _state: &SharedState) {
        let imp = self.imp();
        let root_part = self.chosen_refresh_part(&imp.refresh_root_row);
        let existing_home = self.chosen_refresh_part(&imp.refresh_home_row);

        let has_existing_home = !existing_home.is_empty();
        if has_existing_home && imp.refresh_migrate_home_row.is_active() {
            imp.refresh_migrate_home_row.set_active(false);
        }
        imp.refresh_migrate_home_row
            .set_sensitive(!has_existing_home && !root_part.is_empty());
        if has_existing_home {
            imp.refresh_migrate_home_row.set_subtitle(
                "Using selected existing /home partition directly (no migration needed).",
            );
        } else {
            imp.refresh_migrate_home_row.set_subtitle(
                "Create a dedicated /home partition and safely copy existing /home data before refreshing Root.",
            );
        }

        let show_opts = !has_existing_home && imp.refresh_migrate_home_row.is_active();
        imp.refresh_home_check_row.set_visible(show_opts);
        imp.refresh_home_target_row.set_visible(show_opts);
        imp.refresh_home_size_row.set_visible(show_opts);

        if !show_opts {
            imp.refresh_home_feasible.set(false);
            imp.refresh_home_status_reason.borrow_mut().clear();
            return;
        }

        if root_part.is_empty() {
            self.set_refresh_home_status(
                "Select Root",
                "status-warn",
                "Select an existing Root partition first.",
                false,
                "Please select the existing Root partition to refresh.",
            );
            return;
        }

        if imp.refresh_home_probing.borrow().as_deref() == Some(root_part.as_str()) {
            self.set_refresh_home_status(
                "Checking...",
                "status-info",
                &format!("Scanning /home size and filesystem usage inside {root_part}..."),
                false,
                "Still inspecting /home usage and free disk space.",
            );
            return;
        }

        let probes = imp.refresh_home_probes.borrow();
        let Some(probe_res) = probes.get(&root_part) else {
            self.set_refresh_home_status(
                "Pending",
                "status-info",
                &format!("Waiting to inspect /home inside {root_part}..."),
                false,
                "Waiting to inspect /home usage.",
            );
            return;
        };

        if !probe_res.error.is_empty() || !probe_res.has_home_dir {
            let msg = if !probe_res.error.is_empty() {
                probe_res.error.clone()
            } else {
                format!("No /home directory found inside {root_part} to move.")
            };
            self.set_refresh_home_status("Not Possible", "status-fail", &msg, false, &msg);
            return;
        }

        let targets = imp.refresh_home_targets.borrow();
        let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize) else {
            let msg = "No free disk space or shrinkable partition is available to create a new /home partition.";
            self.set_refresh_home_status("Not Possible", "status-fail", msg, false, msg);
            return;
        };

        if opt.hibernated {
            let msg = "Selected Windows NTFS partition is hibernated or uses Fast Startup. Shut down Windows fully before shrinking it.";
            self.set_refresh_home_status("Hibernated", "status-fail", msg, false, msg);
            return;
        }

        let (min_kept_mib, avail_mib) =
            self.compute_target_max_avail_mib(opt, &root_part, Some(probe_res));
        let min_needed_mib = (probe_res.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048);
        let used_gib = probe_res.home_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let min_needed_gib = min_needed_mib as f64 / 1024.0;
        let avail_gib = avail_mib as f64 / 1024.0;

        if avail_mib < min_needed_mib {
            let kept_note = if opt.part.as_ref().is_some_and(|p| p.path == root_part) {
                format!(
                    " (Root keeps at least {:.1} GiB)",
                    min_kept_mib as f64 / 1024.0
                )
            } else {
                String::new()
            };
            let msg = format!(
                "Insufficient space: existing /home uses {used_gib:.1} GiB and needs at least {min_needed_gib:.1} GiB with headroom, but only {avail_gib:.1} GiB is safely free{kept_note}."
            );
            self.set_refresh_home_status("Too Small", "status-fail", &msg, false, &msg);
            return;
        }

        let alloc_gib = imp.refresh_home_size_row.value();
        let new_home_dev = partition_path(&opt.disk.path, opt.new_home_number);
        let ok_msg = format!(
            "Existing /home: {used_gib:.1} GiB (min needed: {min_needed_gib:.1} GiB, max free: {avail_gib:.1} GiB) -> will create {new_home_dev} ({alloc_gib:.1} GiB ext4) and copy /home before refreshing."
        );
        self.set_refresh_home_status("Feasible", "status-pass", &ok_msg, true, "");
    }

    fn configure_erase_home_slider(&self, state: &SharedState) {
        let imp = self.imp();
        let st = state.borrow();
        let is_uefi = st.request.parch.effective_target_uefi(&st.probe);
        let efi_mib = if is_uefi {
            get_u64(&st.cfg, "partition", "efi_size_mib", 512)
        } else {
            0
        };
        let swap_mode = match imp.swap_row.selected() {
            1 => SwapMode::FileHibernate,
            2 => SwapMode::Partition,
            3 => SwapMode::PartitionHibernate,
            4 => SwapMode::None,
            _ => SwapMode::File,
        };
        let phys_swap_mib = if swap_mode.is_partition() {
            effective_swap_mib(
                swap_mode,
                st.request.storage.swap_size_mib,
                st.probe.total_ram_bytes,
            )
        } else {
            0
        };
        let disk_mib = imp
            .eligible_disks
            .borrow()
            .get(imp.disk_row.selected() as usize)
            .map(|d| d.size_bytes / (1024 * 1024))
            .unwrap_or(0);
        drop(st);

        let usable_mib = disk_mib.saturating_sub(efi_mib + phys_swap_mib);
        let max_root_mib = usable_mib.saturating_sub(4096);
        let max_root_gib = (((max_root_mib as f64) / 1024.0) * 10.0).floor() / 10.0;
        let min_root_gib = 12.0;

        let prev_val = imp.erase_root_size_row.value();
        imp.syncing_erase_home.set(true);
        if max_root_gib >= min_root_gib {
            let def_gib =
                (((usable_mib as f64 / 1024.0) * 0.35).clamp(min_root_gib, 50.0)).min(max_root_gib);
            let def_gib = (def_gib * 2.0).round() / 2.0;
            let chosen_gib = if prev_val >= min_root_gib && prev_val <= max_root_gib {
                prev_val
            } else {
                def_gib
            };
            let adj = gtk4::Adjustment::new(chosen_gib, min_root_gib, max_root_gib, 1.0, 4.0, 0.0);
            imp.erase_root_size_row.set_digits(1);
            imp.erase_root_size_row.set_adjustment(Some(&adj));
            imp.erase_root_size_row.set_sensitive(true);
        } else {
            let adj = gtk4::Adjustment::new(
                max_root_gib.max(0.0),
                0.0,
                max_root_gib.max(0.1),
                1.0,
                4.0,
                0.0,
            );
            imp.erase_root_size_row.set_digits(1);
            imp.erase_root_size_row.set_adjustment(Some(&adj));
            imp.erase_root_size_row.set_sensitive(false);
        }
        imp.syncing_erase_home.set(false);
    }

    fn configure_alongside_slider(&self, state: &SharedState) {
        let imp = self.imp();
        let is_uefi_sys = {
            let st = state.borrow();
            st.request.parch.effective_target_uefi(&st.probe)
        };
        let opts = imp.alongside_options.borrow();
        let idx = imp.alongside_target_row.selected() as usize;
        let Some(opt) = opts.get(idx) else {
            imp.alongside_hibernation_row.set_visible(false);
            imp.alongside_scale.set_sensitive(false);
            imp.alongside_spin_row.set_sensitive(false);
            imp.alongside_left_label
                .set_text("No shrinkable partition >= 20 GiB");
            imp.alongside_right_label
                .set_text("Need >= 10 GiB free space");
            imp.alongside_esp_row.set_subtitle(if is_uefi_sys {
                "UEFI mode: Dual-Boot requires >= 20 GiB OS partition to shrink or >= 10 GiB free space."
            } else {
                "Legacy BIOS mode: Dual-Boot requires >= 20 GiB OS partition to shrink or >= 10 GiB free space."
            });
            imp.alongside_split_bar.queue_draw();
            return;
        };
        imp.alongside_scale.set_sensitive(true);
        imp.alongside_spin_row.set_sensitive(true);

        imp.alongside_hibernation_row.set_visible(opt.hibernated);
        if !is_uefi_sys {
            imp.alongside_esp_row
                .set_subtitle("Legacy BIOS mode (GRUB i386-pc — no /boot/efi partition required).");
        } else if opt.efi_partition.is_empty() {
            imp.alongside_esp_row.set_subtitle(
                "UEFI mode: no existing EFI System Partition found (create a FAT32 /boot/efi partition in Manual mode).",
            );
        } else if opt.efi_from_other_disk {
            imp.alongside_esp_row.set_subtitle(&format!(
                "UEFI mode: no ESP on {} — reusing existing system EFI partition {} at /boot/efi (WITHOUT formatting).",
                opt.disk.path, opt.efi_partition
            ));
        } else {
            imp.alongside_esp_row.set_subtitle(&format!(
                "UEFI mode: existing EFI partition {} will be mounted at /boot/efi WITHOUT formatting.",
                opt.efi_partition
            ));
        }

        let avail_mib = if opt.part.is_some() {
            opt.orig_mib.saturating_sub(opt.min_existing_mib)
        } else {
            opt.orig_mib
        };
        let max_new_gib = (((avail_mib as f64) / 1024.0) * 10.0).floor() / 10.0;
        let max_new_gib = max_new_gib.max(10.0);
        let min_new_gib = 10.0_f64.min(max_new_gib);
        let default_new_gib = if opt.part.is_some() {
            ((max_new_gib * 0.5).max(min_new_gib))
                .min(max_new_gib)
                .round()
        } else {
            max_new_gib
        };

        let prev_gib = imp.alongside_spin_row.value();
        let chosen_gib = if prev_gib >= min_new_gib
            && prev_gib <= max_new_gib
            && state
                .borrow()
                .request
                .storage
                .alongside
                .as_ref()
                .is_some_and(|a| a.disk_path == opt.disk.path)
        {
            prev_gib
        } else {
            default_new_gib
        };

        imp.syncing_alongside.set(true);
        let adj = gtk4::Adjustment::new(chosen_gib, min_new_gib, max_new_gib, 0.5, 2.0, 0.0);
        imp.alongside_scale.set_adjustment(&adj);
        imp.alongside_spin_row.set_digits(1);
        imp.alongside_spin_row.set_adjustment(Some(&adj));
        imp.syncing_alongside.set(false);
        self.update_alongside_split_labels_internal(opt, chosen_gib);
        imp.alongside_split_bar.queue_draw();
    }

    fn update_alongside_split_labels(&self, _state: &SharedState) {
        let imp = self.imp();
        let opts = imp.alongside_options.borrow();
        let idx = imp.alongside_target_row.selected() as usize;
        if let Some(opt) = opts.get(idx) {
            self.update_alongside_split_labels_internal(opt, imp.alongside_spin_row.value());
        }
        imp.alongside_split_bar.queue_draw();
    }

    fn update_alongside_split_labels_internal(&self, opt: &AlongsideOption, new_gib: f64) {
        let imp = self.imp();
        if let Some(ref p) = opt.part {
            let kept_gib = (opt.orig_mib as f64 / 1024.0 - new_gib).max(1.0);
            imp.alongside_left_label.set_text(&format!(
                "{} kept: {kept_gib:.1} GiB",
                if p.os_hint.is_empty() {
                    "Existing"
                } else {
                    &p.os_hint
                }
            ));
        } else {
            let rem_gib = (opt.orig_mib as f64 / 1024.0 - new_gib).max(0.0);
            imp.alongside_left_label
                .set_text(&format!("Remaining free: {rem_gib:.1} GiB"));
        }
        imp.alongside_right_label
            .set_text(&format!("Parch Linux: {new_gib:.1} GiB"));
    }

    fn active_manual_disk(&self) -> Option<DiskInfo> {
        let idx = self.imp().manual_disk_row.selected() as usize;
        self.imp().eligible_disks.borrow().get(idx).cloned()
    }

    fn render_manual_editor(&self, state: &SharedState) {
        let imp = self.imp();
        while let Some(ch) = imp.partitions_list.first_child() {
            imp.partitions_list.remove(&ch);
        }

        let Some(disk) = self.active_manual_disk() else {
            imp.manual_disk_meta_row
                .set_subtitle("No eligible disk device available.");
            imp.manual_partition_bar.queue_draw();
            self.update_editor_buttons(state);
            return;
        };

        let slots = imp
            .disk_slots
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_default();
        let tbl_raw = imp
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "none".into());
        let tbl = tbl_raw.to_uppercase();
        let is_mbr = is_mbr_table(&tbl_raw);
        let kind = if disk.is_rotational {
            "HDD"
        } else {
            "SSD/NVMe"
        };
        let mbr_note = if is_mbr {
            let ext_opt = imp.disk_extended.borrow().get(&disk.path).cloned();
            let used = Self::used_mbr_primary_slots(&slots, ext_opt.as_ref()).len();
            format!(" ({used}/4 primary slots)")
        } else {
            String::new()
        };
        imp.manual_disk_meta_row.set_subtitle(&format!(
            "Table: {tbl}{mbr_note} | Capacity: {} | Media: {kind}",
            format_gib(disk.size_bytes)
        ));

        for slot in &slots {
            let row = if slot.is_free {
                let title = if slot.in_extended {
                    "Unallocated Free Space (in Extended — Logical)"
                } else {
                    "Unallocated Free Space"
                };
                let r = adw::ActionRow::builder()
                    .title(title)
                    .subtitle(format!(
                        "Offset {} MiB | Size {}",
                        slot.start_mib,
                        format_mib(slot.size_mib)
                    ))
                    .activatable(true)
                    .build();
                r.add_prefix(&gtk4::Image::from_icon_name("list-add-symbolic"));
                r
            } else {
                let mut meta = vec![slot.filesystem.clone(), format_mib(slot.size_mib)];
                if slot.part_type == "extended" {
                    meta = vec![
                        "Extended container (holds Logical #5+)".into(),
                        format_mib(slot.size_mib),
                    ];
                } else if is_mbr {
                    if slot.part_type == "logical" {
                        meta.push("Logical".into());
                    } else {
                        meta.push("Primary".into());
                    }
                }
                if !slot.label.is_empty() {
                    meta.push(format!("Label: {}", slot.label));
                }
                if !slot.flags.is_empty() {
                    meta.push(format!("Flags: {}", slot.flags.join(",")));
                }
                let r = adw::ActionRow::builder()
                    .title(if slot.partition_path.is_empty() {
                        format!("New Partition #{}", slot.number)
                    } else {
                        slot.partition_path.clone()
                    })
                    .subtitle(meta.join(" | "))
                    .activatable(true)
                    .build();
                r.add_prefix(&gtk4::Image::from_icon_name("drive-harddisk-symbolic"));
                if !slot.mountpoint.is_empty() {
                    let pill = gtk4::Label::builder()
                        .label(&slot.mountpoint)
                        .valign(gtk4::Align::Center)
                        .build();
                    pill.add_css_class("status-pill");
                    pill.add_css_class("status-pass");
                    r.add_suffix(&pill);
                }
                if slot.is_new || slot.format_pending {
                    let pill = gtk4::Label::builder()
                        .label(if slot.is_new { "New" } else { "Format" })
                        .valign(gtk4::Align::Center)
                        .build();
                    pill.add_css_class("status-pill");
                    pill.add_css_class(if slot.format_pending {
                        "status-warn"
                    } else {
                        "status-info"
                    });
                    r.add_suffix(&pill);
                }
                r
            };
            set_a11y_label(&row, &row.title(), row.subtitle().as_deref());
            imp.partitions_list.append(&row);
        }

        let cur_sel = imp.selected_slot_idx.get();
        if cur_sel >= 0 && (cur_sel as usize) < slots.len() {
            if let Some(row) = imp.partitions_list.row_at_index(cur_sel as i32) {
                imp.partitions_list.select_row(Some(&row));
            }
        }

        imp.manual_partition_bar.queue_draw();
        self.refresh_pending_ops_ui(state);
        self.update_editor_buttons(state);
    }

    fn select_slot_visual_only(&self, idx: isize, state: &SharedState) {
        self.imp().selected_slot_idx.set(idx);
        self.imp().manual_partition_bar.queue_draw();
        self.update_editor_buttons(state);
    }

    fn selected_slot(&self) -> Option<DiskSlot> {
        let disk = self.active_manual_disk()?;
        let idx = self.imp().selected_slot_idx.get();
        if idx < 0 {
            return None;
        }
        self.imp()
            .disk_slots
            .borrow()
            .get(&disk.path)?
            .get(idx as usize)
            .cloned()
    }

    fn max_partition_size_mib(&self, disk_path: &str, idx: usize) -> u64 {
        let slots_map = self.imp().disk_slots.borrow();
        let Some(slots) = slots_map.get(disk_path) else {
            return 0;
        };
        let Some(cur) = slots.get(idx) else {
            return 0;
        };
        let mut max = cur.size_mib;
        if let Some(next) = slots.get(idx + 1) {
            if next.is_free && next.in_extended == cur.in_extended {
                max += next.size_mib;
            }
        }
        max
    }

    fn update_editor_buttons(&self, state: &SharedState) {
        let imp = self.imp();
        let disk = self.active_manual_disk();
        let slot = self.selected_slot();
        imp.new_table_btn.set_sensitive(disk.is_some());
        imp.revert_btn
            .set_sensitive(!state.borrow().request.storage.operations.is_empty());

        match (disk, slot) {
            (Some(_), Some(s)) if s.is_free => {
                imp.create_btn.set_sensitive(s.size_mib >= 32);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(false);
            }
            (Some(_), Some(s)) if s.part_type == "extended" => {
                imp.create_btn.set_sensitive(s.size_mib >= 33);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(true);
            }
            (Some(d), Some(_)) => {
                imp.create_btn.set_sensitive(false);
                imp.edit_btn.set_sensitive(true);
                let idx = imp.selected_slot_idx.get() as usize;
                let slots = imp
                    .disk_slots
                    .borrow()
                    .get(&d.path)
                    .cloned()
                    .unwrap_or_default();
                imp.resize_btn
                    .set_sensitive(Self::is_slot_resizable(&slots, idx));
                imp.delete_btn.set_sensitive(true);
            }
            _ => {
                imp.create_btn.set_sensitive(false);
                imp.edit_btn.set_sensitive(false);
                imp.resize_btn.set_sensitive(false);
                imp.delete_btn.set_sensitive(false);
            }
        }
    }

    fn refresh_pending_ops_ui(&self, state: &SharedState) {
        let imp = self.imp();
        for r in imp.op_rows.borrow_mut().drain(..) {
            imp.pending_ops_group.remove(&r);
        }
        let st = state.borrow();
        let ops = &st.request.storage.operations;
        imp.pending_ops_group.set_visible(!ops.is_empty());
        for op in ops {
            let txt = if op.summary.is_empty() {
                format!("{:?} {}", op.kind, op.disk_path)
            } else {
                op.summary.clone()
            };
            let row = adw::ActionRow::builder().title(txt).build();
            row.add_prefix(&gtk4::Image::from_icon_name("system-run-symbolic"));
            imp.pending_ops_group.add(&row);
            imp.op_rows.borrow_mut().push(row);
        }
    }

    fn parent_window(&self) -> Option<gtk4::Window> {
        self.root().and_then(|r| r.downcast::<gtk4::Window>().ok())
    }

    fn used_mbr_primary_slots(
        slots: &[DiskSlot],
        ext: Option<&ExtendedContainer>,
    ) -> BTreeSet<u32> {
        let mut used: BTreeSet<u32> = slots
            .iter()
            .filter(|s| !s.is_free && s.part_type != "logical" && (1..=4).contains(&s.number))
            .map(|s| s.number)
            .collect();
        if let Some(e) = ext {
            if (1..=4).contains(&e.number) {
                used.insert(e.number);
            }
        }
        used
    }

    fn next_part_num_for(&self, disk_path: &str, part_type: &str) -> u32 {
        let slots = self
            .imp()
            .disk_slots
            .borrow()
            .get(disk_path)
            .cloned()
            .unwrap_or_default();
        let ext = self.imp().disk_extended.borrow().get(disk_path).cloned();
        let mut used: BTreeSet<u32> = slots
            .iter()
            .filter(|s| !s.is_free && s.number > 0)
            .map(|s| s.number)
            .collect();
        if let Some(ref e) = ext {
            if e.number > 0 {
                used.insert(e.number);
            }
        }
        if part_type == "logical" {
            let mut n = 5u32;
            while used.contains(&n) {
                n += 1;
            }
            return n;
        }
        let mut n = 1u32;
        while used.contains(&n) {
            n += 1;
        }
        n
    }

    fn apply_manual_resize(
        &self,
        state: &SharedState,
        disk: &DiskInfo,
        slot_idx: usize,
        new_start_mib: u64,
        new_mib: u64,
    ) {
        let Some(slot) = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .and_then(|v| v.get(slot_idx).cloned())
        else {
            return;
        };
        let old_start = slot.start_mib;
        let old_mib = slot.size_mib;
        if (new_mib == old_mib && new_start_mib == old_start) || slot.is_free {
            self.imp().manual_partition_bar.queue_draw();
            return;
        }

        let old_end = old_start + old_mib;
        let new_end = new_start_mib + new_mib;
        let mut new_sel_idx = slot_idx;

        {
            let mut map = self.imp().disk_slots.borrow_mut();
            if let Some(mut slots) = map.remove(&disk.path) {
                if let Some(cur) = slots.get_mut(slot_idx) {
                    cur.start_mib = new_start_mib;
                    cur.size_mib = new_mib;
                }

                // Adjust following free space if right edge moved.
                if new_end > old_end {
                    let grow_delta = new_end - old_end;
                    if let Some(nxt) = slots.get_mut(slot_idx + 1) {
                        if nxt.is_free {
                            nxt.start_mib = new_end;
                            nxt.size_mib = nxt.size_mib.saturating_sub(grow_delta);
                        }
                    }
                } else if new_end < old_end {
                    let shrink_delta = old_end - new_end;
                    let has_next_free = slots.get(slot_idx + 1).is_some_and(|n| n.is_free);
                    if has_next_free {
                        let nxt = &mut slots[slot_idx + 1];
                        nxt.start_mib = new_end;
                        nxt.size_mib += shrink_delta;
                    } else {
                        slots.insert(
                            slot_idx + 1,
                            DiskSlot::free(&disk.path, new_end, shrink_delta, slot.in_extended),
                        );
                    }
                }

                // Adjust preceding free space if left edge moved.
                if new_start_mib < old_start {
                    let left_grow = old_start - new_start_mib;
                    if slot_idx > 0 {
                        if let Some(prev) = slots.get_mut(slot_idx - 1) {
                            if prev.is_free {
                                prev.size_mib = prev.size_mib.saturating_sub(left_grow);
                            }
                        }
                    }
                } else if new_start_mib > old_start {
                    let left_shrink = new_start_mib - old_start;
                    let has_prev_free = slot_idx > 0 && slots[slot_idx - 1].is_free;
                    if has_prev_free {
                        slots[slot_idx - 1].size_mib += left_shrink;
                    } else {
                        slots.insert(
                            slot_idx,
                            DiskSlot::free(&disk.path, old_start, left_shrink, slot.in_extended),
                        );
                    }
                }

                let merged = self.coalesce_free(slots);
                if let Some(pos) = merged.iter().position(|s| {
                    !s.is_free && s.number == slot.number && s.partition_path == slot.partition_path
                }) {
                    new_sel_idx = pos;
                }
                map.insert(disk.path.clone(), merged);
            }
        }
        self.imp().selected_slot_idx.set(new_sel_idx as isize);

        {
            let mut st = state.borrow_mut();
            if slot.is_new {
                for op in &mut st.request.storage.operations {
                    if op.kind == PartitionOpKind::Create
                        && op.partition_path == slot.partition_path
                    {
                        op.start_mib = new_start_mib;
                        op.size_mib = new_mib;
                        let mp_note = if op.mountpoint.is_empty() {
                            String::new()
                        } else {
                            format!(" mounted at {}", op.mountpoint)
                        };
                        op.summary = format!(
                            "Create {} {} partition {}{mp_note}",
                            format_mib(new_mib),
                            op.filesystem,
                            op.partition_path
                        );
                    }
                }
            } else {
                let prev_orig = st
                    .request
                    .storage
                    .operations
                    .iter()
                    .find(|op| {
                        op.kind == PartitionOpKind::Resize
                            && op.partition_path == slot.partition_path
                    })
                    .map(|op| (op.start_mib, op.size_mib));
                let (orig_start, orig_size) = prev_orig.unwrap_or((old_start, old_mib));

                st.request.storage.operations.retain(|op| {
                    !(op.kind == PartitionOpKind::Resize
                        && op.partition_path == slot.partition_path)
                });
                let tbl = self
                    .imp()
                    .disk_tables
                    .borrow()
                    .get(&disk.path)
                    .cloned()
                    .unwrap_or_else(|| "gpt".into());
                if new_start_mib != orig_start || new_mib != orig_size {
                    let summary = if new_start_mib != orig_start {
                        format!(
                            "Move/Resize {}: {} -> {} (start {} MiB)",
                            slot.partition_path,
                            format_mib(orig_size),
                            format_mib(new_mib),
                            new_start_mib
                        )
                    } else {
                        format!(
                            "Resize {}: {} -> {}",
                            slot.partition_path,
                            format_mib(orig_size),
                            format_mib(new_mib)
                        )
                    };
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Resize,
                        disk_path: disk.path.clone(),
                        partition_path: slot.partition_path.clone(),
                        partition_number: slot.number,
                        start_mib: orig_start,
                        new_start_mib: if new_start_mib != orig_start {
                            new_start_mib
                        } else {
                            0
                        },
                        size_mib: orig_size,
                        new_size_mib: new_mib,
                        filesystem: slot.filesystem.clone(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: tbl,
                        part_type: slot.part_type.clone(),
                        summary,
                    });
                }
            }
        }

        self.render_manual_editor(state);
        self.sync_targets(state);
    }

    fn prompt_new_table(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Create New Partition Table on {}?", disk.path))
            .body("All existing partitions on this disk will be queued for wiping when installation starts.")
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("msdos", "MBR (DOS)");
        dialog.add_response("gpt", "GPT (Recommended)");
        dialog.set_response_appearance("gpt", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));

        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        if let Some(win) = self.parent_window() {
            dialog.choose(&win, None::<&gio::Cancellable>, move |resp| {
                let choice = resp.as_str();
                if choice != "gpt" && choice != "msdos" {
                    return;
                }
                {
                    let mut st = st_c.borrow_mut();
                    st.request
                        .storage
                        .operations
                        .retain(|op| op.disk_path != disk.path);
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::NewTable,
                        disk_path: disk.path.clone(),
                        partition_path: String::new(),
                        partition_number: 0,
                        start_mib: 0,
                        new_start_mib: 0,
                        size_mib: 0,
                        new_size_mib: 0,
                        filesystem: String::new(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: choice.to_string(),
                        part_type: String::new(),
                        summary: format!(
                            "Create new {} partition table on {}",
                            choice.to_uppercase(),
                            disk.path
                        ),
                    });
                }
                let total_mib = (disk.size_bytes / (1024 * 1024)).saturating_sub(1).max(2);
                obj_c
                    .imp()
                    .disk_tables
                    .borrow_mut()
                    .insert(disk.path.clone(), choice.to_string());
                obj_c.imp().disk_extended.borrow_mut().remove(&disk.path);
                obj_c.imp().disk_slots.borrow_mut().insert(
                    disk.path.clone(),
                    vec![DiskSlot::free(&disk.path, 1, total_mib - 1, false)],
                );
                obj_c.imp().selected_slot_idx.set(0);
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }
    }

    fn prompt_create_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if !slot.is_free && slot.part_type != "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());
        let is_mbr = is_mbr_table(&tbl);
        let ext_opt = self.imp().disk_extended.borrow().get(&disk.path).cloned();
        let slots_snap = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_default();
        let used_prim = Self::used_mbr_primary_slots(&slots_snap, ext_opt.as_ref());

        if is_mbr && !slot.in_extended && slot.part_type != "extended" && used_prim.len() >= 4 {
            let body = if ext_opt.is_some() {
                "This MBR (DOS) disk already uses all 4 primary/extended partition slots.\n\nSelect unallocated free space inside the Extended container to create Logical partitions (#5+), or delete an existing primary partition first."
            } else {
                "This MBR (DOS) disk already has 4 primary partitions, which is the maximum allowed by MBR.\n\nDelete a primary partition and create an Extended container (or choose Logical when creating) to hold additional Logical partitions (#5+)."
            };
            if let Some(win) = self.parent_window() {
                let alert = adw::AlertDialog::builder()
                    .heading("Maximum MBR Primary Partitions Reached (4/4)")
                    .body(body)
                    .build();
                alert.add_response("ok", "OK");
                alert.set_default_response(Some("ok"));
                alert.present(Some(&win));
            }
            return;
        }

        let inside_ext = is_mbr && (slot.in_extended || slot.part_type == "extended");
        let ebr_pad = if inside_ext {
            if slot.part_type == "extended" {
                1u64
            } else {
                let prev_is_logical = slot_idx > 0
                    && slots_snap
                        .get(slot_idx - 1)
                        .is_some_and(|p| p.part_type == "logical");
                let at_ext_start = ext_opt
                    .as_ref()
                    .is_some_and(|e| slot.start_mib <= e.start_mib);
                if prev_is_logical || at_ext_start {
                    1
                } else {
                    0
                }
            }
        } else {
            0
        };
        let avail_start = slot.start_mib + ebr_pad;
        let avail_max = slot.size_mib.saturating_sub(ebr_pad);
        if avail_max < 32 {
            return;
        }

        let dlg = adw::Dialog::builder()
            .title(if slot.part_type == "extended" {
                format!("Create Logical Partition in {}", slot.partition_path)
            } else {
                "Create Partition".into()
            })
            .content_width(470)
            .content_height(if is_mbr { 540 } else { 480 })
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Create");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let mut group_builder = adw::PreferencesGroup::builder()
            .title(format!("Available Free Space: {}", format_mib(avail_max)));
        let mbr_desc = if !is_mbr {
            String::new()
        } else if inside_ext {
            "Creating a Logical partition inside the MBR Extended container (#5+).".to_string()
        } else if ext_opt.is_some() {
            format!(
                "MBR primary slots used: {}/4 (an Extended container already exists elsewhere on this disk).",
                used_prim.len()
            )
        } else if used_prim.len() == 3 {
            "MBR slots used: 3/4 — Only 1 primary slot remains. Choose Logical or Extended if you need multiple partitions.".to_string()
        } else {
            format!("MBR primary slots used: {}/4.", used_prim.len())
        };
        if !mbr_desc.is_empty() {
            group_builder = group_builder.description(mbr_desc);
        }
        let group = group_builder.build();

        let (ptype_keys, ptype_labels, ptype_default, ptype_sensitive): (
            Vec<&'static str>,
            Vec<&'static str>,
            u32,
            bool,
        ) = if !is_mbr {
            (Vec::new(), Vec::new(), 0, false)
        } else if inside_ext {
            (
                vec!["logical"],
                vec!["Logical (inside Extended container, #5+)"],
                0,
                false,
            )
        } else if ext_opt.is_some() {
            (vec!["primary"], vec!["Primary (MBR #1–#4)"], 0, false)
        } else {
            let def = if used_prim.len() >= 3 { 1 } else { 0 };
            (
                vec!["primary", "logical", "extended"],
                vec![
                    "Primary (MBR #1–#4)",
                    "Logical (auto-creates Extended container, #5+)",
                    "Extended Container (holds Logical partitions)",
                ],
                def,
                true,
            )
        };

        let ptype_combo = if is_mbr {
            let row = adw::ComboRow::builder()
                .title("Partition Type (MBR)")
                .model(&gtk4::StringList::new(&ptype_labels))
                .sensitive(ptype_sensitive)
                .build();
            row.set_selected(ptype_default);
            Some(row)
        } else {
            None
        };

        let adj = gtk4::Adjustment::new(avail_max as f64, 32.0, avail_max as f64, 64.0, 256.0, 0.0);
        let size_row = adw::SpinRow::new(Some(&adj), 1.0, 0);
        size_row.set_title("Size (MiB)");
        let size_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&adj));
        size_scale.set_draw_value(false);

        let fs_opts = ["btrfs", "ext4", "fat32", "linux-swap", "xfs", "unformatted"];
        let fs_combo = adw::ComboRow::builder()
            .title("Filesystem")
            .model(&gtk4::StringList::new(&fs_opts))
            .build();
        let mp_opts = ["/", "/boot/efi", "/home", "/boot", "swap", "(none)"];
        let mp_combo = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&mp_opts))
            .build();
        let label_row = adw::EntryRow::builder()
            .title("Partition Label (optional)")
            .build();
        let esp_row = adw::SwitchRow::builder()
            .title("EFI / Boot Flag (esp, boot)")
            .active(false)
            .build();
        let bios_grub_row = adw::SwitchRow::builder()
            .title("BIOS Boot Flag (bios_grub — Legacy GRUB on GPT)")
            .active(false)
            .visible(!is_mbr)
            .build();

        if let Some(ref pt_row) = ptype_combo {
            let keys_c = ptype_keys.clone();
            let fs_c0 = fs_combo.clone();
            let mp_c0 = mp_combo.clone();
            let lbl_c0 = label_row.clone();
            let esp_c0 = esp_row.clone();
            let bg_c0 = bios_grub_row.clone();
            pt_row.connect_selected_notify(move |r| {
                let is_ext_sel = keys_c.get(r.selected() as usize).copied() == Some("extended");
                fs_c0.set_sensitive(!is_ext_sel);
                mp_c0.set_sensitive(!is_ext_sel);
                lbl_c0.set_sensitive(!is_ext_sel);
                esp_c0.set_sensitive(!is_ext_sel);
                bg_c0.set_sensitive(!is_ext_sel);
            });
        }

        {
            let fs_c = fs_combo.clone();
            let mp_c = mp_combo.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            fs_combo.connect_selected_notify(move |r| {
                let fs_s = fs_opts
                    .get(r.selected() as usize)
                    .copied()
                    .unwrap_or("btrfs");
                if fs_s == "linux-swap" {
                    mp_c.set_selected(4);
                } else if fs_s == "unformatted" {
                    mp_c.set_selected(5);
                } else if fs_s == "fat32" && mp_c.selected() == 1 {
                    esp_c.set_active(true);
                }
            });
            let esp_c2 = esp_row.clone();
            let bg_c2 = bios_grub_row.clone();
            mp_combo.connect_selected_notify(move |r| {
                let mp_s = mp_opts.get(r.selected() as usize).copied().unwrap_or("/");
                if mp_s == "/boot/efi" {
                    fs_c.set_selected(2);
                    bg_c2.set_active(false);
                    esp_c2.set_active(true);
                }
            });
            let esp_c3 = esp_row.clone();
            let fs_c3 = fs_combo.clone();
            let mp_c3 = mp_combo.clone();
            bios_grub_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    esp_c3.set_active(false);
                    fs_c3.set_selected(5);
                    mp_c3.set_selected(5);
                }
            });
            esp_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    bg_c.set_active(false);
                }
            });
        }

        if let Some(ref pt_row) = ptype_combo {
            group.add(pt_row);
        }
        group.add(&size_row);
        group.add(&fs_combo);
        group.add(&mp_combo);
        group.add(&label_row);
        group.add(&esp_row);
        group.add(&bios_grub_row);
        content.append(&group);
        content.append(&size_scale);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let adj_c = adj.clone();
            let fs_c = fs_combo.clone();
            let mp_c = mp_combo.clone();
            let lbl_c = label_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            let pt_c = ptype_combo.clone();
            let tbl_c = tbl.clone();
            apply_btn.connect_clicked(move |_| {
                let req_mib = adj_c.value().round() as u64;
                let chosen_ptype = if let Some(ref ptr) = pt_c {
                    ptype_keys
                        .get(ptr.selected() as usize)
                        .copied()
                        .unwrap_or("primary")
                } else {
                    ""
                };
                let fs_val = fs_opts[fs_c.selected() as usize].to_string();
                let mp_raw = mp_opts[mp_c.selected() as usize];
                let mp_val = if mp_raw == "(none)" {
                    String::new()
                } else {
                    mp_raw.to_string()
                };
                let label_val = lbl_c.text().trim().to_string();
                let flags = if bg_c.is_active() {
                    vec!["bios_grub".into()]
                } else if esp_c.is_active() {
                    vec!["esp".into(), "boot".into()]
                } else {
                    Vec::new()
                };

                if chosen_ptype == "extended" {
                    let ext_num = obj_c.next_part_num_for(&disk.path, "extended");
                    let ext_path = partition_path(&disk.path, ext_num);
                    let ext_start = slot.start_mib;
                    let ext_size = req_mib.min(slot.size_mib);
                    let rem = slot.size_mib.saturating_sub(ext_size);
                    obj_c.imp().disk_extended.borrow_mut().insert(
                        disk.path.clone(),
                        ExtendedContainer {
                            number: ext_num,
                            path: ext_path.clone(),
                            start_mib: ext_start,
                            end_mib: ext_start + ext_size,
                            is_new: true,
                        },
                    );
                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let mut repl = vec![DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: ext_start,
                                size_mib: ext_size,
                                is_free: false,
                                partition_path: ext_path.clone(),
                                number: ext_num,
                                filesystem: "extended".into(),
                                label: String::new(),
                                mountpoint: String::new(),
                                format_pending: false,
                                is_new: true,
                                flags: Vec::new(),
                                part_type: "extended".into(),
                                in_extended: false,
                            }];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    ext_start + ext_size,
                                    rem,
                                    false,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }
                    st_c.borrow_mut()
                        .request
                        .storage
                        .operations
                        .push(PartitionOperation {
                            kind: PartitionOpKind::Create,
                            disk_path: disk.path.clone(),
                            partition_path: ext_path.clone(),
                            partition_number: ext_num,
                            start_mib: ext_start,
                            new_start_mib: 0,
                            size_mib: ext_size,
                            new_size_mib: 0,
                            filesystem: String::new(),
                            mountpoint: String::new(),
                            label: String::new(),
                            flags: Vec::new(),
                            table_type: tbl_c.clone(),
                            part_type: "extended".into(),
                            summary: format!(
                                "Create {} Extended container {}",
                                format_mib(ext_size),
                                ext_path
                            ),
                        });
                } else if chosen_ptype == "logical" && !inside_ext {
                    // Auto-create Extended container across the entire free space slot first,
                    // then place the requested Logical partition inside it (#5+).
                    let ext_num = obj_c.next_part_num_for(&disk.path, "extended");
                    let ext_path = partition_path(&disk.path, ext_num);
                    let ext_start = slot.start_mib;
                    let ext_size = slot.size_mib;
                    let ext_end = ext_start + ext_size;
                    obj_c.imp().disk_extended.borrow_mut().insert(
                        disk.path.clone(),
                        ExtendedContainer {
                            number: ext_num,
                            path: ext_path.clone(),
                            start_mib: ext_start,
                            end_mib: ext_end,
                            is_new: true,
                        },
                    );

                    let log_start = ext_start + 1;
                    let log_size = req_mib.min(ext_size.saturating_sub(1));
                    let log_num = obj_c.next_part_num_for(&disk.path, "logical");
                    let log_path = partition_path(&disk.path, log_num);
                    let rem = ext_end.saturating_sub(log_start + log_size);

                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let mut repl = vec![DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: log_start,
                                size_mib: log_size,
                                is_free: false,
                                partition_path: log_path.clone(),
                                number: log_num,
                                filesystem: fs_val.clone(),
                                label: label_val.clone(),
                                mountpoint: mp_val.clone(),
                                format_pending: true,
                                is_new: true,
                                flags: flags.clone(),
                                part_type: "logical".into(),
                                in_extended: true,
                            }];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    log_start + log_size,
                                    rem,
                                    true,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }

                    let mp_note = if mp_val.is_empty() {
                        String::new()
                    } else {
                        format!(" mounted at {mp_val}")
                    };
                    let mut st = st_c.borrow_mut();
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Create,
                        disk_path: disk.path.clone(),
                        partition_path: ext_path.clone(),
                        partition_number: ext_num,
                        start_mib: ext_start,
                        new_start_mib: 0,
                        size_mib: ext_size,
                        new_size_mib: 0,
                        filesystem: String::new(),
                        mountpoint: String::new(),
                        label: String::new(),
                        flags: Vec::new(),
                        table_type: tbl_c.clone(),
                        part_type: "extended".into(),
                        summary: format!(
                            "Create {} Extended container {}",
                            format_mib(ext_size),
                            ext_path
                        ),
                    });
                    st.request.storage.operations.push(PartitionOperation {
                        kind: PartitionOpKind::Create,
                        disk_path: disk.path.clone(),
                        partition_path: log_path.clone(),
                        partition_number: log_num,
                        start_mib: log_start,
                        new_start_mib: 0,
                        size_mib: log_size,
                        new_size_mib: 0,
                        filesystem: fs_val.clone(),
                        mountpoint: mp_val,
                        label: label_val,
                        flags,
                        table_type: tbl_c.clone(),
                        part_type: "logical".into(),
                        summary: format!(
                            "Create {} {fs_val} logical partition {log_path}{mp_note}",
                            format_mib(log_size)
                        ),
                    });
                } else {
                    let is_logical = chosen_ptype == "logical";
                    let num = obj_c.next_part_num_for(&disk.path, chosen_ptype);
                    let ppath = partition_path(&disk.path, num);
                    let create_start = avail_start;
                    let create_size = req_mib.min(avail_max);
                    let slot_end = slot.start_mib + slot.size_mib;
                    let rem = slot_end.saturating_sub(create_start + create_size);

                    {
                        let mut map = obj_c.imp().disk_slots.borrow_mut();
                        if let Some(slots) = map.get_mut(&disk.path) {
                            let new_slot = DiskSlot {
                                disk_path: disk.path.clone(),
                                start_mib: create_start,
                                size_mib: create_size,
                                is_free: false,
                                partition_path: ppath.clone(),
                                number: num,
                                filesystem: fs_val.clone(),
                                label: label_val.clone(),
                                mountpoint: mp_val.clone(),
                                format_pending: true,
                                is_new: true,
                                flags: flags.clone(),
                                part_type: chosen_ptype.to_string(),
                                in_extended: is_logical,
                            };
                            let mut repl = vec![new_slot];
                            if rem >= 16 {
                                repl.push(DiskSlot::free(
                                    &disk.path,
                                    create_start + create_size,
                                    rem,
                                    is_logical,
                                ));
                            }
                            slots.splice(slot_idx..=slot_idx, repl);
                        }
                    }

                    let mp_note = if mp_val.is_empty() {
                        String::new()
                    } else {
                        format!(" mounted at {mp_val}")
                    };
                    let kind_label = if is_logical { "logical " } else { "" };
                    st_c.borrow_mut()
                        .request
                        .storage
                        .operations
                        .push(PartitionOperation {
                            kind: PartitionOpKind::Create,
                            disk_path: disk.path.clone(),
                            partition_path: ppath.clone(),
                            partition_number: num,
                            start_mib: create_start,
                            new_start_mib: 0,
                            size_mib: create_size,
                            new_size_mib: 0,
                            filesystem: fs_val.clone(),
                            mountpoint: mp_val,
                            label: label_val,
                            flags,
                            table_type: tbl_c.clone(),
                            part_type: chosen_ptype.to_string(),
                            summary: format!(
                                "Create {} {fs_val} {kind_label}partition {ppath}{mp_note}",
                                format_mib(create_size)
                            ),
                        });
                }

                obj_c.imp().selected_slot_idx.set(slot_idx as isize);
                d_c.close();
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    fn prompt_edit_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free || slot.part_type == "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());

        let dlg = adw::Dialog::builder()
            .title(format!("Edit {}", slot.partition_path))
            .content_width(460)
            .content_height(430)
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Apply");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let group = adw::PreferencesGroup::builder()
            .title(format!("Partition Size: {}", format_mib(slot.size_mib)))
            .build();

        let mp_opts = ["(none)", "/", "/boot/efi", "/home", "/boot", "swap"];
        let mp_combo = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&mp_opts))
            .build();
        let cur_mp = mp_opts
            .iter()
            .position(|&m| m == slot.mountpoint)
            .unwrap_or(0) as u32;
        mp_combo.set_selected(cur_mp);

        let format_row = adw::SwitchRow::builder()
            .title("Format Partition")
            .active(slot.is_new || slot.format_pending)
            .sensitive(!slot.is_new)
            .build();
        let fs_opts = ["btrfs", "ext4", "fat32", "linux-swap", "xfs", "unformatted"];
        let fs_combo = adw::ComboRow::builder()
            .title("Target Filesystem")
            .model(&gtk4::StringList::new(&fs_opts))
            .sensitive(format_row.is_active())
            .build();
        let cur_fs = fs_opts
            .iter()
            .position(|&f| f == slot.filesystem.as_str())
            .unwrap_or(0) as u32;
        fs_combo.set_selected(cur_fs);

        let label_row = adw::EntryRow::builder()
            .title("Partition Label (optional)")
            .build();
        label_row.set_text(&slot.label);
        let esp_row = adw::SwitchRow::builder()
            .title("EFI / Boot Flag (esp, boot)")
            .active(slot.flags.iter().any(|f| f == "esp" || f == "boot"))
            .build();
        let bios_grub_row = adw::SwitchRow::builder()
            .title("BIOS Boot Flag (bios_grub — Legacy GRUB on GPT)")
            .active(slot.flags.iter().any(|f| f == "bios_grub"))
            .visible(!is_mbr_table(&tbl))
            .build();

        {
            let fs_c1 = fs_combo.clone();
            let fs_c2 = fs_combo.clone();
            let fmt_c = format_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            let orig_fs = slot.filesystem.to_lowercase();
            let is_new_slot = slot.is_new;
            format_row.connect_active_notify(move |r| fs_c1.set_sensitive(r.is_active()));
            mp_combo.connect_selected_notify(move |r| {
                let mp_s = mp_opts[r.selected() as usize];
                if mp_s == "(none)" || is_new_slot {
                    return;
                }
                let is_linux_fs =
                    matches!(orig_fs.as_str(), "btrfs" | "ext4" | "ext3" | "ext2" | "xfs");
                let is_fat = matches!(orig_fs.as_str(), "fat32" | "vfat");
                if orig_fs == "crypto_luks"
                    || orig_fs == "unformatted"
                    || ((mp_s == "/" || mp_s == "/boot") && !is_linux_fs)
                {
                    fmt_c.set_active(true);
                } else if mp_s == "/boot/efi" {
                    bg_c.set_active(false);
                    esp_c.set_active(true);
                    if !is_fat {
                        fmt_c.set_active(true);
                        fs_c2.set_selected(2);
                    }
                }
            });
            let esp_c2 = esp_row.clone();
            let mp_c2 = mp_combo.clone();
            bios_grub_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    esp_c2.set_active(false);
                    mp_c2.set_selected(0);
                }
            });
            let bg_c2 = bios_grub_row.clone();
            esp_row.connect_active_notify(move |sw| {
                if sw.is_active() {
                    bg_c2.set_active(false);
                }
            });
        }

        for w in [
            mp_combo.upcast_ref::<gtk4::Widget>(),
            format_row.upcast_ref(),
            fs_combo.upcast_ref(),
            label_row.upcast_ref(),
            esp_row.upcast_ref(),
            bios_grub_row.upcast_ref(),
        ] {
            group.add(w);
        }
        content.append(&group);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let mp_c = mp_combo.clone();
            let fmt_c = format_row.clone();
            let fs_c = fs_combo.clone();
            let lbl_c = label_row.clone();
            let esp_c = esp_row.clone();
            let bg_c = bios_grub_row.clone();
            apply_btn.connect_clicked(move |_| {
                let mp_raw = mp_opts[mp_c.selected() as usize];
                let new_mp = if mp_raw == "(none)" {
                    String::new()
                } else {
                    mp_raw.to_string()
                };
                let new_fmt = fmt_c.is_active();
                let probed_fs = obj_c
                    .imp()
                    .disks
                    .borrow()
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| p.path == slot.partition_path)
                    .map(|p| {
                        if p.fs_type.is_empty() {
                            "unformatted".to_string()
                        } else {
                            p.fs_type.clone()
                        }
                    })
                    .unwrap_or_else(|| slot.filesystem.clone());
                let new_fs = if new_fmt {
                    fs_opts[fs_c.selected() as usize].to_string()
                } else {
                    probed_fs
                };
                let orig_flags = obj_c
                    .imp()
                    .disks
                    .borrow()
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| p.path == slot.partition_path)
                    .map(|p| p.flags.clone())
                    .unwrap_or_default();
                let new_lbl = lbl_c.text().trim().to_string();
                let new_flags = if bg_c.is_active() {
                    vec!["bios_grub".into()]
                } else if esp_c.is_active() {
                    vec!["esp".into(), "boot".into()]
                } else {
                    Vec::new()
                };

                {
                    let mut map = obj_c.imp().disk_slots.borrow_mut();
                    if let Some(slots) = map.get_mut(&disk.path) {
                        if let Some(target) = slots.get_mut(slot_idx) {
                            target.mountpoint = new_mp.clone();
                            target.format_pending = new_fmt;
                            target.filesystem = new_fs.clone();
                            target.label = new_lbl.clone();
                            target.flags = new_flags.clone();
                        }
                    }
                }

                let mut st = st_c.borrow_mut();
                if slot.is_new {
                    for op in &mut st.request.storage.operations {
                        if op.kind == PartitionOpKind::Create
                            && op.partition_path == slot.partition_path
                        {
                            op.filesystem = new_fs.clone();
                            op.mountpoint = new_mp.clone();
                            op.label = new_lbl.clone();
                            op.flags = new_flags.clone();
                            let mp_note = if new_mp.is_empty() {
                                String::new()
                            } else {
                                format!(" mounted at {new_mp}")
                            };
                            op.summary = format!(
                                "Create {} {} partition {}{mp_note}",
                                format_mib(op.size_mib),
                                op.filesystem,
                                op.partition_path
                            );
                        }
                    }
                } else {
                    st.request.storage.operations.retain(|op| {
                        !(op.partition_path == slot.partition_path
                            && matches!(
                                op.kind,
                                PartitionOpKind::Format | PartitionOpKind::EditFlags
                            ))
                    });
                    if new_fmt {
                        let mp_note = if new_mp.is_empty() {
                            String::new()
                        } else {
                            format!(" ({new_mp})")
                        };
                        st.request.storage.operations.push(PartitionOperation {
                            kind: PartitionOpKind::Format,
                            disk_path: disk.path.clone(),
                            partition_path: slot.partition_path.clone(),
                            partition_number: slot.number,
                            start_mib: 0,
                            new_start_mib: 0,
                            size_mib: slot.size_mib,
                            new_size_mib: 0,
                            filesystem: new_fs.clone(),
                            mountpoint: new_mp,
                            label: new_lbl,
                            flags: new_flags,
                            table_type: tbl.clone(),
                            part_type: slot.part_type.clone(),
                            summary: format!("Format {} as {new_fs}{mp_note}", slot.partition_path),
                        });
                    } else if !new_flags.is_empty() || !orig_flags.is_empty() {
                        st.request.storage.operations.push(PartitionOperation {
                            kind: PartitionOpKind::EditFlags,
                            disk_path: disk.path.clone(),
                            partition_path: slot.partition_path.clone(),
                            partition_number: slot.number,
                            start_mib: 0,
                            new_start_mib: 0,
                            size_mib: 0,
                            new_size_mib: 0,
                            filesystem: String::new(),
                            mountpoint: String::new(),
                            label: String::new(),
                            flags: new_flags.clone(),
                            table_type: tbl.clone(),
                            part_type: slot.part_type.clone(),
                            summary: if new_flags.is_empty() {
                                format!("Clear flags on {}", slot.partition_path)
                            } else {
                                format!(
                                    "Set flags {} on {}",
                                    new_flags.join(","),
                                    slot.partition_path
                                )
                            },
                        });
                    }
                }
                drop(st);

                d_c.close();
                obj_c.render_manual_editor(&st_c);
                obj_c.sync_targets(&st_c);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    fn prompt_resize_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free || slot.part_type == "extended" {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let max_right_mib = self.max_partition_size_mib(&disk.path, slot_idx);
        let prev_free_mib = self
            .imp()
            .disk_slots
            .borrow()
            .get(&disk.path)
            .and_then(|v| {
                if slot_idx > 0
                    && v.get(slot_idx - 1)
                        .is_some_and(|p| p.is_free && p.in_extended == slot.in_extended)
                {
                    Some(v[slot_idx - 1].size_mib)
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let max_mib = max_right_mib + prev_free_mib;
        let part_meta = state
            .borrow()
            .probe
            .disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.path == slot.partition_path)
            .cloned();
        let mut min_mib = slot
            .size_mib
            .min(if slot.size_mib > 256 { 128 } else { 32 });
        if !slot.is_new && !slot.format_pending {
            if let Some(p_min) = part_meta
                .as_ref()
                .and_then(|p| p.estimated_min_bytes)
                .map(|b| b.div_ceil(1024 * 1024).max(128))
            {
                min_mib = min_mib.max(p_min.min(slot.size_mib));
            }
            if part_meta.as_ref().is_some_and(|p| p.hibernated_ntfs) {
                min_mib = slot.size_mib;
            }
        }

        let dlg = adw::Dialog::builder()
            .title(format!("Resize {}", slot.partition_path))
            .content_width(450)
            .content_height(310)
            .build();
        let tv = adw::ToolbarView::new();
        let hdr = adw::HeaderBar::new();
        let cancel_btn = gtk4::Button::with_label("Cancel");
        let apply_btn = gtk4::Button::with_label("Resize");
        apply_btn.add_css_class("suggested-action");
        hdr.pack_start(&cancel_btn);
        hdr.pack_end(&apply_btn);
        tv.add_top_bar(&hdr);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(14)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let group = adw::PreferencesGroup::builder()
            .title(format!(
                "Current: {} (Max available: {})",
                format_mib(slot.size_mib),
                format_mib(max_mib)
            ))
            .build();

        let adj = gtk4::Adjustment::new(
            slot.size_mib as f64,
            min_mib as f64,
            max_mib as f64,
            128.0,
            512.0,
            0.0,
        );
        let size_row = adw::SpinRow::new(Some(&adj), 1.0, 0);
        size_row.set_title("New Size (MiB)");
        let size_scale = gtk4::Scale::new(gtk4::Orientation::Horizontal, Some(&adj));
        size_scale.set_draw_value(false);

        group.add(&size_row);
        content.append(&group);
        content.append(&size_scale);
        tv.set_content(Some(&content));
        dlg.set_child(Some(&tv));

        {
            let d_c = dlg.clone();
            cancel_btn.connect_clicked(move |_| {
                d_c.close();
            });
        }

        {
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let d_c = dlg.clone();
            let adj_c = adj.clone();
            apply_btn.connect_clicked(move |_| {
                let new_mib = adj_c.value().round() as u64;
                d_c.close();
                let new_start_mib = if new_mib > max_right_mib {
                    slot.start_mib
                        .saturating_sub(new_mib - max_right_mib)
                        .max(1)
                } else {
                    slot.start_mib
                };
                obj_c.apply_manual_resize(&st_c, &disk, slot_idx, new_start_mib, new_mib);
            });
        }

        dlg.present(self.parent_window().as_ref());
    }

    fn delete_selected_partition(&self, state: &SharedState) {
        let Some(disk) = self.active_manual_disk() else {
            return;
        };
        let Some(slot) = self.selected_slot() else {
            return;
        };
        if slot.is_free {
            return;
        }
        let slot_idx = self.imp().selected_slot_idx.get() as usize;
        let tbl = self
            .imp()
            .disk_tables
            .borrow()
            .get(&disk.path)
            .cloned()
            .unwrap_or_else(|| "gpt".into());
        let was_extended = slot.part_type == "extended";
        let was_logical = slot.part_type == "logical";
        let deleted_num = slot.number;

        if was_extended {
            self.imp().disk_extended.borrow_mut().remove(&disk.path);
        }

        {
            let mut st = state.borrow_mut();
            if slot.is_new {
                st.request.storage.operations.retain(|op| {
                    !(op.kind == PartitionOpKind::Create
                        && op.partition_path == slot.partition_path)
                });
            } else {
                st.request
                    .storage
                    .operations
                    .retain(|op| op.partition_path != slot.partition_path);
                st.request.storage.operations.push(PartitionOperation {
                    kind: PartitionOpKind::Delete,
                    disk_path: disk.path.clone(),
                    partition_path: slot.partition_path.clone(),
                    partition_number: slot.number,
                    start_mib: 0,
                    new_start_mib: 0,
                    size_mib: slot.size_mib,
                    new_size_mib: 0,
                    filesystem: String::new(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: tbl,
                    part_type: slot.part_type.clone(),
                    summary: format!(
                        "Delete partition {} ({})",
                        slot.partition_path,
                        format_mib(slot.size_mib)
                    ),
                });
            }
        }

        {
            let mut map = self.imp().disk_slots.borrow_mut();
            if let Some(mut slots) = map.remove(&disk.path) {
                slots[slot_idx] =
                    DiskSlot::free(&disk.path, slot.start_mib, slot.size_mib, was_logical);

                if was_logical {
                    // Kernel / parted shifts logical partition numbers (> deleted_num) down by 1.
                    for s in &mut slots {
                        if !s.is_free && s.part_type == "logical" && s.number > deleted_num {
                            let old_path = s.partition_path.clone();
                            s.number -= 1;
                            s.partition_path = partition_path(&disk.path, s.number);
                            let mut st = state.borrow_mut();
                            for op in &mut st.request.storage.operations {
                                if op.partition_path == old_path {
                                    op.partition_number = s.number;
                                    op.partition_path = s.partition_path.clone();
                                }
                            }
                        }
                    }
                }

                let mut merged = self.coalesce_free(slots);
                if was_logical {
                    let has_inner_parts = merged.iter().any(|s| !s.is_free && s.in_extended);
                    if !has_inner_parts {
                        if let Some(ext) =
                            self.imp().disk_extended.borrow().get(&disk.path).cloned()
                        {
                            if let Some(first_ext) = merged.iter().position(|s| s.in_extended) {
                                let last_ext = merged
                                    .iter()
                                    .rposition(|s| s.in_extended)
                                    .unwrap_or(first_ext);
                                let span_size = ext
                                    .end_mib
                                    .saturating_sub(ext.start_mib)
                                    .max(merged[first_ext].size_mib);
                                merged.splice(
                                    first_ext..=last_ext,
                                    [DiskSlot {
                                        disk_path: disk.path.clone(),
                                        start_mib: ext.start_mib,
                                        size_mib: span_size,
                                        is_free: false,
                                        partition_path: ext.path,
                                        number: ext.number,
                                        filesystem: "extended".into(),
                                        label: String::new(),
                                        mountpoint: String::new(),
                                        format_pending: false,
                                        is_new: ext.is_new,
                                        flags: Vec::new(),
                                        part_type: "extended".into(),
                                        in_extended: false,
                                    }],
                                );
                            }
                        }
                    }
                }
                map.insert(disk.path.clone(), merged);
            }
        }

        self.imp().selected_slot_idx.set(-1);
        self.render_manual_editor(state);
        self.sync_targets(state);
    }

    fn revert_changes(&self, state: &SharedState) {
        {
            let mut st = state.borrow_mut();
            st.request.storage.operations.clear();
            st.request.storage.manual_raid_ops.clear();
            st.request.storage.manual_lvm_ops.clear();
        }
        self.imp().manual_lv_mounts.borrow_mut().clear();
        let probe = state.borrow().probe.clone();
        self.sync_from_probe(&probe, state);
    }

    fn collect_manual_block_devices(&self, state: &SharedState) -> Vec<String> {
        let mut devs = Vec::new();
        let st = state.borrow();
        for d in &st.probe.disks {
            if d.is_live_media {
                continue;
            }
            for p in &d.partitions {
                if !p.path.is_empty() && !devs.contains(&p.path) {
                    devs.push(p.path.clone());
                }
            }
            if !devs.contains(&d.path) {
                devs.push(d.path.clone());
            }
        }
        for arr in &st.probe.raid_arrays {
            if !devs.contains(&arr.path) {
                devs.push(arr.path.clone());
            }
        }
        for op in &st.request.storage.manual_raid_ops {
            if let ManualRaidOp::Create { name, .. } = op {
                let p = format!("/dev/md/{}", sanitize_md_name(name));
                if !devs.contains(&p) {
                    devs.push(p);
                }
            }
        }
        devs
    }

    fn collect_manual_vg_names(&self, state: &SharedState) -> Vec<String> {
        let mut vgs = Vec::new();
        let st = state.borrow();
        for vg in &st.probe.lvm_vgs {
            if !vgs.contains(&vg.name) {
                vgs.push(vg.name.clone());
            }
        }
        for op in &st.request.storage.manual_lvm_ops {
            if let ManualLvmOp::VgCreate { vg_name, .. } = op {
                if !vgs.contains(vg_name) {
                    vgs.push(vg_name.clone());
                }
            }
        }
        vgs
    }

    fn open_manual_raid_dialog(&self, state: &SharedState) {
        let devices = self.collect_manual_block_devices(state);
        if devices.len() < 2 {
            let dlg = adw::AlertDialog::builder()
                .heading("Create Software RAID")
                .body("At least 2 non-live disks or partitions are required.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(10)
            .build();
        let name_entry = adw::EntryRow::builder()
            .title("Array Name")
            .text("parch_root")
            .build();
        let level_labels: Vec<&str> = RaidLevel::SELECTABLE.iter().map(RaidLevel::label).collect();
        let level_row = adw::ComboRow::builder()
            .title("RAID Level")
            .model(&gtk4::StringList::new(&level_labels))
            .selected(1)
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&name_entry);
        list.append(&level_row);
        body.append(&list);

        let checks_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .build();
        let mut checks = Vec::new();
        for (idx, dev) in devices.iter().enumerate() {
            let cb = gtk4::CheckButton::builder()
                .label(dev)
                .active(idx < 2)
                .build();
            checks_box.append(&cb);
            checks.push((dev.clone(), cb));
        }
        body.append(&checks_box);

        let dlg = adw::AlertDialog::builder()
            .heading("Create Software RAID (mdadm)")
            .extra_child(&body)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue RAID Array");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let level = RaidLevel::SELECTABLE
                .get(level_row.selected() as usize)
                .copied()
                .unwrap_or(RaidLevel::Raid1);
            let members: Vec<String> = checks
                .iter()
                .filter(|(_, cb)| cb.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            if members.len() < level.min_disks() {
                return;
            }
            let name = sanitize_md_name(&name_entry.text());
            st_c.borrow_mut()
                .request
                .storage
                .manual_raid_ops
                .push(ManualRaidOp::Create {
                    name,
                    level,
                    members,
                });
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    fn open_manual_vg_dialog(&self, state: &SharedState) {
        let devices = self.collect_manual_block_devices(state);
        if devices.is_empty() {
            let dlg = adw::AlertDialog::builder()
                .heading("Create LVM Volume Group")
                .body("No eligible non-live disks, partitions, or RAID arrays found.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(10)
            .build();
        let vg_entry = adw::EntryRow::builder()
            .title("Volume Group Name")
            .text("vgparch")
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&vg_entry);
        body.append(&list);

        let checks_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .build();
        let mut checks = Vec::new();
        for (idx, dev) in devices.iter().enumerate() {
            let cb = gtk4::CheckButton::builder()
                .label(dev)
                .active(idx == 0)
                .build();
            checks_box.append(&cb);
            checks.push((dev.clone(), cb));
        }
        body.append(&checks_box);

        let dlg = adw::AlertDialog::builder()
            .heading("Create LVM Volume Group")
            .extra_child(&body)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue VG");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let pvs: Vec<String> = checks
                .iter()
                .filter(|(_, cb)| cb.is_active())
                .map(|(p, _)| p.clone())
                .collect();
            let vg_name = vg_entry.text().trim().to_string();
            if pvs.is_empty() || vg_name.is_empty() {
                return;
            }
            st_c.borrow_mut()
                .request
                .storage
                .manual_lvm_ops
                .push(ManualLvmOp::VgCreate { vg_name, pvs });
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    fn open_manual_lv_dialog(&self, state: &SharedState) {
        let vgs = self.collect_manual_vg_names(state);
        if vgs.is_empty() {
            let dlg = adw::AlertDialog::builder()
                .heading("Create LVM Logical Volume")
                .body("Create or detect a Volume Group (VG) first.")
                .build();
            dlg.add_response("ok", "OK");
            dlg.present(Some(self));
            return;
        }
        let vg_refs: Vec<&str> = vgs.iter().map(String::as_str).collect();
        let vg_row = adw::ComboRow::builder()
            .title("Volume Group")
            .model(&gtk4::StringList::new(&vg_refs))
            .build();
        let lv_entry = adw::EntryRow::builder()
            .title("Logical Volume Name")
            .text("root")
            .build();
        let size_row = adw::SpinRow::with_range(0.0, 16384.0, 1.0);
        size_row.set_title("Size (GiB, 0 = 100%FREE)");
        size_row.set_value(0.0);
        let fs_row = adw::ComboRow::builder()
            .title("Filesystem")
            .model(&gtk4::StringList::new(&["btrfs", "ext4", "xfs", "swap"]))
            .selected(0)
            .build();
        let mp_row = adw::ComboRow::builder()
            .title("Mountpoint")
            .model(&gtk4::StringList::new(&["/", "/home", "swap", "(none)"]))
            .selected(0)
            .build();
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&vg_row);
        list.append(&lv_entry);
        list.append(&size_row);
        list.append(&fs_row);
        list.append(&mp_row);

        let dlg = adw::AlertDialog::builder()
            .heading("Create LVM Logical Volume")
            .extra_child(&list)
            .build();
        dlg.add_response("cancel", "Cancel");
        dlg.add_response("create", "Queue LV");
        dlg.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        let obj_c = self.clone();
        let st_c = Rc::clone(state);
        let vgs_c = vgs.clone();
        dlg.connect_response(None, move |_, resp| {
            if resp != "create" {
                return;
            }
            let Some(vg_name) = vgs_c.get(vg_row.selected() as usize).cloned() else {
                return;
            };
            let lv_name = lv_entry.text().trim().to_string();
            if lv_name.is_empty() {
                return;
            }
            let size_gib = size_row.value().round() as u64;
            let use_all_free = size_gib == 0;
            let filesystem = match fs_row.selected() {
                1 => "ext4",
                2 => "xfs",
                3 => "swap",
                _ => "btrfs",
            }
            .to_string();
            let mp = match mp_row.selected() {
                0 => "/",
                1 => "/home",
                2 => "swap",
                _ => "",
            };
            if mp == "/" && !matches!(filesystem.as_str(), "btrfs" | "ext4") {
                let err = adw::AlertDialog::builder()
                    .heading("Unsupported Root Filesystem")
                    .body("Root (/) currently supports only btrfs or ext4.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            if mp == "/home" && filesystem == "swap" {
                let err = adw::AlertDialog::builder()
                    .heading("Invalid /home Filesystem")
                    .body("Swap cannot be mounted at /home.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            if mp == "swap" && filesystem != "swap" {
                let err = adw::AlertDialog::builder()
                    .heading("Invalid Swap Filesystem")
                    .body("Select the 'swap' filesystem when assigning the swap mountpoint.")
                    .build();
                err.add_response("ok", "OK");
                err.present(Some(&obj_c));
                return;
            }
            let lv_path = format!("/dev/{vg_name}/{lv_name}");
            st_c.borrow_mut()
                .request
                .storage
                .manual_lvm_ops
                .push(ManualLvmOp::LvCreate {
                    vg_name,
                    lv_name,
                    size_mib: size_gib.saturating_mul(1024),
                    use_all_free,
                    filesystem: filesystem.clone(),
                    label: String::new(),
                });
            if !mp.is_empty() {
                obj_c
                    .imp()
                    .manual_lv_mounts
                    .borrow_mut()
                    .insert(mp.to_string(), (lv_path, filesystem));
            }
            obj_c.imp().revert_btn.set_sensitive(true);
            obj_c.sync_targets(&st_c);
        });
        dlg.present(Some(self));
    }

    fn chosen_refresh_part(&self, row: &adw::ComboRow) -> String {
        self.imp()
            .part_choices
            .borrow()
            .get(row.selected() as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn rebuild_raid_disk_checkboxes(&self, state: &SharedState) {
        let imp = self.imp();
        while let Some(child) = imp.erase_raid_disks_box.first_child() {
            imp.erase_raid_disks_box.remove(&child);
        }
        let el_disks = imp.eligible_disks.borrow().clone();
        let mut selected = imp.raid_selected_disks.borrow_mut();
        selected.retain(|p| el_disks.iter().any(|d| &d.path == p));
        if selected.is_empty() && el_disks.len() >= 2 {
            selected.insert(el_disks[0].path.clone());
            selected.insert(el_disks[1].path.clone());
        }
        drop(selected);

        for d in &el_disks {
            let label = format!("{} ({})", d.path, format_gib(d.size_bytes));
            let is_active = imp.raid_selected_disks.borrow().contains(&d.path);
            let cb = gtk4::CheckButton::builder()
                .label(&label)
                .active(is_active)
                .build();
            let obj_c = self.clone();
            let st_c = Rc::clone(state);
            let path_c = d.path.clone();
            cb.connect_toggled(move |btn| {
                {
                    let mut sel = obj_c.imp().raid_selected_disks.borrow_mut();
                    if btn.is_active() {
                        sel.insert(path_c.clone());
                    } else {
                        sel.remove(&path_c);
                    }
                }
                obj_c.sync_targets(&st_c);
            });
            imp.erase_raid_disks_box.append(&cb);
        }
    }

    pub fn sync_targets(&self, state: &SharedState) {
        let imp = self.imp();
        let mut st = state.borrow_mut();
        let is_uefi = st.request.parch.effective_target_uefi(&st.probe);
        imp.refresh_efi_row.set_visible(is_uefi);
        let el_disks = imp.eligible_disks.borrow();

        if st.request.storage.mode == PartitionMode::Erase {
            if let Some(d) = el_disks.get(imp.disk_row.selected() as usize) {
                st.request.storage.target_disk = d.path.clone();
            } else {
                st.request.storage.target_disk.clear();
            }
        }

        st.request.storage.filesystem = if imp.fs_row.selected() == 1 {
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
        st.request.storage.swap_mode = if st.request.storage.mode == PartitionMode::Erase {
            raw_swap_mode
        } else {
            match raw_swap_mode {
                SwapMode::Partition => SwapMode::File,
                SwapMode::PartitionHibernate => SwapMode::FileHibernate,
                other => other,
            }
        };
        st.request.storage.encrypt = imp.encrypt_row.is_active();
        st.request.storage.luks_passphrase = imp.luks_pass_row.text().to_string();
        st.request.storage.erase_separate_home = imp.erase_home_row.is_active();
        st.request.storage.erase_use_lvm = imp.erase_lvm_row.is_active();
        let vg_text = imp.erase_vg_name_row.text().trim().to_string();
        st.request.storage.erase_vg_name = if vg_text.is_empty() {
            get_str(&st.cfg, "partition", "default_vg_name", "vgparch").to_string()
        } else {
            vg_text
        };
        let allow_raid = get_bool(&st.cfg, "partition", "allow_software_raid", true);
        st.request.storage.raid_enabled = allow_raid && imp.erase_raid_row.is_active();
        st.request.storage.raid_level = if st.request.storage.raid_enabled {
            RaidLevel::SELECTABLE
                .get(imp.erase_raid_level_row.selected() as usize)
                .copied()
                .unwrap_or(RaidLevel::Raid1)
        } else {
            RaidLevel::None
        };
        st.request.storage.raid_disks = imp.raid_selected_disks.borrow().iter().cloned().collect();
        let root_spin_mib = (imp.erase_root_size_row.value() * 1024.0).round() as u64;
        st.request.storage.erase_root_size_mib = root_spin_mib.max(12_288);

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

        if st.request.storage.raid_enabled && !st.request.storage.raid_disks.is_empty() {
            let member_mib: Vec<u64> = st
                .request
                .storage
                .raid_disks
                .iter()
                .filter_map(|p| {
                    el_disks
                        .iter()
                        .find(|d| &d.path == p)
                        .map(|d| d.size_bytes / (1024 * 1024))
                })
                .collect();
            let usable_mib = st.request.storage.raid_level.usable_size_mib(&member_mib);
            let efi_txt = if is_uefi {
                let efi_mib = get_u64(&st.cfg, "partition", "efi_size_mib", 512);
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
            let preview = if sel_n < need_min {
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
            };
            imp.erase_preview_row.set_subtitle(&preview);
        } else if !st.request.storage.target_disk.is_empty() {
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
            imp.erase_preview_row.set_subtitle(&format!(
                "On {}: {preview_body}",
                st.request.storage.target_disk
            ));
        } else {
            imp.erase_preview_row
                .set_subtitle("No eligible non-live disk selected.");
        }

        match st.request.storage.mode {
            PartitionMode::Refresh => {
                st.request.storage.refresh_root_partition =
                    self.chosen_refresh_part(&imp.refresh_root_row);
                st.request.storage.target_disk =
                    if st.request.storage.refresh_root_partition.is_empty() {
                        String::new()
                    } else {
                        parent_disk_path(&st.request.storage.refresh_root_partition)
                    };
                st.request.storage.refresh_efi_partition =
                    self.chosen_refresh_part(&imp.refresh_efi_row);
                st.request.storage.refresh_home_partition =
                    self.chosen_refresh_part(&imp.refresh_home_row);

                let root_fs_str = imp
                    .eligible_disks
                    .borrow()
                    .iter()
                    .flat_map(|d| d.partitions.iter())
                    .find(|p| p.path == st.request.storage.refresh_root_partition)
                    .map(|p| p.fs_type.to_lowercase())
                    .unwrap_or_default();
                if root_fs_str == "btrfs" {
                    st.request.storage.filesystem = FilesystemType::Btrfs;
                } else if matches!(root_fs_str.as_str(), "ext4" | "ext3" | "ext2") {
                    st.request.storage.filesystem = FilesystemType::Ext4;
                }

                st.request.storage.operations.clear();
                st.request.storage.refresh_home_migration = None;

                let migrate_active = st.request.storage.refresh_home_partition.is_empty()
                    && imp.refresh_migrate_home_row.is_active()
                    && imp.refresh_home_feasible.get();
                if migrate_active {
                    let targets = imp.refresh_home_targets.borrow();
                    if let Some(opt) = targets.get(imp.refresh_home_target_row.selected() as usize)
                    {
                        let root_part = st.request.storage.refresh_root_partition.clone();
                        let probes = imp.refresh_home_probes.borrow();
                        let cached_probe = probes.get(&root_part);
                        let (min_kept_mib, avail_mib) =
                            self.compute_target_max_avail_mib(opt, &root_part, cached_probe);
                        let min_needed_mib = cached_probe
                            .map(|pr| {
                                (pr.min_recommended_home_bytes.div_ceil(1024 * 1024)).max(2048)
                            })
                            .unwrap_or(2048);

                        if avail_mib >= min_needed_mib {
                            let raw_mib =
                                (imp.refresh_home_size_row.value() * 1024.0).round() as u64;
                            let alloc_mib = raw_mib.clamp(min_needed_mib, avail_mib);
                            let mut ops = Vec::new();
                            let (
                                shrink_part,
                                shrink_fs,
                                shrink_num,
                                shrink_start_mib,
                                shrink_orig_mib,
                                shrink_new_mib,
                                new_start,
                                create_size,
                            ) = if let Some(ref p) = opt.part {
                                let kept_mib =
                                    opt.orig_mib.saturating_sub(alloc_mib).max(min_kept_mib);
                                let actual_alloc = opt.orig_mib.saturating_sub(kept_mib);
                                let tbl = if opt.disk.partition_table.is_empty() {
                                    "gpt".to_string()
                                } else {
                                    opt.disk.partition_table.clone()
                                };
                                ops.push(PartitionOperation {
                                    kind: PartitionOpKind::Resize,
                                    disk_path: opt.disk.path.clone(),
                                    partition_path: p.path.clone(),
                                    partition_number: p.number,
                                    start_mib: opt.start_mib,
                                    new_start_mib: 0,
                                    size_mib: opt.orig_mib,
                                    new_size_mib: kept_mib,
                                    filesystem: p.fs_type.clone(),
                                    mountpoint: String::new(),
                                    label: String::new(),
                                    flags: Vec::new(),
                                    table_type: tbl,
                                    part_type: String::new(),
                                    summary: format!(
                                        "Shrink {} ({} -> {}) for new /home",
                                        p.path,
                                        format_mib(opt.orig_mib),
                                        format_mib(kept_mib)
                                    ),
                                });
                                (
                                    p.path.clone(),
                                    p.fs_type.clone(),
                                    p.number,
                                    opt.start_mib,
                                    opt.orig_mib,
                                    kept_mib,
                                    opt.start_mib + kept_mib + 1,
                                    actual_alloc.saturating_sub(2).max(1024),
                                )
                            } else {
                                (
                                    String::new(),
                                    String::new(),
                                    0,
                                    0,
                                    0,
                                    0,
                                    opt.start_mib + 1,
                                    alloc_mib.saturating_sub(2).max(1024),
                                )
                            };

                            let new_home_path = partition_path(&opt.disk.path, opt.new_home_number);
                            let tbl = if opt.disk.partition_table.is_empty() {
                                "gpt".to_string()
                            } else {
                                opt.disk.partition_table.clone()
                            };
                            ops.push(PartitionOperation {
                                kind: PartitionOpKind::Create,
                                disk_path: opt.disk.path.clone(),
                                partition_path: new_home_path.clone(),
                                partition_number: opt.new_home_number,
                                start_mib: new_start,
                                new_start_mib: 0,
                                size_mib: create_size,
                                new_size_mib: 0,
                                filesystem: "ext4".to_string(),
                                mountpoint: "/home".to_string(),
                                label: "ParchHome".to_string(),
                                flags: Vec::new(),
                                table_type: tbl,
                                part_type: opt.part_type.clone(),
                                summary: format!(
                                    "Create {} ({} ext4) for /home",
                                    new_home_path,
                                    format_mib(create_size)
                                ),
                            });

                            st.request.storage.operations = ops;
                            st.request.storage.refresh_home_migration =
                                Some(RefreshHomeMigration {
                                    disk_path: opt.disk.path.clone(),
                                    shrink_partition: shrink_part,
                                    shrink_partition_fs: shrink_fs,
                                    shrink_partition_number: shrink_num,
                                    shrink_start_mib,
                                    shrink_original_mib: shrink_orig_mib,
                                    shrink_new_mib,
                                    new_home_start_mib: new_start,
                                    new_home_size_mib: create_size,
                                    new_home_number: opt.new_home_number,
                                    new_home_partition: new_home_path,
                                    home_used_bytes: cached_probe
                                        .map(|p| p.home_used_bytes)
                                        .unwrap_or(0),
                                    min_required_bytes: cached_probe
                                        .map(|p| p.min_recommended_home_bytes)
                                        .unwrap_or(min_needed_mib * 1024 * 1024),
                                });
                        }
                    }
                }
            }
            PartitionMode::Alongside => {
                let al_opts = imp.alongside_options.borrow();
                if let Some(opt) = al_opts.get(imp.alongside_target_row.selected() as usize) {
                    let fs_al = if imp.alongside_fs_row.selected() == 1 {
                        FilesystemType::Ext4
                    } else {
                        FilesystemType::Btrfs
                    };
                    let raw_new_mib = (imp.alongside_spin_row.value() * 1024.0).round() as u64;
                    let mut ops = Vec::new();
                    let (new_start, create_size, new_mib) = if let Some(ref p) = opt.part {
                        let max_shrink_alloc = opt.orig_mib.saturating_sub(opt.min_existing_mib);
                        let nmib = raw_new_mib.min(max_shrink_alloc).max(1024);
                        let kept_mib = opt.orig_mib.saturating_sub(nmib);
                        ops.push(PartitionOperation {
                            kind: PartitionOpKind::Resize,
                            disk_path: opt.disk.path.clone(),
                            partition_path: p.path.clone(),
                            partition_number: p.number,
                            start_mib: opt.shrink_start_mib,
                            new_start_mib: 0,
                            size_mib: opt.orig_mib,
                            new_size_mib: kept_mib,
                            filesystem: p.fs_type.clone(),
                            mountpoint: String::new(),
                            label: String::new(),
                            flags: Vec::new(),
                            table_type: if opt.disk.partition_table.is_empty() {
                                "gpt".into()
                            } else {
                                opt.disk.partition_table.clone()
                            },
                            part_type: String::new(),
                            summary: format!(
                                "Shrink {} ({} -> {})",
                                p.path,
                                format_mib(opt.orig_mib),
                                format_mib(kept_mib)
                            ),
                        });
                        // Leave a 1 MiB alignment buffer on each side so parted mkpart never collides with sector rounding
                        (
                            opt.shrink_start_mib + kept_mib + 1,
                            nmib.saturating_sub(2).max(1024),
                            nmib,
                        )
                    } else {
                        let nmib = raw_new_mib.min(opt.orig_mib).max(1024);
                        (
                            opt.shrink_start_mib + 1,
                            nmib.saturating_sub(2).max(1024),
                            nmib,
                        )
                    };

                    let new_part_path = partition_path(&opt.disk.path, opt.new_root_number);
                    ops.push(PartitionOperation {
                        kind: PartitionOpKind::Create,
                        disk_path: opt.disk.path.clone(),
                        partition_path: new_part_path.clone(),
                        partition_number: opt.new_root_number,
                        start_mib: new_start,
                        new_start_mib: 0,
                        size_mib: create_size,
                        new_size_mib: 0,
                        filesystem: fs_al.as_str().to_string(),
                        mountpoint: "/".to_string(),
                        label: "ParchLinux".to_string(),
                        flags: Vec::new(),
                        table_type: if opt.disk.partition_table.is_empty() {
                            "gpt".into()
                        } else {
                            opt.disk.partition_table.clone()
                        },
                        part_type: opt.part_type.clone(),
                        summary: format!(
                            "Create {} {} partition {new_part_path} for Parch Linux (/)",
                            format_mib(create_size),
                            fs_al.as_str()
                        ),
                    });

                    st.request.storage.operations = ops;
                    st.request.storage.target_disk = opt.disk.path.clone();
                    st.request.storage.alongside = Some(AlongsideConfig {
                        disk_path: opt.disk.path.clone(),
                        shrink_partition: opt
                            .part
                            .as_ref()
                            .map(|p| p.path.clone())
                            .unwrap_or_default(),
                        shrink_partition_fs: opt
                            .part
                            .as_ref()
                            .map(|p| p.fs_type.clone())
                            .unwrap_or_default(),
                        shrink_partition_number: opt.part.as_ref().map(|p| p.number).unwrap_or(0),
                        shrink_start_mib: opt.shrink_start_mib,
                        shrink_original_mib: opt.orig_mib,
                        shrink_new_mib: opt.orig_mib.saturating_sub(new_mib),
                        new_root_start_mib: new_start,
                        new_root_size_mib: create_size,
                        new_root_number: opt.new_root_number,
                        efi_partition: if is_uefi {
                            opt.efi_partition.clone()
                        } else {
                            String::new()
                        },
                        filesystem: fs_al,
                    });
                    st.request.storage.filesystem = fs_al;
                } else {
                    st.request.storage.target_disk.clear();
                    st.request.storage.alongside = None;
                    st.request.storage.operations.clear();
                }
            }
            PartitionMode::Manual => {
                let mut manual = ManualPartitionConfig::default();
                for slots in imp.disk_slots.borrow().values() {
                    for s in slots {
                        if s.is_free {
                            continue;
                        }
                        match s.mountpoint.as_str() {
                            "/" => {
                                manual.root_partition = s.partition_path.clone();
                                manual.root_filesystem =
                                    if s.filesystem.to_lowercase().starts_with("ext") {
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
                            lvm_raid_parts
                                .push(format!("Queued VG {vg_name} ({})", pvs.join(", ")));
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
                let root_ok = !manual.root_partition.is_empty();
                let efi_ok = !is_uefi || !manual.efi_partition.is_empty();
                let checklist = match (root_ok, efi_ok) {
                    (true, true) => format!(
                        "Ready: Root = {}{}",
                        manual.root_partition,
                        if is_uefi {
                            format!(" | EFI = {}", manual.efi_partition)
                        } else {
                            String::new()
                        }
                    ),
                    (false, _) => {
                        "Missing Root (/): Edit or create a partition and set Mountpoint to '/'."
                            .to_string()
                    }
                    (true, false) => {
                        "UEFI warning: Assign /boot/efi (FAT32) for reliable UEFI booting."
                            .to_string()
                    }
                };
                imp.manual_check_row.set_subtitle(&checklist);

                st.request.storage.target_disk = if manual.root_partition.is_empty() {
                    String::new()
                } else {
                    parent_disk_path(&manual.root_partition)
                };
                st.request.storage.filesystem = manual.root_filesystem;
                st.request.storage.manual = Some(manual);
            }
            PartitionMode::Erase => {
                st.request.storage.operations.clear();
            }
        }
    }

    pub fn validate(&self, state: &SharedState) -> Result<(), String> {
        self.sync_targets(state);
        let st = state.borrow();
        let sp = &st.request.storage;
        let target_uefi = st.request.parch.effective_target_uefi(&st.probe);
        match sp.mode {
            PartitionMode::Erase => {
                if sp.target_disk.is_empty() {
                    return Err("Please select an eligible target disk before continuing.".into());
                }
                if sp.encrypt && sp.luks_passphrase.len() < 4 {
                    return Err("LUKS encryption passphrase must be at least 4 characters.".into());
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
                let disk_mib = st
                    .probe
                    .disks
                    .iter()
                    .find(|d| d.path == sp.target_disk)
                    .map(|d| d.size_bytes / (1024 * 1024))
                    .unwrap_or(0);
                let boot_mib = if sp.encrypt
                    && st.request.parch.bootloader == BootloaderBackend::Refind
                    && target_uefi
                {
                    1024
                } else {
                    0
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
                    let min_sys_mib = (get_f64(&st.cfg, "partition", "min_disk_gib", 15.0) * 1024.0)
                        .round() as u64;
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
            }
            PartitionMode::Alongside => {
                let Some(ref al) = sp.alongside else {
                    return Err(
                        "No eligible OS partition or free space available for Dual-Boot Alongside."
                            .into(),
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
                        && (st.request.parch.bootloader == BootloaderBackend::Grub
                            || !st.probe.is_uefi)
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
            }
            PartitionMode::Refresh => {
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
                        "Separate /home partition cannot be the same as the Root (/) partition."
                            .into(),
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
                } else if (st.request.parch.bootloader == BootloaderBackend::Grub
                    || !st.probe.is_uefi)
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
                            return Err("Still checking /home data size and free disk space. Please wait a moment.".into());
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
            }
            PartitionMode::Manual => {
                let Some(ref manual) = sp.manual else {
                    return Err(
                        "Please assign or create a partition mounted at Root (/) in Manual mode."
                            .into(),
                    );
                };
                if manual.root_partition.is_empty() {
                    return Err(
                        "Please assign or create a partition mounted at Root (/) in Manual mode."
                            .into(),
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
                        if s.mountpoint == "/boot/efi" && !matches!(fs_l.as_str(), "fat32" | "vfat")
                        {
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
                        if s.mountpoint == "swap" && !matches!(fs_l.as_str(), "linux-swap" | "swap")
                        {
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
                    let root_tbl = self
                        .imp()
                        .disk_tables
                        .borrow()
                        .get(&root_disk)
                        .cloned()
                        .unwrap_or_default();
                    if root_tbl.eq_ignore_ascii_case("gpt") {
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
            }
        }
        Ok(())
    }
}
