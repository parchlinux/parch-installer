use serde::{Deserialize, Serialize};

use super::migration::RefreshHomeMigration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RaidBackend {
    #[default]
    Mdadm,
    Btrfs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RaidLevel {
    #[default]
    None,
    Raid0,
    Raid1,
    Raid5,
    Raid6,
    Raid10,
}

impl RaidLevel {
    pub const SELECTABLE: [Self; 5] = [
        Self::Raid0,
        Self::Raid1,
        Self::Raid5,
        Self::Raid6,
        Self::Raid10,
    ];

    pub fn as_mdadm_level(&self) -> &'static str {
        match self {
            Self::None => "",
            Self::Raid0 => "0",
            Self::Raid1 => "1",
            Self::Raid5 => "5",
            Self::Raid6 => "6",
            Self::Raid10 => "10",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Raid0 => "RAID 0 (Striping)",
            Self::Raid1 => "RAID 1 (Mirroring)",
            Self::Raid5 => "RAID 5 (Single Parity)",
            Self::Raid6 => "RAID 6 (Dual Parity)",
            Self::Raid10 => "RAID 10 (Mirrored Stripes)",
        }
    }

    pub fn min_disks(&self) -> usize {
        match self {
            Self::None => 1,
            Self::Raid0 | Self::Raid1 => 2,
            Self::Raid5 => 3,
            Self::Raid6 | Self::Raid10 => 4,
        }
    }

    pub fn usable_size_mib(&self, member_sizes_mib: &[u64]) -> u64 {
        let count = member_sizes_mib.len();
        if count < self.min_disks() || (*self == Self::Raid10 && !count.is_multiple_of(2)) {
            return 0;
        }
        let min_member = member_sizes_mib.iter().copied().min().unwrap_or(0);
        match self {
            Self::None => member_sizes_mib.first().copied().unwrap_or(0),
            Self::Raid0 => min_member.saturating_mul(count as u64),
            Self::Raid1 => min_member,
            Self::Raid5 => min_member.saturating_mul(count.saturating_sub(1) as u64),
            Self::Raid6 => min_member.saturating_mul(count.saturating_sub(2) as u64),
            Self::Raid10 => min_member.saturating_mul((count / 2) as u64),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PartitionMode {
    #[default]
    Erase,
    Alongside,
    Refresh,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilesystemType {
    #[default]
    Btrfs,
    Ext4,
}

impl FilesystemType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Btrfs => "btrfs",
            Self::Ext4 => "ext4",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SwapMode {
    None,
    #[default]
    File,
    FileHibernate,
    Partition,
    PartitionHibernate,
}

impl SwapMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::File => "file",
            Self::FileHibernate => "file-hibernate",
            Self::Partition => "partition",
            Self::PartitionHibernate => "partition-hibernate",
        }
    }

    pub fn is_partition(&self) -> bool {
        matches!(self, Self::Partition | Self::PartitionHibernate)
    }

    pub fn is_hibernate(&self) -> bool {
        matches!(self, Self::FileHibernate | Self::PartitionHibernate)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionOpKind {
    NewTable,
    Create,
    Delete,
    Resize,
    Format,
    EditFlags,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionOperation {
    pub kind: PartitionOpKind,
    pub disk_path: String,
    #[serde(default)]
    pub partition_path: String,
    #[serde(default)]
    pub partition_number: u32,
    #[serde(default)]
    pub start_mib: u64,
    #[serde(default)]
    pub new_start_mib: u64,
    #[serde(default)]
    pub size_mib: u64,
    #[serde(default)]
    pub new_size_mib: u64,
    #[serde(default)]
    pub filesystem: String,
    #[serde(default)]
    pub mountpoint: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default = "default_gpt")]
    pub table_type: String,
    #[serde(default)]
    pub part_type: String,
    #[serde(default)]
    pub summary: String,
}

fn default_gpt() -> String {
    "gpt".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ManualRaidOp {
    Create {
        name: String,
        level: RaidLevel,
        members: Vec<String>,
    },
    Stop {
        array_path: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ManualLvmOp {
    PvCreate {
        device: String,
    },
    VgCreate {
        vg_name: String,
        pvs: Vec<String>,
    },
    VgExtend {
        vg_name: String,
        pv: String,
    },
    LvCreate {
        vg_name: String,
        lv_name: String,
        size_mib: u64,
        use_all_free: bool,
        filesystem: String,
        #[serde(default)]
        label: String,
    },
    LvRemove {
        vg_name: String,
        lv_name: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ManualPartitionConfig {
    pub root_partition: String,
    #[serde(default)]
    pub boot_partition: String,
    #[serde(default)]
    pub efi_partition: String,
    #[serde(default)]
    pub home_partition: String,
    #[serde(default)]
    pub swap_partition: String,
    #[serde(default)]
    pub root_filesystem: FilesystemType,
    #[serde(default = "default_true")]
    pub format_root: bool,
    #[serde(default)]
    pub format_boot: bool,
    #[serde(default)]
    pub format_efi: bool,
    #[serde(default)]
    pub format_home: bool,
}

pub(super) fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AlongsideConfig {
    pub disk_path: String,
    #[serde(default)]
    pub shrink_partition: String,
    #[serde(default)]
    pub shrink_partition_fs: String,
    #[serde(default)]
    pub shrink_partition_number: u32,
    #[serde(default)]
    pub shrink_start_mib: u64,
    #[serde(default)]
    pub shrink_original_mib: u64,
    #[serde(default)]
    pub shrink_new_mib: u64,
    #[serde(default)]
    pub new_root_start_mib: u64,
    #[serde(default)]
    pub new_root_size_mib: u64,
    #[serde(default)]
    pub new_root_number: u32,
    #[serde(default)]
    pub efi_partition: String,
    #[serde(default)]
    pub filesystem: FilesystemType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePlan {
    pub mode: PartitionMode,
    #[serde(default)]
    pub target_disk: String,
    #[serde(default)]
    pub filesystem: FilesystemType,
    #[serde(default)]
    pub swap_mode: SwapMode,
    #[serde(default = "default_swap_mib")]
    pub swap_size_mib: u64,
    #[serde(default)]
    pub erase_separate_home: bool,
    #[serde(default = "default_erase_root_mib")]
    pub erase_root_size_mib: u64,
    #[serde(default)]
    pub erase_use_lvm: bool,
    #[serde(default = "default_vg_name")]
    pub erase_vg_name: String,
    #[serde(default)]
    pub raid_enabled: bool,
    #[serde(default)]
    pub raid_backend: RaidBackend,
    #[serde(default)]
    pub raid_level: RaidLevel,
    #[serde(default)]
    pub raid_disks: Vec<String>,
    #[serde(default = "default_raid_name")]
    pub raid_array_name: String,
    #[serde(default)]
    pub encrypt: bool,
    #[serde(default)]
    pub luks_use_tpm2: bool,
    #[serde(default)]
    pub luks_passphrase: String,
    #[serde(default)]
    pub refresh_root_partition: String,
    #[serde(default)]
    pub refresh_efi_partition: String,
    #[serde(default)]
    pub refresh_home_partition: String,
    #[serde(default)]
    pub refresh_home_migration: Option<RefreshHomeMigration>,
    #[serde(default)]
    pub alongside: Option<AlongsideConfig>,
    #[serde(default)]
    pub manual: Option<ManualPartitionConfig>,
    #[serde(default)]
    pub operations: Vec<PartitionOperation>,
    #[serde(default)]
    pub manual_raid_ops: Vec<ManualRaidOp>,
    #[serde(default)]
    pub manual_lvm_ops: Vec<ManualLvmOp>,
}

fn default_swap_mib() -> u64 {
    4096
}

fn default_erase_root_mib() -> u64 {
    30_720
}

fn default_vg_name() -> String {
    "vgparch".to_string()
}

fn default_raid_name() -> String {
    "parch_root".to_string()
}

impl Default for StoragePlan {
    fn default() -> Self {
        Self {
            mode: PartitionMode::Erase,
            target_disk: String::new(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::File,
            swap_size_mib: 4096,
            erase_separate_home: false,
            erase_root_size_mib: 30_720,
            erase_use_lvm: false,
            erase_vg_name: default_vg_name(),
            raid_enabled: false,
            raid_backend: RaidBackend::Mdadm,
            raid_level: RaidLevel::None,
            raid_disks: Vec::new(),
            raid_array_name: default_raid_name(),
            encrypt: false,
            luks_use_tpm2: false,
            luks_passphrase: String::new(),
            refresh_root_partition: String::new(),
            refresh_efi_partition: String::new(),
            refresh_home_partition: String::new(),
            refresh_home_migration: None,
            alongside: None,
            manual: None,
            operations: Vec::new(),
            manual_raid_ops: Vec::new(),
            manual_lvm_ops: Vec::new(),
        }
    }
}
