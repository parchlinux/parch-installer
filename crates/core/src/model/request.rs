use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use super::migration::{MigrationCandidate, MigrationItem};
use super::probe::SystemProbe;
use super::storage::{default_true, StoragePlan};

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
