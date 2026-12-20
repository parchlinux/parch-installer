use eyre::Result;
use std::fs;
use std::path::Path;
use toml::Value;

use super::{blkid_uuid, configured_btrfs_subvolumes, which_exists, MountContext, PreparedTarget};
use crate::model::{FilesystemType, SwapMode};

pub(super) fn ensure_clean_temp_mount(ctx: &MountContext, mountpoint: &Path) -> Result<()> {
    if !ctx.dry_run {
        let mp_s = mountpoint.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&mp_s], None, false);
        fs::create_dir_all(mountpoint)?;
    }
    Ok(())
}

pub(super) fn delete_btrfs_subvolume_recursive(
    ctx: &MountContext,
    top_mount: &Path,
    sub_rel: &str,
) -> Result<()> {
    let rel_clean = sub_rel.trim_start_matches('/');
    let sub_root = top_mount.join(rel_clean);
    if ctx.dry_run {
        let cs = sub_root.to_string_lossy().to_string();
        ctx.run("btrfs", &["subvolume", "delete", &cs], None, true)?;
        return Ok(());
    }
    if !sub_root.exists() {
        return Ok(());
    }

    // Delete nested child subvolumes (e.g. systemd /var/lib/machines, /var/lib/portables, snapshots)
    // deepest-first before deleting the parent subvolume.
    let top_s = top_mount.to_string_lossy().to_string();
    if let Ok(out) = ctx.run("btrfs", &["subvolume", "list", "-o", &top_s], None, false) {
        let prefix = format!("{rel_clean}/");
        let mut children: Vec<String> = out
            .stdout
            .lines()
            .filter_map(|line| line.split(" path ").nth(1))
            .map(str::trim)
            .filter(|p| p.starts_with(&prefix))
            .map(str::to_string)
            .collect();
        // Sort deepest path first
        children.sort_by_key(|p| std::cmp::Reverse(p.matches('/').count()));
        for child_rel in children {
            let child_path = top_mount.join(&child_rel).to_string_lossy().to_string();
            let _ = ctx.run("btrfs", &["subvolume", "delete", &child_path], None, false);
        }
    }

    let cs = sub_root.to_string_lossy().to_string();
    ctx.run("btrfs", &["subvolume", "delete", &cs], None, true)?;
    Ok(())
}

pub(super) fn format_and_mount_root(
    ctx: &mut MountContext,
    root_dev: &str,
    fs_type: FilesystemType,
    cfg: &Value,
    swap_mode: SwapMode,
    format_root: bool,
    has_separate_home: bool,
) -> Result<Vec<(String, String)>> {
    if fs_type == FilesystemType::Ext4 {
        if format_root {
            ctx.run(
                "mkfs.ext4",
                &["-F", "-L", "ParchRoot", root_dev],
                None,
                true,
            )?;
        }
        let mp = ctx.target_root.clone();
        ctx.mount(root_dev, &mp, None)?;
        return Ok(Vec::new());
    }

    if format_root {
        ctx.run(
            "mkfs.btrfs",
            &["-f", "-L", "ParchRoot", root_dev],
            None,
            true,
        )?;
    }

    let mut subvols = configured_btrfs_subvolumes(cfg, swap_mode);
    if has_separate_home {
        subvols.retain(|(mp, _)| mp != "/home");
    }
    // Sort by subvolume path depth so parent subvolumes are created before nested children.
    subvols.sort_by_key(|(_, s)| s.trim_matches('/').split('/').count());
    let top_mount = Path::new("/tmp/parch-btrfs-top");
    ensure_clean_temp_mount(ctx, top_mount)?;
    let top_str = top_mount.to_string_lossy().to_string();
    ctx.run(
        "mount",
        &["-o", "subvolid=5", root_dev, &top_str],
        None,
        true,
    )?;
    for (_, sub) in &subvols {
        let sub_dir = top_mount.join(sub.trim_start_matches('/'));
        if ctx.dry_run || !sub_dir.exists() {
            if !ctx.dry_run {
                if let Some(parent) = sub_dir.parent() {
                    if let Err(e) = fs::create_dir_all(parent) {
                        let _ = ctx.run("umount", &[&top_str], None, false);
                        return Err(e.into());
                    }
                }
            }
            let sub_str = sub_dir.to_string_lossy().to_string();
            if let Err(e) = ctx.run("btrfs", &["subvolume", "create", &sub_str], None, true) {
                let _ = ctx.run("umount", &[&top_str], None, false);
                return Err(e);
            }
        }
    }
    let _ = ctx.run("umount", &[&top_str], None, false);

    // Mount in mountpoint depth order so parents are mounted before nested children.
    subvols.sort_by_key(|(mp, _)| {
        let t = mp.trim_matches('/');
        if t.is_empty() {
            0
        } else {
            t.split('/').count()
        }
    });
    let root_sub = subvols
        .iter()
        .find(|(mp, _)| mp == "/")
        .map(|(_, s)| s.as_str())
        .unwrap_or("/@");
    let opts_base = "noatime,compress=zstd:3,space_cache=v2";
    let root_opts = format!("{opts_base},subvol={}", root_sub.trim_start_matches('/'));
    let tr = ctx.target_root.clone();
    ctx.mount(root_dev, &tr, Some(&root_opts))?;

    for (mp, sub) in &subvols {
        if mp == "/" {
            continue;
        }
        let base = if mp == "/swap" { "noatime" } else { opts_base };
        let opts = format!("{base},subvol={}", sub.trim_start_matches('/'));
        let dst = ctx.target_root.join(mp.trim_start_matches('/'));
        ctx.mount(root_dev, &dst, Some(&opts))?;
    }

    Ok(subvols)
}

