use parch_installer_core::model::{DiskInfo, PartitionInfo, PartitionMode};

pub(super) const MODE_ENTRIES: &[(PartitionMode, &str, &str)] = &[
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
    pub(super) fn free(disk_path: &str, start_mib: u64, size_mib: u64, in_extended: bool) -> Self {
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
    pub(super) disk: DiskInfo,
    pub(super) part: Option<PartitionInfo>,
    pub(super) efi_partition: String,
    pub(super) efi_from_other_disk: bool,
    pub(super) shrink_start_mib: u64,
    pub(super) orig_mib: u64,
    pub(super) min_existing_mib: u64,
    pub(super) new_root_number: u32,
    pub(super) part_type: String,
    pub(super) mbr_slots_full: bool,
    pub(super) hibernated: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct RefreshHomeTargetOption {
    pub(super) disk: DiskInfo,
    pub(super) part: Option<PartitionInfo>,
    pub(super) start_mib: u64,
    pub(super) orig_mib: u64,
    pub(super) new_home_number: u32,
    pub(super) part_type: String,
    pub(super) mbr_slots_full: bool,
    pub(super) hibernated: bool,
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
    pub(super) slot_idx: usize,
    pub(super) x0: f64,
    pub(super) x1: f64,
    pub(super) slot: DiskSlot,
    pub(super) can_resize_left: bool,
    pub(super) can_resize_right: bool,
}
