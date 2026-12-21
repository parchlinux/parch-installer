use eyre::Result;
use std::collections::BTreeSet;

use super::lvm::{apply_manual_lvm_ops, ensure_manual_lvm_tools, infer_lvm_vg_from_path};
use super::raid::{apply_manual_raid_ops, ensure_manual_raid_tools};
use super::{ensure_not_live_media, parent_disk_path, MountContext, PreparedTarget};
use crate::model::{ManualLvmOp, ManualRaidOp, SystemProbe};

pub(super) fn ensure_manual_device_not_live(dev_path: &str, probe: &SystemProbe) -> Result<()> {
    let p_disk = parent_disk_path(dev_path);
    ensure_not_live_media(&p_disk, probe)?;
    if let Some(arr) = probe.raid_arrays.iter().find(|a| a.path == dev_path) {
        for member in &arr.members {
            ensure_not_live_media(&parent_disk_path(member), probe)?;
        }
    }
    if let Some(vg_name) = infer_lvm_vg_from_path(dev_path, probe) {
        if let Some(vg) = probe.lvm_vgs.iter().find(|v| v.name == vg_name) {
            for pv in &vg.pvs {
                ensure_not_live_media(&parent_disk_path(pv), probe)?;
            }
        }
    }
    Ok(())
}

pub fn apply_manual_raid_and_lvm_ops(
    raid_ops: &[ManualRaidOp],
    lvm_ops: &[ManualLvmOp],
    probe: &SystemProbe,
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
) -> Result<BTreeSet<String>> {
    ensure_manual_raid_tools(raid_ops, ctx)?;
    ensure_manual_lvm_tools(lvm_ops, ctx)?;

    apply_manual_raid_ops(raid_ops, probe, ctx, prepared)?;
    let formatted = apply_manual_lvm_ops(lvm_ops, probe, ctx)?;

    Ok(formatted)
}
