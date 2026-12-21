use crate::InstallerState;
use parch_installer_core::model::{RaidBackend, RaidLevel, StoragePlan};

pub(crate) fn raid_plan_active(sp: &StoragePlan) -> bool {
    sp.raid_enabled && sp.raid_level != RaidLevel::None
}

/// Validates the selected RAID settings for Erase mode.
/// Returns `true` when native Btrfs RAID validation fully handled the plan.
pub(crate) fn validate_erase_raid(st: &InstallerState, sp: &StoragePlan) -> Result<bool, String> {
    if sp.raid_enabled && sp.raid_backend == RaidBackend::Btrfs {
        parch_installer_core::disk::validate_btrfs_raid_plan(sp, &st.probe, &st.cfg).map_err(
            |e| {
                let err = format!("{e:#}");
                crate::tr_args("part-raid-native-invalid", &[("err", &err)])
            },
        )?;
        return Ok(true);
    }
    if sp.raid_enabled {
        parch_installer_core::disk::validate_raid_plan(sp.raid_level, &sp.raid_disks, &st.probe)
            .map_err(|e| format!("{e:#}"))?;
    }
    Ok(false)
}

pub(crate) fn usable_raid_disk_mib(
    st: &InstallerState,
    sp: &StoragePlan,
    efi_mib: u64,
    boot_mib: u64,
) -> u64 {
    let per_member: Vec<u64> = sp
        .raid_disks
        .iter()
        .map(|path| {
            st.probe
                .disks
                .iter()
                .find(|d| &d.path == path)
                .map(|d| (d.size_bytes / (1024 * 1024)).saturating_sub(efi_mib + boot_mib))
                .unwrap_or(0)
        })
        .collect();
    sp.raid_level.usable_size_mib(&per_member) + efi_mib + boot_mib
}