pub(super) fn setup_swapfile(
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
    swap_mode: SwapMode,
    swap_size_mib: u64,
    total_ram_bytes: u64,
) -> Result<()> {
    if !matches!(swap_mode, SwapMode::File | SwapMode::FileHibernate) {
        return Ok(());
    }

    let ram_mib = (total_ram_bytes / (1024 * 1024)).max(2048);
    let effective_mib = if swap_mode.is_hibernate() {
        swap_size_mib.max(ram_mib)
    } else {
        swap_size_mib
    };
    if effective_mib == 0 {
        return Ok(());
    }

    let (swapfile, target_rel) = if prepared.filesystem == FilesystemType::Btrfs {
        let dir = ctx.target_root.join("swap");
        if !ctx.dry_run {
            fs::create_dir_all(&dir)?;
        }
        (dir.join("swapfile"), "/swap/swapfile".to_string())
    } else {
        (ctx.target_root.join("swapfile"), "/swapfile".to_string())
    };
    let sf_str = swapfile.to_string_lossy().to_string();
    let sz_m = format!("{effective_mib}m");

    if prepared.filesystem == FilesystemType::Btrfs && which_exists("btrfs") {
        ctx.run(
            "btrfs",
            &[
                "filesystem",
                "mkswapfile",
                "--size",
                &sz_m,
                "--uuid",
                "clear",
                &sf_str,
            ],
            None,
            true,
        )?;
    } else {
        if prepared.filesystem == FilesystemType::Btrfs {
            let _ = ctx.run("truncate", &["-s", "0", &sf_str], None, false);
            let _ = ctx.run("chattr", &["+C", &sf_str], None, false);
        }
        let of_arg = format!("of={sf_str}");
        let count_arg = format!("count={effective_mib}");
        ctx.run(
            "dd",
            &["if=/dev/zero", &of_arg, "bs=1M", &count_arg, "status=none"],
            None,
            true,
        )?;
        ctx.run("chmod", &["600", &sf_str], None, true)?;
        ctx.run("mkswap", &[&sf_str], None, true)?;
    }

    let _ = ctx.run("swapon", &[&sf_str], None, false);
    ctx.track_swap(&sf_str);
    prepared.swapfile_path = target_rel;

    if swap_mode.is_hibernate() {
        let root_uuid = blkid_uuid(&prepared.root_partition, ctx.dry_run);
        if ctx.dry_run {
            prepared.resume_uuid = root_uuid;
            prepared.resume_offset = "0".to_string();
        } else if prepared.filesystem == FilesystemType::Btrfs {
            let out = ctx.run(
                "btrfs",
                &["inspect-internal", "map-swapfile", "-r", &sf_str],
                None,
                false,
            )?;
            let off = out.stdout.trim();
            if out.code == 0 && !off.is_empty() && off.chars().all(|c| c.is_ascii_digit()) {
                prepared.resume_uuid = root_uuid;
                prepared.resume_offset = off.to_string();
            }
        } else {
            let out = ctx.run("filefrag", &["-v", &sf_str], None, false)?;
            for line in out.stdout.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 && cols[0].starts_with("0:") {
                    let off = cols[3].trim_end_matches('.');
                    if !off.is_empty() && off.chars().all(|c| c.is_ascii_digit()) {
                        prepared.resume_uuid = root_uuid;
                        prepared.resume_offset = off.to_string();
                    }
                    break;
                }
            }
        }
    }

    Ok(())
}
