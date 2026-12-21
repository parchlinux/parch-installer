use eyre::{bail, Result};
use std::fs;
use std::path::Path;
use toml::Value;

use super::super::{
    apply_partition_operations, blkid_fstype, configured_btrfs_subvolumes,
    delete_btrfs_subvolume_recursive, ensure_clean_temp_mount, ensure_not_live_media,
    format_and_mount_root, parent_disk_path, teardown_block_device, unmount_and_teardown_holders,
    MountContext, PreparedTarget,
};
use crate::model::{FilesystemType, StoragePlan, SystemProbe};

pub(super) fn prepare_refresh(
    ctx: &mut MountContext,
    plan: &StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
    prepared: &mut PreparedTarget,
) -> Result<()> {
    if plan.refresh_root_partition.is_empty() {
        bail!("No existing root partition selected for Refresh mode.");
    }
    let p_disk = parent_disk_path(&plan.refresh_root_partition);
    ensure_not_live_media(&p_disk, probe)?;

    let effective_fs = if !ctx.dry_run {
        let fs_actual = blkid_fstype(&plan.refresh_root_partition, ctx.dry_run);
        if fs_actual.eq_ignore_ascii_case("crypto_LUKS") {
            bail!(
                        "Partition {} is LUKS-encrypted (crypto_LUKS) and cannot be refreshed directly. Choose Erase Disk or format/recreate it in Manual mode.",
                        plan.refresh_root_partition
                    );
        }
        if fs_actual.eq_ignore_ascii_case("btrfs") {
            FilesystemType::Btrfs
        } else if matches!(fs_actual.to_lowercase().as_str(), "ext4" | "ext3") {
            FilesystemType::Ext4
        } else {
            bail!(
                        "Unsupported filesystem '{fs_actual}' on {} for Refresh mode (expected btrfs or ext4).",
                        plan.refresh_root_partition
                    );
        }
    } else {
        plan.filesystem
    };

    prepared.root_partition = plan.refresh_root_partition.clone();
    prepared.efi_partition = plan.refresh_efi_partition.clone();
    prepared.home_partition = plan.refresh_home_partition.clone();
    prepared.filesystem = effective_fs;

    if let Some(ref hm) = plan.refresh_home_migration {
        if !plan.refresh_home_partition.is_empty() {
            bail!("Cannot both reuse an existing /home partition and migrate /home to a new one.");
        }
        if hm.new_home_partition.is_empty() || hm.new_home_size_mib < 1024 {
            bail!("Invalid new /home partition target size.");
        }
        ensure_not_live_media(&hm.disk_path, probe)?;

        if !ctx.dry_run {
            let home_probe = crate::probe::probe_refresh_home(&plan.refresh_root_partition);
            if !home_probe.error.is_empty() {
                bail!("{}", home_probe.error);
            }
            if !home_probe.has_home_dir {
                bail!(
                    "No /home directory found inside {} to copy onto a separate /home partition.",
                    plan.refresh_root_partition
                );
            }
            let new_home_bytes = hm.new_home_size_mib.saturating_mul(1024 * 1024);
            if new_home_bytes < home_probe.min_recommended_home_bytes {
                let used_gib = home_probe.home_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                let req_gib =
                    home_probe.min_recommended_home_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                let avail_gib = new_home_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                bail!(
                            "Insufficient space for separate /home partition: existing /home uses {used_gib:.1} GiB and needs at least {req_gib:.1} GiB with headroom, but only {avail_gib:.1} GiB was allocated."
                        );
            }
            if hm.shrink_partition == plan.refresh_root_partition && hm.shrink_new_mib > 0 {
                if hm.shrink_new_mib < crate::probe::MIN_SPLIT_REFRESH_ROOT_MIB {
                    bail!(
                                "Shrinking {} to {} MiB would leave less than {:.1} GiB for the refreshed Root system.",
                                plan.refresh_root_partition,
                                hm.shrink_new_mib,
                                crate::probe::MIN_SPLIT_REFRESH_ROOT_MIB as f64 / 1024.0
                            );
                }
                let reserve_buf = if effective_fs == FilesystemType::Btrfs {
                    1024 * 1024 * 1024
                } else {
                    512 * 1024 * 1024
                };
                if hm.shrink_new_mib.saturating_mul(1024 * 1024)
                    < home_probe.root_used_bytes.saturating_add(reserve_buf)
                {
                    bail!(
                                "Cannot safely shrink {} to {} MiB before moving /home because current used data plus filesystem overhead exceeds that size.",
                                plan.refresh_root_partition,
                                hm.shrink_new_mib
                            );
                }
            }
        }

        ctx.log(&format!(
            "Creating new /home partition {} ({} MiB) before copying user data...",
            hm.new_home_partition, hm.new_home_size_mib
        ));
        apply_partition_operations(&plan.operations, probe, ctx)?;

        // Step 2: Copy /home safely onto the new partition BEFORE wiping Root OS files.
        teardown_block_device(ctx, &plan.refresh_root_partition);
        teardown_block_device(ctx, &hm.new_home_partition);

        let src_mnt = Path::new("/tmp/parch-refresh-home-src");
        let dst_mnt = Path::new("/tmp/parch-refresh-home-dst");
        ensure_clean_temp_mount(ctx, src_mnt)?;
        ensure_clean_temp_mount(ctx, dst_mnt)?;
        let src_mnt_s = src_mnt.to_string_lossy().to_string();
        let dst_mnt_s = dst_mnt.to_string_lossy().to_string();
        let src_opts = if effective_fs == FilesystemType::Btrfs {
            "ro,subvolid=5"
        } else {
            "ro"
        };
        ctx.run(
            "mount",
            &["-o", src_opts, &plan.refresh_root_partition, &src_mnt_s],
            None,
            true,
        )?;
        if let Err(e) = ctx.run("mount", &[&hm.new_home_partition, &dst_mnt_s], None, true) {
            let _ = ctx.run("umount", &[&src_mnt_s], None, false);
            return Err(e);
        }

        let src_dir = if ctx.dry_run {
            if effective_fs == FilesystemType::Btrfs {
                src_mnt.join("@home")
            } else {
                src_mnt.join("home")
            }
        } else {
            match crate::probe::detect_refresh_home_subpath(src_mnt, effective_fs.as_str()) {
                Some((_, p)) => p,
                None => {
                    let _ = ctx.run("umount", &[&dst_mnt_s], None, false);
                    let _ = ctx.run("umount", &[&src_mnt_s], None, false);
                    bail!(
                        "Could not locate /home inside {} after mounting.",
                        plan.refresh_root_partition
                    );
                }
            }
        };
        let src_arg = format!("{}/", src_dir.display());
        let dst_arg = format!("{}/", dst_mnt.display());
        ctx.log(&format!(
                    "Migrating user /home data (excluding .cache, .config, .local, dotfiles) from {} ({}) -> {}...",
                    plan.refresh_root_partition,
                    src_dir.display(),
                    hm.new_home_partition
                ));
        let copy_res = ctx.run(
            "rsync",
            &[
                "-aHAX",
                "--numeric-ids",
                "--exclude=/lost+found",
                "--exclude=/.*",
                "--exclude=/*/.*",
                &src_arg,
                &dst_arg,
            ],
            None,
            true,
        );
        let _ = ctx.run("sync", &[], None, false);
        let _ = ctx.run("umount", &[&dst_mnt_s], None, false);
        let _ = ctx.run("umount", &[&src_mnt_s], None, false);
        copy_res?;

        prepared.home_partition = hm.new_home_partition.clone();
    }

    unmount_and_teardown_holders(ctx, &plan.refresh_root_partition);
    let has_sep_home = !prepared.home_partition.is_empty();
    if effective_fs == FilesystemType::Btrfs {
        let top = Path::new("/tmp/parch-btrfs-refresh");
        ensure_clean_temp_mount(ctx, top)?;
        let top_s = top.to_string_lossy().to_string();
        ctx.run(
            "mount",
            &["-o", "subvolid=5", &plan.refresh_root_partition, &top_s],
            None,
            true,
        )?;
        let all_subvols = configured_btrfs_subvolumes(cfg, plan.swap_mode);
        let mut to_delete: Vec<String> = all_subvols
            .iter()
            .filter(|(mp, _)| mp != "/home" || plan.refresh_home_migration.is_some())
            .map(|(_, sub)| sub.clone())
            .collect();
        for default_sub in ["/@", "/@cache", "/@log", "/@swap"] {
            if !to_delete.iter().any(|s| s == default_sub) {
                to_delete.push(default_sub.to_string());
            }
        }
        if plan.refresh_home_migration.is_some() && !to_delete.iter().any(|s| s == "/@home") {
            // Safe to reclaim old @home on Btrfs only after rsync to the new /home partition succeeded.
            to_delete.push("/@home".to_string());
        }
        let mut subvols = all_subvols;
        if has_sep_home {
            subvols.retain(|(mp, _)| mp != "/home");
        }
        subvols.sort_by_key(|(_, s)| s.trim_matches('/').split('/').count());
        let refresh_prep: Result<()> = (|| {
            for sub_del in &to_delete {
                delete_btrfs_subvolume_recursive(ctx, top, sub_del)?;
            }
            for (_, sub) in &subvols {
                let tgt = top.join(sub.trim_start_matches('/'));
                if ctx.dry_run || !tgt.exists() {
                    if !ctx.dry_run {
                        if let Some(parent) = tgt.parent() {
                            fs::create_dir_all(parent)?;
                        }
                    }
                    let ts = tgt.to_string_lossy().to_string();
                    ctx.run("btrfs", &["subvolume", "create", &ts], None, true)?;
                }
            }
            Ok(())
        })();
        let _ = ctx.run("umount", &[&top_s], None, false);
        refresh_prep?;

        prepared.btrfs_subvolumes = format_and_mount_root(
            ctx,
            &plan.refresh_root_partition,
            FilesystemType::Btrfs,
            cfg,
            plan.swap_mode,
            false,
            has_sep_home,
        )?;
    } else {
        if !has_sep_home {
            bail!(
                        "Refresh mode on ext4 requires selecting an existing separate /home partition or enabling 'Move /home to a New Separate Partition'."
                    );
        }
        prepared.btrfs_subvolumes = format_and_mount_root(
            ctx,
            &plan.refresh_root_partition,
            FilesystemType::Ext4,
            cfg,
            plan.swap_mode,
            true,
            true,
        )?;
    }
    Ok(())
}
