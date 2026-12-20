use eyre::{bail, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use toml::Value;

use super::{
    apply_manual_raid_and_lvm_ops, apply_partition_operations, blkid_fstype, blkid_uuid,
    configured_btrfs_subvolumes, create_mdadm_array, delete_btrfs_subvolume_recursive,
    effective_swap_mib, ensure_clean_temp_mount, ensure_manual_device_not_live,
    ensure_not_live_media, format_and_mount_root, infer_lvm_vg_from_path, is_ssd, parent_disk_path,
    partition_path, probe_disk_size_mib, setup_lvm_layout, setup_swapfile, teardown_block_device,
    validate_lvm_vg_name, validate_raid_plan, which_exists, wipe_and_partition_disk,
    wipe_and_partition_raid_disk, MountContext, PreparedTarget,
};
use crate::config::get_u64;
use crate::model::{
    FilesystemType, InstallRequest, ManualLvmOp, PartitionMode, PartitionOpKind, RaidLevel,
    StoragePlan, SystemProbe,
};

pub fn prepare_storage(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &mut MountContext,
) -> Result<PreparedTarget> {
    let plan: &StoragePlan = &request.storage;
    let efi_size_mib = get_u64(cfg, "partition", "efi_size_mib", 512);
    let target_uefi = request.parch.effective_target_uefi(probe);

    let mut prepared = PreparedTarget {
        target_root: ctx.target_root.clone(),
        filesystem: plan.filesystem,
        ..Default::default()
    };

    match plan.mode {
        PartitionMode::Erase => {
            let want_swap_part = plan.swap_mode.is_partition();
            let swap_part_mib =
                effective_swap_mib(plan.swap_mode, plan.swap_size_mib, probe.total_ram_bytes);
            let want_sep_home = plan.erase_separate_home;
            let sep_root_mib = plan.erase_root_size_mib.max(12_288);
            let use_raid = plan.raid_enabled && plan.raid_level != RaidLevel::None;

            // rEFInd on UEFI cannot natively decrypt LUKS2 or read LVM/mdadm 1.2 at boot time.
            // Reserve an unencrypted, plain /boot partition whenever rEFInd is selected with any of them.
            let need_lvm = plan.erase_use_lvm
                || (plan.encrypt && (want_swap_part || want_sep_home))
                || (use_raid && (want_swap_part || want_sep_home));
            let need_unencrypted_boot = request.parch.bootloader
                == crate::model::BootloaderBackend::Refind
                && target_uefi
                && (plan.encrypt || need_lvm || use_raid);
            let boot_size_mib = need_unencrypted_boot.then_some(1024);

            if need_lvm {
                validate_lvm_vg_name(&plan.erase_vg_name)?;
            }
            if plan.encrypt && plan.luks_passphrase.is_empty() {
                bail!("LUKS passphrase cannot be empty when encryption is enabled.");
            }
            if need_lvm
                && !ctx.dry_run
                && (!which_exists("pvcreate")
                    || !which_exists("vgcreate")
                    || !which_exists("lvcreate")
                    || !which_exists("vgchange"))
            {
                bail!("LVM2 tools (pvcreate/vgcreate/lvcreate/vgchange) are required for LVM partitions.");
            }

            if use_raid {
                validate_raid_plan(plan.raid_level, &plan.raid_disks, probe)?;
                if !ctx.dry_run && !which_exists("mdadm") {
                    bail!("mdadm is required for Software RAID installations.");
                }
                let efi_req = if target_uefi { efi_size_mib } else { 0 };
                let boot_req = boot_size_mib.unwrap_or(0);
                let per_member_sizes_mib: Vec<u64> = plan
                    .raid_disks
                    .iter()
                    .map(|d| probe_disk_size_mib(d, probe).saturating_sub(efi_req + boot_req))
                    .collect();
                let usable_mib = plan.raid_level.usable_size_mib(&per_member_sizes_mib);
                let sw_req = if want_swap_part { swap_part_mib } else { 0 };
                let min_usable_req = sw_req
                    + if want_sep_home {
                        sep_root_mib + 4096
                    } else {
                        6144
                    };
                if usable_mib > 0 && usable_mib < min_usable_req {
                    bail!(
                        "Selected {} disks provide ~{usable_mib} MiB usable capacity, which is too small (need at least {min_usable_req} MiB).",
                        plan.raid_level.label()
                    );
                }

                let mut raid_members = Vec::new();
                let mut primary_efi = String::new();
                let mut primary_boot = String::new();
                let mut secondary_efis = Vec::new();
                let mut secondary_boots = Vec::new();

                for (idx, disk_path) in plan.raid_disks.iter().enumerate() {
                    let ssd = is_ssd(disk_path, probe);
                    let disk_efi = target_uefi.then_some(efi_size_mib);
                    // Mirror /boot size on every RAID member disk so all member partitions stay
                    // identically sized and secondary disks have a bootable /boot backup for rEFInd.
                    let disk_boot = boot_size_mib;
                    let (efi_p, boot_p, raid_p) =
                        wipe_and_partition_raid_disk(ctx, disk_path, disk_efi, disk_boot, ssd)?;
                    if idx == 0 {
                        primary_efi = efi_p;
                        primary_boot = boot_p;
                    } else {
                        if !efi_p.is_empty() {
                            secondary_efis.push(efi_p);
                        }
                        if !boot_p.is_empty() {
                            secondary_boots.push(boot_p);
                        }
                    }
                    raid_members.push(raid_p);
                }

                let md_dev =
                    create_mdadm_array(ctx, &plan.raid_array_name, plan.raid_level, &raid_members)?;
                prepared.raid_devices.push(md_dev.clone());
                prepared.raid_member_disks = plan.raid_disks.clone();
                prepared.secondary_efi_partitions = secondary_efis;
                prepared.secondary_boot_partitions = secondary_boots;
                if !primary_boot.is_empty() {
                    prepared.boot_partition = primary_boot;
                }
                prepared.efi_partition = primary_efi;

                let mut root_dev = md_dev;
                if plan.encrypt {
                    if plan.luks_passphrase.is_empty() {
                        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
                    }
                    let mapper = "parch_crypt";
                    if !ctx.dry_run {
                        let _ = ctx.run("vgchange", &["-an", &plan.erase_vg_name], None, false);
                        if Path::new("/dev/mapper/parch_crypt").exists() {
                            let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
                        }
                    }
                    ctx.run(
                        "cryptsetup",
                        &[
                            "luksFormat",
                            "--type",
                            "luks2",
                            "--pbkdf",
                            "pbkdf2",
                            "--batch-mode",
                            "--key-file=-",
                            &root_dev,
                        ],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.run(
                        "cryptsetup",
                        &["open", "--key-file=-", &root_dev, mapper],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.track_luks(mapper);
                    prepared.luks_mapper_name = mapper.to_string();
                    prepared.luks_backing_partition = root_dev;
                    root_dev = format!("/dev/mapper/{mapper}");
                }

                if need_lvm {
                    root_dev = setup_lvm_layout(
                        ctx,
                        &mut prepared,
                        &root_dev,
                        &plan.erase_vg_name,
                        want_swap_part,
                        swap_part_mib,
                        plan.swap_mode.is_hibernate(),
                        want_sep_home,
                        sep_root_mib,
                    )?;
                }

                prepared.root_partition = root_dev.clone();
                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &root_dev,
                    plan.filesystem,
                    cfg,
                    plan.swap_mode,
                    true,
                    !prepared.home_partition.is_empty(),
                )?;
            } else {
                if plan.target_disk.is_empty() {
                    bail!("No target disk selected for Erase Disk installation.");
                }
                ensure_not_live_media(&plan.target_disk, probe)?;
                let ssd = is_ssd(&plan.target_disk, probe);
                let physical_swap_mib = if want_swap_part && !plan.encrypt && !need_lvm {
                    Some(swap_part_mib)
                } else {
                    None
                };
                let physical_root_for_home = if want_sep_home && !plan.encrypt && !need_lvm {
                    Some(sep_root_mib)
                } else {
                    None
                };
                if need_lvm {
                    let disk_mib = probe_disk_size_mib(&plan.target_disk, probe);
                    let sw_req = if want_swap_part { swap_part_mib } else { 0 };
                    let boot_req = boot_size_mib.unwrap_or(0);
                    let min_req = (if target_uefi { efi_size_mib } else { 0 })
                        + boot_req
                        + sw_req
                        + if want_sep_home {
                            sep_root_mib + 4096
                        } else {
                            6144
                        };
                    if disk_mib > 0 && disk_mib < min_req {
                        bail!(
                            "Target disk {} ({disk_mib} MiB) is too small for the selected LVM/encrypted layout (need at least {min_req} MiB).",
                            plan.target_disk
                        );
                    }
                }

                let (efi_part, boot_part, swap_part, raw_root, phys_home_part) =
                    wipe_and_partition_disk(
                        ctx,
                        &plan.target_disk,
                        probe,
                        target_uefi.then_some(efi_size_mib),
                        boot_size_mib,
                        physical_swap_mib,
                        physical_root_for_home,
                        ssd,
                    )?;

                let mut root_dev = raw_root.clone();
                if !boot_part.is_empty() {
                    prepared.boot_partition = boot_part;
                }
                if !phys_home_part.is_empty() {
                    prepared.home_partition = phys_home_part;
                }
                if plan.encrypt {
                    if plan.luks_passphrase.is_empty() {
                        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
                    }
                    let mapper = "parch_crypt";
                    if !ctx.dry_run {
                        let _ = ctx.run("vgchange", &["-an", &plan.erase_vg_name], None, false);
                        if Path::new("/dev/mapper/parch_crypt").exists() {
                            let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
                        }
                    }
                    ctx.run(
                        "cryptsetup",
                        &[
                            "luksFormat",
                            "--type",
                            "luks2",
                            "--pbkdf",
                            "pbkdf2",
                            "--batch-mode",
                            "--key-file=-",
                            &raw_root,
                        ],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.run(
                        "cryptsetup",
                        &["open", "--key-file=-", &raw_root, mapper],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.track_luks(mapper);
                    let crypt_dev = format!("/dev/mapper/{mapper}");
                    prepared.luks_mapper_name = mapper.to_string();
                    prepared.luks_backing_partition = raw_root;
                    root_dev = crypt_dev;
                }

                if need_lvm {
                    root_dev = setup_lvm_layout(
                        ctx,
                        &mut prepared,
                        &root_dev,
                        &plan.erase_vg_name,
                        want_swap_part,
                        swap_part_mib,
                        plan.swap_mode.is_hibernate(),
                        want_sep_home,
                        sep_root_mib,
                    )?;
                } else if !swap_part.is_empty() {
                    ctx.run("mkswap", &["-L", "ParchSwap", &swap_part], None, true)?;
                    let _ = ctx.run("swapon", &[&swap_part], None, false);
                    ctx.track_swap(&swap_part);
                    prepared.swap_partition = swap_part.clone();
                    if plan.swap_mode.is_hibernate() {
                        prepared.resume_uuid = blkid_uuid(&swap_part, ctx.dry_run);
                    }
                }

                prepared.root_partition = root_dev.clone();
                prepared.efi_partition = efi_part;
                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &root_dev,
                    plan.filesystem,
                    cfg,
                    plan.swap_mode,
                    true,
                    !prepared.home_partition.is_empty(),
                )?;
            }
        }
        PartitionMode::Alongside => {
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
        }
        PartitionMode::Refresh => {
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
                        let used_gib =
                            home_probe.home_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        let req_gib = home_probe.min_recommended_home_bytes as f64
                            / (1024.0 * 1024.0 * 1024.0);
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
                if let Err(e) = ctx.run("mount", &[&hm.new_home_partition, &dst_mnt_s], None, true)
                {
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
                    match crate::probe::detect_refresh_home_subpath(src_mnt, effective_fs.as_str())
                    {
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

            super::unmount_and_teardown_holders(ctx, &plan.refresh_root_partition);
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
                if plan.refresh_home_migration.is_some() && !to_delete.iter().any(|s| s == "/@home")
                {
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
        }
        PartitionMode::Manual => {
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
                &mut prepared,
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
                super::unmount_and_teardown_holders(ctx, &manual.boot_partition);
                if !ctx.dry_run {
                    let _ = ctx.run("wipefs", &["-af", &manual.boot_partition], None, false);
                }
                ctx.run(
                    "mkfs.ext4",
                    &["-F", "-L", "ParchBoot", &manual.boot_partition],
                    None,
                    true,
                )?;
            }

            if !manual.efi_partition.is_empty()
                && manual.format_efi
                && !formatted.contains(&manual.efi_partition)
            {
                super::unmount_and_teardown_holders(ctx, &manual.efi_partition);
                if !ctx.dry_run {
                    let _ = ctx.run("wipefs", &["-af", &manual.efi_partition], None, false);
                }
                ctx.run(
                    "mkfs.fat",
                    &["-F32", "-n", "EFI", &manual.efi_partition],
                    None,
                    true,
                )?;
            }

            let fmt_root = manual.format_root && !formatted.contains(&manual.root_partition);
            if fmt_root {
                super::unmount_and_teardown_holders(ctx, &manual.root_partition);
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
                super::unmount_and_teardown_holders(ctx, &manual.home_partition);
                if !ctx.dry_run {
                    let _ = ctx.run("wipefs", &["-af", &manual.home_partition], None, false);
                }
                ctx.run(
                    "mkfs.ext4",
                    &["-F", "-L", "ParchHome", &manual.home_partition],
                    None,
                    true,
                )?;
            }

            if !manual.swap_partition.is_empty() {
                super::unmount_and_teardown_holders(ctx, &manual.swap_partition);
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
                    ctx.run("mkswap", &[&manual.swap_partition], None, true)?;
                }
                let _ = ctx.run("swapon", &[&manual.swap_partition], None, false);
                ctx.track_swap(&manual.swap_partition);
                if plan.swap_mode.is_hibernate() {
                    prepared.resume_uuid = blkid_uuid(&manual.swap_partition, ctx.dry_run);
                }
            }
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
