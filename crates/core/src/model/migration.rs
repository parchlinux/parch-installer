use serde::{Deserialize, Serialize};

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
