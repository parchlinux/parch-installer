use eyre::{bail, Context, Result};
use std::process::Command;

use super::filesystem::{ext4, fat32, format_partition, resize_filesystem, swap};
use super::{
    ensure_not_live_media, list_disk_partitions_live, parted_end_arg, partition_path,
    probe_disk_size_mib, teardown_block_device, which_exists, MountContext,
};
use crate::model::{PartitionOpKind, PartitionOperation, SystemProbe};

#[allow(clippy::too_many_arguments)]
pub(super) fn wipe_and_partition_disk(
    ctx: &MountContext,
    disk_path: &str,
    probe: &SystemProbe,
    efi_size_mib: Option<u64>,
    boot_size_mib: Option<u64>,
    swap_part_mib: Option<u64>,
    root_for_sep_home_mib: Option<u64>,
    ssd: bool,
) -> Result<(String, String, String, String, String)> {
    let efi_req = efi_size_mib.unwrap_or(0);
    let boot_req = boot_size_mib.unwrap_or(0);
    let sw_req = swap_part_mib.unwrap_or(0);
    let min_req = match root_for_sep_home_mib {
        Some(r_mib) => efi_req + boot_req + sw_req + r_mib + 4096,
        None if swap_part_mib.is_some() || boot_size_mib.is_some() => {
            efi_req + boot_req + sw_req + 6144
        }
        None => 0,
    };
    if min_req > 0 {
        let disk_mib = probe_disk_size_mib(disk_path, probe);
        if disk_mib > 0 && disk_mib < min_req {
            bail!(
                "Target disk {disk_path} ({disk_mib} MiB) is too small for the selected partition layout (need at least {min_req} MiB)."
            );
        }
    }

    teardown_block_device(ctx, disk_path);
    if !ctx.dry_run {
        for p in list_disk_partitions_live(disk_path) {
            let _ = ctx.run("wipefs", &["-af", &p], None, false);
        }
    }
    ctx.run("wipefs", &["-af", disk_path], None, true)?;
    if ssd && which_exists("blkdiscard") {
        let _ = ctx.run("blkdiscard", &["-f", disk_path], None, false);
    }

    let (script, efi_part, boot_part, swap_part, root_part, home_part) = if let (
        Some(efi_mib),
        Some(boot_mib),
    ) =
        (efi_size_mib, boot_size_mib)
    {
        (
            format!(
                "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={boot_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchBoot\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
            ),
            partition_path(disk_path, 1),
            partition_path(disk_path, 2),
            String::new(),
            partition_path(disk_path, 3),
            String::new(),
        )
    } else {
        let (s, efi, sw, root, home) = match (efi_size_mib, swap_part_mib, root_for_sep_home_mib) {
            (Some(efi_mib), Some(sw_mib), Some(root_mib)) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={sw_mib}MiB, type=0657FD6D-A4AB-43C4-84E5-0933C84B4F4F, name=\"ParchSwap\"\nsize={root_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchHome\"\n"
                ),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
                partition_path(disk_path, 4),
            ),
            (Some(efi_mib), None, Some(root_mib)) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={root_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchHome\"\n"
                ),
                partition_path(disk_path, 1),
                String::new(),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
            ),
            (None, Some(sw_mib), Some(root_mib)) => (
                format!(
                    "label: dos\nsize={sw_mib}MiB, type=82\nsize={root_mib}MiB, type=83, bootable\ntype=83\n"
                ),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
            ),
            (None, None, Some(root_mib)) => (
                format!("label: dos\nsize={root_mib}MiB, type=83, bootable\ntype=83\n"),
                String::new(),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
            ),
            (Some(efi_mib), Some(sw_mib), None) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={sw_mib}MiB, type=0657FD6D-A4AB-43C4-84E5-0933C84B4F4F, name=\"ParchSwap\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
                ),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
                String::new(),
            ),
            (Some(efi_mib), None, None) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
                ),
                partition_path(disk_path, 1),
                String::new(),
                partition_path(disk_path, 2),
                String::new(),
            ),
            (None, Some(sw_mib), None) => (
                format!("label: dos\nsize={sw_mib}MiB, type=82\ntype=83, bootable\n"),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                String::new(),
            ),
            (None, None, None) => (
                "label: dos\ntype=83, bootable\n".to_string(),
                String::new(),
                String::new(),
                partition_path(disk_path, 1),
                String::new(),
            ),
        };
        (s, efi, String::new(), sw, root, home)
    };

    ctx.run(
        "sfdisk",
        &["--wipe", "always", disk_path],
        Some(&script),
        true,
    )?;
    let _ = ctx.run("partprobe", &[disk_path], None, false);
    let _ = ctx.run("udevadm", &["settle"], None, false);

    if !efi_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &efi_part], None, false);
        }
        fat32::format(ctx, &efi_part, "EFI")?;
    }
    if !boot_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &boot_part], None, false);
        }
        ext4::format(ctx, &boot_part, "ParchBoot")?;
    }
    if !ctx.dry_run && !swap_part.is_empty() {
        let _ = ctx.run("wipefs", &["-af", &swap_part], None, false);
    }
    if !ctx.dry_run && !root_part.is_empty() {
        let _ = ctx.run("wipefs", &["-af", &root_part], None, false);
    }
    if !home_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &home_part], None, false);
        }
        ext4::format(ctx, &home_part, "ParchHome")?;
    }
    Ok((efi_part, boot_part, swap_part, root_part, home_part))
}

