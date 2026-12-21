mod alongside;
mod erase;
mod manual;
mod refresh;

use eyre::Result;
use toml::Value;

use super::{setup_swapfile, validate_btrfs_raid_plan, MountContext, PreparedTarget};
use crate::config::get_u64;
use crate::model::{InstallRequest, PartitionMode, StoragePlan, SystemProbe};

pub fn prepare_storage(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &mut MountContext,
) -> Result<PreparedTarget> {
    let plan: &StoragePlan = &request.storage;
    validate_btrfs_raid_plan(plan, probe, cfg)?;
    let efi_size_mib = get_u64(cfg, "partition", "efi_size_mib", 512);

    let mut prepared = PreparedTarget {
        target_root: ctx.target_root.clone(),
        filesystem: plan.filesystem,
        ..Default::default()
    };

    match plan.mode {
        PartitionMode::Erase => {
            erase::prepare_erase(ctx, request, probe, cfg, &mut prepared, efi_size_mib)?;
        }
        PartitionMode::Alongside => {
            alongside::prepare_alongside(ctx, plan, probe, cfg, &mut prepared)?;
        }
        PartitionMode::Refresh => {
            refresh::prepare_refresh(ctx, plan, probe, cfg, &mut prepared)?;
        }
        PartitionMode::Manual => {
            manual::prepare_manual(ctx, plan, probe, cfg, &mut prepared)?;
        }
    }

    if !prepared.home_partition.is_empty() {
        let home_dst = ctx.target_root.join("home");
        let hp = prepared.home_partition.clone();
        ctx.mount(&hp, &home_dst, None)?;
    }

    if !prepared.boot_partition.is_empty() {
        let boot_dst = ctx.target_root.join("boot");
        let bp = prepared.boot_partition.clone();
        ctx.mount(&bp, &boot_dst, None)?;
    }

    if !prepared.efi_partition.is_empty() {
        let efi_dst = ctx.target_root.join("boot/efi");
        let ep = prepared.efi_partition.clone();
        ctx.mount(&ep, &efi_dst, None)?;
    }

    if prepared.swap_partition.is_empty() {
        setup_swapfile(
            ctx,
            &mut prepared,
            plan.swap_mode,
            plan.swap_size_mib,
            probe.total_ram_bytes,
        )?;
    }

    Ok(prepared)
}
