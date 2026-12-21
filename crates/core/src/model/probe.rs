use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NvidiaSupport {
    #[default]
    None,
    SupportedOpen,
    LegacyDropped,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RaidArrayInfo {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub metadata_version: String,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub fs_type: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub mountpoint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LvmPvInfo {
    pub path: String,
    #[serde(default)]
    pub vg_name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LvmVgInfo {
    pub name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub free_bytes: u64,
    #[serde(default)]
    pub pvs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LvmLvInfo {
    pub path: String,
    pub vg_name: String,
    pub name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub fs_type: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub mountpoint: String,
    #[serde(default)]
    pub uuid: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub key: String,
    pub title: String,
    pub details: String,
    pub status: CheckStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuDevice {
    pub vendor: String,
    pub vendor_id: String,
    pub device_id: String,
    pub pci_slot: String,
    pub name: String,
    pub nvidia_support: NvidiaSupport,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PartitionInfo {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub start_bytes: u64,
    #[serde(default)]
    pub number: u32,
    #[serde(default)]
    pub fs_type: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub mountpoint: String,
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub part_type: String,
    #[serde(default)]
    pub flags: Vec<String>,
    #[serde(default)]
    pub os_hint: String,
    #[serde(default)]
    pub estimated_min_bytes: Option<u64>,
    #[serde(default)]
    pub hibernated_ntfs: bool,
}

/// Returns true when the partition table identifier represents an MBR / DOS disklabel.
pub fn is_mbr_table(table_type: &str) -> bool {
    matches!(
        table_type.trim().to_lowercase().as_str(),
        "dos" | "msdos" | "mbr"
    )
}

/// Returns true when an MBR partition type identifier denotes an Extended container (`0x5`, `0xf`, `0x85`, `0xc5`).
pub fn is_extended_part_type(part_type: &str) -> bool {
    matches!(
        part_type.trim().to_lowercase().as_str(),
        "0x5" | "0x05" | "5" | "0xf" | "0x0f" | "f" | "0x85" | "85" | "0xc5" | "c5" | "extended"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiskInfo {
    pub path: String,
    pub name: String,
    pub model: String,
    pub size_bytes: u64,
    pub is_rotational: bool,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub partition_table: String,
    #[serde(default)]
    pub removable: bool,
    #[serde(default)]
    pub is_live_media: bool,
    #[serde(default)]
    pub smart_healthy: Option<bool>,
    #[serde(default)]
    pub partitions: Vec<PartitionInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemProbe {
    pub is_uefi: bool,
    pub secure_boot_enabled: Option<bool>,
    pub total_ram_bytes: u64,
    pub cpu_cores: usize,
    pub has_battery: bool,
    pub on_ac_power: Option<bool>,
    pub battery_percent: Option<u8>,
    pub internet_connected: bool,
    pub windows_detected: bool,
    #[serde(default)]
    pub gpus: Vec<GpuDevice>,
    #[serde(default)]
    pub has_hybrid_gpu: bool,
    #[serde(default)]
    pub nvidia_support: NvidiaSupport,
    #[serde(default)]
    pub disks: Vec<DiskInfo>,
    #[serde(default)]
    pub raid_arrays: Vec<RaidArrayInfo>,
    #[serde(default)]
    pub lvm_pvs: Vec<LvmPvInfo>,
    #[serde(default)]
    pub lvm_vgs: Vec<LvmVgInfo>,
    #[serde(default)]
    pub lvm_lvs: Vec<LvmLvInfo>,
    #[serde(default)]
    pub checks: Vec<CheckResult>,
}
