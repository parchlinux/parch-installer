mod btrfs;
mod mdadm;

use eyre::Result;
use toml::Value;

use super::{MountContext, PreparedTarget};
use crate::model::{InstallRequest, RaidBackend, RaidLevel, StoragePlan, SystemProbe};

/// Capabilities advertised by a RAID backend without touching any device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaidBackendCapabilities {
    pub levels: &'static [RaidLevel],
    pub requires_uefi: bool,
    pub supports_lvm: bool,
    pub supports_encryption: bool,
    pub supports_swap: bool,
    pub supports_separate_home: bool,
    pub exact_member_count: Option<usize>,
}

impl RaidBackendCapabilities {
    pub fn supports_level(&self, level: RaidLevel) -> bool {
        self.levels.contains(&level)
    }
}

/// Shared behaviour implemented by the two serialized RAID backends.
pub trait RaidBackendOps: Sync {
    fn backend(&self) -> RaidBackend;
    fn capabilities(&self) -> RaidBackendCapabilities;
    fn validate_plan(&self, plan: &StoragePlan, probe: &SystemProbe, cfg: &Value) -> Result<()>;
    #[allow(clippy::too_many_arguments)]
    fn prepare(
        &self,
        ctx: &mut MountContext,
        request: &InstallRequest,
        probe: &SystemProbe,
        cfg: &Value,
        prepared: &mut PreparedTarget,
        efi_size_mib: u64,
    ) -> Result<()>;
}

/// Dispatches the serialized RAID backend enum to its implementation.
pub fn raid_backend_ops(backend: RaidBackend) -> &'static dyn RaidBackendOps {
    match backend {
        RaidBackend::Mdadm => &mdadm::BACKEND,
        RaidBackend::Btrfs => &btrfs::BACKEND,
    }
}

pub use btrfs::validate_btrfs_raid_plan;
pub(super) use mdadm::{apply_manual_raid_ops, ensure_manual_raid_tools};
pub use mdadm::{sanitize_md_name, validate_raid_plan, write_mdadm_conf};
