use eyre::{bail, Result};
use std::collections::BTreeSet;
use toml::Value;

use super::super::filesystem::{ext4, fat32, swap};
use super::super::{
    apply_manual_raid_and_lvm_ops, apply_partition_operations, blkid_fstype, blkid_uuid,
    ensure_manual_device_not_live, format_and_mount_root, infer_lvm_vg_from_path, parent_disk_path,
    unmount_and_teardown_holders, MountContext, PreparedTarget,
};
use crate::model::{ManualLvmOp, PartitionOpKind, StoragePlan, SystemProbe};

pub(super) fn prepare_manual(
    ctx: &mut MountContext,
    plan: &StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
    prepared: &mut PreparedTarget,
) -> Result<()> {
    let Some(manual) = &plan.manual else {
        bail!("Manual mode requires a root partition assignment.");
    };
    if manual.root_partition.is_empty() {
        bail!("Manual mode requires a root partition assignment.");
    }
    // Validate all assigned target devices BEFORE executing any destructive operation.
    for dev in [
        manual.root_partition.as_str(),
        manual.boot_partition.as_str(),
        manual.efi_partition.as_str(),
        manual.home_partition.as_str(),
        manual.swap_partition.as_str(),
    ] {
        if !dev.is_empty() {
            ensure_manual_device_not_live(dev, probe)?;
        }
    }

    apply_partition_operations(&plan.operations, probe, ctx)?;
    let lvm_raid_formatted = apply_manual_raid_and_lvm_ops(
        &plan.manual_raid_ops,
        &plan.manual_lvm_ops,
        probe,
        ctx,
        prepared,
    )?;

    prepared.root_partition = manual.root_partition.clone();
    prepared.boot_partition = manual.boot_partition.clone();
    prepared.efi_partition = manual.efi_partition.clone();
    prepared.home_partition = manual.home_partition.clone();
    prepared.swap_partition = manual.swap_partition.clone();
    prepared.filesystem = manual.root_filesystem;

    let manual_targets = [
        manual.root_partition.as_str(),
        manual.home_partition.as_str(),
        manual.swap_partition.as_str(),
        manual.boot_partition.as_str(),
    ];
    let mut visited_devs = BTreeSet::new();
    let mut queue: Vec<String> = manual_targets
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| (*s).to_string())
        .collect();
    while let Some(dev) = queue.pop() {
        if !visited_devs.insert(dev.clone()) {
            continue;
        }
        if let Some(vg) = infer_lvm_vg_from_path(&dev, probe) {
            if prepared.lvm_vg_name.is_empty() {
                prepared.lvm_vg_name = vg.clone();
            }
            if dev == manual.root_partition {
                prepared.lvm_root_lv = dev.clone();
            }
            if dev == manual.swap_partition {
                prepared.lvm_swap_lv = dev.clone();
            }
            if let Some(vg_info) = probe.lvm_vgs.iter().find(|v| v.name == vg) {
                for pv in &vg_info.pvs {
                    queue.push(pv.clone());
                }
            }
            for op in &plan.manual_lvm_ops {
                match op {
                    ManualLvmOp::VgCreate { vg_name, pvs } if vg_name == &vg => {
                        for pv in pvs {
                            queue.push(pv.clone());
                        }
                    }
                    ManualLvmOp::VgExtend { vg_name, pv } if vg_name == &vg => {
                        queue.push(pv.clone());
                    }
                    _ => {}
                }
            }
        }
        if let Some(arr) = probe.raid_arrays.iter().find(|a| a.path == dev) {
            if !prepared.raid_devices.contains(&arr.path) {
                prepared.raid_devices.push(arr.path.clone());
            }
            for m in &arr.members {
                let pd = parent_disk_path(m);
                if !pd.is_empty() && !prepared.raid_member_disks.contains(&pd) {
                    prepared.raid_member_disks.push(pd);
                }
            }
        } else if dev.starts_with("/dev/md") && !prepared.raid_devices.contains(&dev) {
            prepared.raid_devices.push(dev.clone());
        }
    }

    let mut formatted: BTreeSet<String> = plan
        .operations
        .iter()
        .filter(|op| {
            !op.partition_path.is_empty()
                && matches!(op.kind, PartitionOpKind::Create | PartitionOpKind::Format)
        })
        .map(|op| op.partition_path.clone())
        .collect();
    formatted.extend(lvm_raid_formatted);

    if !manual.boot_partition.is_empty()
        && manual.format_boot
        && !formatted.contains(&manual.boot_partition)
    {
        unmount_and_teardown_holders(ctx, &manual.boot_partition);
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &manual.boot_partition], None, false);
        }
        ext4::format(ctx, &manual.boot_partition, "ParchBoot")?;
    }

    if !manual.efi_partition.is_empty()
        && manual.format_efi
        && !formatted.contains(&manual.efi_partition)
    {
        unmount_and_teardown_holders(ctx, &manual.efi_partition);
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &manual.efi_partition], None, false);
        }
        fat32::format(ctx, &manual.efi_partition, "EFI")?;
    }

    let fmt_root = manual.format_root && !formatted.contains(&manual.root_partition);
    if fmt_root {
        unmount_and_teardown_holders(ctx, &manual.root_partition);
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &manual.root_partition], None, false);
        }
    } else if !formatted.contains(&manual.root_partition) && !ctx.dry_run {
        let fs_actual = blkid_fstype(&manual.root_partition, ctx.dry_run);
        if fs_actual.eq_ignore_ascii_case("crypto_LUKS") {
            bail!(
                        "Root partition {} is LUKS-encrypted (crypto_LUKS) and cannot be mounted directly without formatting. Enable 'Format Partition' in Edit, or delete and recreate it.",
                        manual.root_partition
                    );
        }
    }
    prepared.btrfs_subvolumes = format_and_mount_root(
        ctx,
        &manual.root_partition,
        manual.root_filesystem,
        cfg,
        plan.swap_mode,
        fmt_root,
        !manual.home_partition.is_empty(),
    )?;

    if !manual.home_partition.is_empty()
        && manual.format_home
        && !formatted.contains(&manual.home_partition)
    {
        unmount_and_teardown_holders(ctx, &manual.home_partition);
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &manual.home_partition], None, false);
        }
        ext4::format(ctx, &manual.home_partition, "ParchHome")?;
    }

    if !manual.swap_partition.is_empty() {
        unmount_and_teardown_holders(ctx, &manual.swap_partition);
        let already_swap = !ctx.dry_run
            && ctx
                .run(
                    "blkid",
                    &["-o", "value", "-s", "TYPE", &manual.swap_partition],
                    None,
                    false,
                )
                .is_ok_and(|o| o.stdout.trim() == "swap");
        if !formatted.contains(&manual.swap_partition) && !already_swap {
            if !ctx.dry_run {
                let _ = ctx.run("wipefs", &["-af", &manual.swap_partition], None, false);
            }
            swap::format(ctx, &manual.swap_partition, "")?;
        }
        let _ = ctx.run("swapon", &[&manual.swap_partition], None, false);
        ctx.track_swap(&manual.swap_partition);
        if plan.swap_mode.is_hibernate() {
            prepared.resume_uuid = blkid_uuid(&manual.swap_partition, ctx.dry_run);
        }
    }
    Ok(())
}