fn extract_part_number(op: &PartitionOperation) -> Result<u32> {
    if op.partition_number > 0 {
        return Ok(op.partition_number);
    }
    let digits = op
        .partition_path
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap_or("");
    digits.parse::<u32>().with_context(|| {
        format!(
            "Could not determine partition number for {}",
            op.partition_path
        )
    })
}

pub(super) fn ensure_unmounted_for_op(ctx: &MountContext, part_path: &str) {
    super::unmount_and_teardown_holders(ctx, part_path);
}

pub(super) fn ensure_gpt_backup_synced(ctx: &MountContext, disk_path: &str) {
    if ctx.dry_run || disk_path.is_empty() {
        return;
    }
    let is_gpt = Command::new("lsblk")
        .args(["-no", "PTTYPE", disk_path])
        .output()
        .ok()
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .eq_ignore_ascii_case("gpt")
        });
    if is_gpt {
        if which_exists("sgdisk") {
            let _ = ctx.run("sgdisk", &["-e", disk_path], None, false);
        }
        // Also clear any pending parted GPT backup-header prompt before resizepart/mkpart
        let _ = ctx.run("parted", &["-s", "-f", disk_path, "print"], None, false);
    }
}

pub fn apply_partition_operations(
    operations: &[PartitionOperation],
    probe: &SystemProbe,
    ctx: &MountContext,
) -> Result<()> {
    if operations.is_empty() {
        return Ok(());
    }
    let mut touched_disks = Vec::new();

    for op in operations {
        ensure_not_live_media(&op.disk_path, probe)?;
        if !op.partition_path.is_empty() {
            ensure_not_live_media(&op.partition_path, probe)?;
        }
        if !op.disk_path.is_empty() && !touched_disks.contains(&op.disk_path) {
            touched_disks.push(op.disk_path.clone());
        }

        match op.kind {
            PartitionOpKind::NewTable => {
                let tbl = if op.table_type == "msdos" || op.table_type == "mbr" {
                    "msdos"
                } else {
                    "gpt"
                };
                teardown_block_device(ctx, &op.disk_path);
                if !ctx.dry_run {
                    for p in list_disk_partitions_live(&op.disk_path) {
                        let _ = ctx.run("wipefs", &["-af", &p], None, false);
                    }
                }
                ctx.run("wipefs", &["-af", &op.disk_path], None, true)?;
                ctx.run("parted", &["-s", &op.disk_path, "mklabel", tbl], None, true)?;
                let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                let _ = ctx.run("udevadm", &["settle"], None, false);
            }
            PartitionOpKind::Delete => {
                let num = extract_part_number(op)?;
                ensure_unmounted_for_op(ctx, &op.partition_path);
                if !ctx.dry_run && !op.partition_path.is_empty() {
                    let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                }
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let num_s = num.to_string();
                ctx.run(
                    "parted",
                    &["-s", "-f", &op.disk_path, "rm", &num_s],
                    None,
                    true,
                )?;
                let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                let _ = ctx.run("udevadm", &["settle"], None, false);
            }
            PartitionOpKind::Resize => {
                let num = extract_part_number(op)?;
                ensure_unmounted_for_op(ctx, &op.partition_path);
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let target_start = if op.new_start_mib > 0 {
                    op.new_start_mib.max(1)
                } else {
                    op.start_mib
                };
                let target_size = if op.new_size_mib > 0 {
                    op.new_size_mib
                } else {
                    op.size_mib
                };
                let is_fat = matches!(op.filesystem.to_lowercase().trim(), "fat32" | "vfat");
                let num_s = num.to_string();

                // Shrink filesystem & end before moving start or when shrinking from the right.
                if target_size < op.size_mib {
                    if !op.filesystem.is_empty() {
                        resize_filesystem(
                            ctx,
                            &op.partition_path,
                            &op.filesystem,
                            target_size,
                            false,
                        )?;
                    }
                    if is_fat {
                        // fatresize already adjusts the partition table entry itself.
                        let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                        let _ = ctx.run("udevadm", &["settle"], None, false);
                        continue;
                    }
                    let shrink_end = format!("{}MiB", op.start_mib + target_size);
                    ctx.run(
                        "parted",
                        &[
                            "---pretend-input-tty",
                            &op.disk_path,
                            "resizepart",
                            &num_s,
                            &shrink_end,
                        ],
                        Some("Yes\n"),
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    if matches!(op.filesystem.to_lowercase().trim(), "linux-swap" | "swap") {
                        swap::format(ctx, &op.partition_path, "")?;
                    }
                }

                // Relocate partition start + data safely with sfdisk --move-data when start changed.
                if target_start != op.start_mib {
                    let sfdisk_in = format!("start={target_start}MiB\n");
                    ctx.run(
                        "sfdisk",
                        &["-N", &num_s, "--move-data", &op.disk_path],
                        Some(&sfdisk_in),
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                }

                // Expand partition end + filesystem when growing.
                if target_size > op.size_mib {
                    let end_mib = target_start + target_size;
                    let end_s = parted_end_arg(&op.disk_path, end_mib, probe);
                    ctx.run(
                        "parted",
                        &["-s", "-f", &op.disk_path, "resizepart", &num_s, &end_s],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    if matches!(op.filesystem.to_lowercase().trim(), "linux-swap" | "swap") {
                        swap::format(ctx, &op.partition_path, "")?;
                    } else if !op.filesystem.is_empty() {
                        resize_filesystem(
                            ctx,
                            &op.partition_path,
                            &op.filesystem,
                            target_size,
                            true,
                        )?;
                    }
                }
            }
            PartitionOpKind::Create => {
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let start_mib = op.start_mib.max(1);
                let end_mib = start_mib + op.size_mib;
                let part_kind = match op.part_type.to_lowercase().as_str() {
                    "extended" => "extended",
                    "logical" => "logical",
                    _ => "primary",
                };
                let start_s = format!("{start_mib}MiB");
                let end_s = parted_end_arg(&op.disk_path, end_mib, probe);
                if part_kind == "extended" {
                    ctx.run(
                        "parted",
                        &[
                            "-s",
                            "-f",
                            "-a",
                            "optimal",
                            &op.disk_path,
                            "mkpart",
                            "extended",
                            &start_s,
                            &end_s,
                        ],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                } else {
                    let fs_hint = match op.filesystem.to_lowercase().as_str() {
                        "btrfs" => "btrfs",
                        "ext4" => "ext4",
                        "xfs" => "xfs",
                        "fat32" | "vfat" => "fat32",
                        "linux-swap" | "swap" => "linux-swap",
                        _ => "ext4",
                    };
                    ctx.run(
                        "parted",
                        &[
                            "-s",
                            "-f",
                            "-a",
                            "optimal",
                            &op.disk_path,
                            "mkpart",
                            part_kind,
                            fs_hint,
                            &start_s,
                            &end_s,
                        ],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    let num = extract_part_number(op)?;
                    let num_s = num.to_string();
                    for flag in &op.flags {
                        let _ = ctx.run(
                            "parted",
                            &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                            None,
                            false,
                        );
                    }
                    if !op.filesystem.is_empty() && op.filesystem != "unformatted" {
                        if !ctx.dry_run {
                            teardown_block_device(ctx, &op.partition_path);
                            let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                        }
                        format_partition(ctx, &op.partition_path, &op.filesystem, &op.label)?;
                    }
                }
            }
            PartitionOpKind::Format => {
                ensure_unmounted_for_op(ctx, &op.partition_path);
                if !ctx.dry_run && !op.partition_path.is_empty() {
                    let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                }
                if !op.filesystem.is_empty() && op.filesystem != "unformatted" {
                    format_partition(ctx, &op.partition_path, &op.filesystem, &op.label)?;
                }
                if !op.flags.is_empty() {
                    let num = extract_part_number(op)?;
                    let num_s = num.to_string();
                    for flag in &op.flags {
                        let _ = ctx.run(
                            "parted",
                            &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                            None,
                            false,
                        );
                    }
                }
            }
            PartitionOpKind::EditFlags => {
                let num = extract_part_number(op)?;
                let num_s = num.to_string();
                for flag in &op.flags {
                    let _ = ctx.run(
                        "parted",
                        &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                        None,
                        false,
                    );
                }
            }
        }
    }

    for disk in &touched_disks {
        let _ = ctx.run("partprobe", &[disk], None, false);
    }
    let _ = ctx.run("udevadm", &["settle"], None, false);
    Ok(())
}
