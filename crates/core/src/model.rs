use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NvidiaSupport {
    #[default]
    None,
    SupportedOpen,
    LegacyDropped,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BootloaderBackend {
    Grub,
    #[default]
    Refind,
}

impl BootloaderBackend {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Grub => "grub",
            Self::Refind => "refind",
        }
    }
}

/// Target firmware architecture for GRUB installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GrubMode {
    #[default]
    Auto,
    Uefi,
    Bios,
}

impl GrubMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Uefi => "uefi",
            Self::Bios => "bios",
        }
    }

    pub fn effective_is_uefi(self, host_is_uefi: bool) -> bool {
        match self {
            Self::Auto => host_is_uefi,
            Self::Uefi => true,
            Self::Bios => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RtcMode {
    #[default]
    Auto,
    Localtime,
    Utc,
}

impl RtcMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Localtime => "localtime",
            Self::Utc => "utc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationItem {
    Documents,
    Downloads,
    Pictures,
    Music,
    Videos,
    Desktop,
    Bookmarks,
}

impl MigrationItem {
    pub const ALL: [Self; 7] = [
        Self::Documents,
        Self::Downloads,
        Self::Pictures,
        Self::Music,
        Self::Videos,
        Self::Desktop,
        Self::Bookmarks,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Documents => "Documents",
            Self::Downloads => "Downloads",
            Self::Pictures => "Pictures",
            Self::Music => "Music",
            Self::Videos => "Videos",
            Self::Desktop => "Desktop",
            Self::Bookmarks => "Browser Bookmarks",
        }
    }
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationCandidate {
    pub id: String,
    pub os_name: String,
    pub username: String,
    pub partition: String,
    pub available_items: Vec<MigrationItem>,
    pub total_bytes: u64,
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

fn default_true() -> bool {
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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RefreshHomeMigration {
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
    pub new_home_start_mib: u64,
    #[serde(default)]
    pub new_home_size_mib: u64,
    #[serde(default)]
    pub new_home_number: u32,
    #[serde(default)]
    pub new_home_partition: String,
    #[serde(default)]
    pub home_used_bytes: u64,
    #[serde(default)]
    pub min_required_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RefreshHomeProbe {
    pub root_partition: String,
    #[serde(default)]
    pub root_fs: String,
    #[serde(default)]
    pub root_total_bytes: u64,
    #[serde(default)]
    pub has_home_dir: bool,
    #[serde(default)]
    pub home_source_subpath: String,
    #[serde(default)]
    pub home_used_bytes: u64,
    #[serde(default)]
    pub min_recommended_home_bytes: u64,
    #[serde(default)]
    pub root_used_bytes: u64,
    #[serde(default)]
    pub error: String,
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
    pub raid_level: RaidLevel,
    #[serde(default)]
    pub raid_disks: Vec<String>,
    #[serde(default = "default_raid_name")]
    pub raid_array_name: String,
    #[serde(default)]
    pub encrypt: bool,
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
            raid_level: RaidLevel::None,
            raid_disks: Vec::new(),
            raid_array_name: default_raid_name(),
            encrypt: false,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_hostname")]
    pub hostname: String,
    #[serde(default)]
    pub auto_login: bool,
}

fn default_hostname() -> String {
    "parch".to_string()
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            full_name: String::new(),
            username: String::new(),
            password: String::new(),
            hostname: default_hostname(),
            auto_login: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParchSettings {
    #[serde(default)]
    pub online_mode: bool,
    #[serde(default = "default_true")]
    pub get_latest_packages: bool,
    #[serde(default)]
    pub bootloader: BootloaderBackend,
    #[serde(default)]
    pub grub_mode: GrubMode,
    #[serde(default)]
    pub enable_migration: bool,
    #[serde(default)]
    pub migration_candidate: Option<MigrationCandidate>,
    #[serde(default)]
    pub migration_items: Vec<MigrationItem>,
    #[serde(default)]
    pub rtc_mode: RtcMode,
    #[serde(default)]
    pub windows_utc_registry: bool,
    #[serde(default = "default_true")]
    pub hidpi_autoscale: bool,
    #[serde(default)]
    pub battery_guard: bool,
    #[serde(default = "default_bat_limit")]
    pub battery_limit: u8,
    #[serde(default = "default_true")]
    pub enable_zram: bool,
}

fn default_bat_limit() -> u8 {
    80
}

impl Default for ParchSettings {
    fn default() -> Self {
        Self {
            online_mode: false,
            get_latest_packages: true,
            bootloader: BootloaderBackend::Refind,
            grub_mode: GrubMode::Auto,
            enable_migration: false,
            migration_candidate: None,
            migration_items: Vec::new(),
            rtc_mode: RtcMode::Auto,
            windows_utc_registry: false,
            hidpi_autoscale: true,
            battery_guard: false,
            battery_limit: 80,
            enable_zram: true,
        }
    }
}

impl ParchSettings {
    /// Resolves whether the installed system will boot in UEFI (`true`) or Legacy BIOS (`false`) mode.
    /// Legacy BIOS hosts never allow rEFInd, and UEFI hosts always install GRUB in UEFI mode.
    pub fn effective_target_uefi(&self, probe: &SystemProbe) -> bool {
        probe.is_uefi
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallRequest {
    #[serde(default = "default_tz")]
    pub timezone: String,
    #[serde(default = "default_locale")]
    pub locale: String,
    #[serde(default = "default_kb")]
    pub keyboard_layout: String,
    #[serde(default)]
    pub keyboard_variant: String,
    #[serde(default)]
    pub storage: StoragePlan,
    #[serde(default)]
    pub user: UserConfig,
    #[serde(default)]
    pub parch: ParchSettings,
    #[serde(default)]
    pub plugin_answers: BTreeMap<String, BTreeMap<String, Value>>,
}

fn default_tz() -> String {
    "UTC".to_string()
}
fn default_locale() -> String {
    "en_US.UTF-8".to_string()
}
fn default_kb() -> String {
    "us".to_string()
}

impl Default for InstallRequest {
    fn default() -> Self {
        Self {
            timezone: default_tz(),
            locale: default_locale(),
            keyboard_layout: default_kb(),
            keyboard_variant: String::new(),
            storage: StoragePlan::default(),
            user: UserConfig::default(),
            parch: ParchSettings::default(),
            plugin_answers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEvent {
    Probe {
        data: SystemProbe,
    },
    Migration {
        candidates: Vec<MigrationCandidate>,
    },
    Phase {
        step_index: usize,
        title: String,
        progress: f64,
    },
    Log {
        line: String,
    },
    Finished {
        ok: bool,
    },
    Failed {
        title: String,
        details: String,
    },
    Error {
        message: String,
    },
    Bye,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
// Command payloads are transient; keeping the request inline avoids a separate heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum WorkerCommand {
    Probe,
    ScanMigration,
    Install {
        request: InstallRequest,
        #[serde(default)]
        probe: Option<SystemProbe>,
        #[serde(default)]
        dry_run: bool,
    },
    Quit,
}
