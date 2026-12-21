use eyre::Result;
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

use super::super::{
    configured_btrfs_subvolumes, ensure_clean_temp_mount, which_exists, MountContext,
};
use super::{FilesystemBackend, FilesystemCapabilities};
use crate::model::SwapMode;

pub(in crate::disk) fn delete_btrfs_subvolume_recursive(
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

pub(in crate::disk) fn format(ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
    let mut args = vec!["-f"];
    let lbl = label.chars().take(255).collect::<String>();
    if !lbl.is_empty() {
        args.push("-L");
        args.push(&lbl);
    }
    args.push(part_path);
    ctx.run("mkfs.btrfs", &args, None, true)?;
    Ok(())
}

pub(in crate::disk) fn format_and_mount_root(
    ctx: &mut MountContext,
    root_dev: &str,
    cfg: &Value,
    swap_mode: SwapMode,
    format_root: bool,
    has_separate_home: bool,
) -> Result<Vec<(String, String)>> {
    if format_root {
        format(ctx, root_dev, "ParchRoot")?;
    }
    mount_root(ctx, root_dev, cfg, swap_mode, has_separate_home)
}

pub(in crate::disk) fn mount_root(
    ctx: &mut MountContext,
    root_dev: &str,
    cfg: &Value,
    swap_mode: SwapMode,
    has_separate_home: bool,
) -> Result<Vec<(String, String)>> {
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

pub(in crate::disk) fn resize(
    ctx: &MountContext,
    part_path: &str,
    new_size_mib: u64,
    grow: bool,
) -> Result<()> {
    let mnt = Path::new("/tmp/parch-btrfs-resize");
    ensure_clean_temp_mount(ctx, mnt)?;
    let mnt_s = mnt.to_string_lossy().to_string();
    ctx.run(
        "mount",
        &["-o", "subvolid=5", part_path, &mnt_s],
        None,
        true,
    )?;
    let target_sz = if grow {
        "max".to_string()
    } else {
        let target_mib = new_size_mib.saturating_sub(2).max(1);
        format!("{target_mib}m")
    };
    let res = ctx.run(
        "btrfs",
        &["filesystem", "resize", &target_sz, &mnt_s],
        None,
        true,
    );
    let _ = ctx.run("umount", &[&mnt_s], None, false);
    res?;
    Ok(())
}

pub(in crate::disk) fn swapfile_target(ctx: &MountContext) -> Result<(PathBuf, String)> {
    let dir = ctx.target_root.join("swap");
    if !ctx.dry_run {
        fs::create_dir_all(&dir)?;
    }
    Ok((dir.join("swapfile"), "/swap/swapfile".to_string()))
}

pub(in crate::disk) fn create_swapfile(
    ctx: &MountContext,
    swapfile: &str,
    effective_mib: u64,
    size_arg: &str,
) -> Result<()> {
    if which_exists("btrfs") {
        ctx.run(
            "btrfs",
            &[
                "filesystem",
                "mkswapfile",
                "--size",
                size_arg,
                "--uuid",
                "clear",
                swapfile,
            ],
            None,
            true,
        )?;
    } else {
        let _ = ctx.run("truncate", &["-s", "0", swapfile], None, false);
        let _ = ctx.run("chattr", &["+C", swapfile], None, false);
        super::swap::write_plain_swapfile(ctx, swapfile, effective_mib)?;
    }
    Ok(())
}

pub(in crate::disk) fn hibernate_resume_offset(
    ctx: &MountContext,
    swapfile: &str,
) -> Result<Option<String>> {
    let out = ctx.run(
        "btrfs",
        &["inspect-internal", "map-swapfile", "-r", swapfile],
        None,
        false,
    )?;
    let off = out.stdout.trim();
    if out.code == 0 && !off.is_empty() && off.chars().all(|c| c.is_ascii_digit()) {
        Ok(Some(off.to_string()))
    } else {
        Ok(None)
    }
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "btrfs"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &["btrfs"]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &["btrfs"]
    }

    fn capabilities(&self) -> FilesystemCapabilities {
        FilesystemCapabilities {
            format: true,
            resize_grow: true,
            resize_shrink: true,
        }
    }

    fn format(&self, ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
        self::format(ctx, part_path, label)
    }

    fn resize(
        &self,
        ctx: &MountContext,
        part_path: &str,
        new_size_mib: u64,
        grow: bool,
    ) -> Result<()> {
        self::resize(ctx, part_path, new_size_mib, grow)
    }
}
