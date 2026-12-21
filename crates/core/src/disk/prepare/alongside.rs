use eyre::{bail, Result};
use toml::Value;

use super::super::{
    apply_partition_operations, ensure_not_live_media, format_and_mount_root, partition_path,
    MountContext, PreparedTarget,
};
use crate::model::{PartitionOpKind, StoragePlan, SystemProbe};

pub(super) fn prepare_alongside(
    ctx: &mut MountContext,
    plan: &StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
    prepared: &mut PreparedTarget,
) -> Result<()> {
    let Some(alongside) = &plan.alongside else {
        bail!("Dual-Boot (Alongside) configuration is missing.");
    };
    ensure_not_live_media(&alongside.disk_path, probe)?;
    apply_partition_operations(&plan.operations, probe, ctx)?;

    let new_root = partition_path(&alongside.disk_path, alongside.new_root_number);
    prepared.root_partition = new_root.clone();
    prepared.efi_partition = alongside.efi_partition.clone();
    prepared.filesystem = alongside.filesystem;

    let already_formatted = plan.operations.iter().any(|op| {
        op.partition_path == new_root
            && matches!(op.kind, PartitionOpKind::Create | PartitionOpKind::Format)
    });
    prepared.btrfs_subvolumes = format_and_mount_root(
        ctx,
        &new_root,
        alongside.filesystem,
        cfg,
        plan.swap_mode,
        !already_formatted,
        false,
    )?;
    Ok(())
}
