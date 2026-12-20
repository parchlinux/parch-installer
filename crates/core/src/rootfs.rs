use eyre::{bail, Result};
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

use crate::config::{get_str, get_str_list};
use crate::disk::MountContext;

fn locate_rootfs_source(cfg: &Value) -> Option<PathBuf> {
    for raw in get_str_list(cfg, "source", "rootfs_candidates") {
        let p = PathBuf::from(&raw);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn which_exists(bin: &str) -> bool {
    if let Ok(paths) = std::env::var("PATH") {
        for dir in paths.split(':') {
            if Path::new(dir).join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn extract_rootfs(cfg: &Value, ctx: &MountContext) -> Result<()> {
    let Some(src) = locate_rootfs_source(cfg) else {
        if ctx.dry_run {
            ctx.log("[dry-run] Would unpack archiso rootfs onto target root");
            return Ok(());
        }
        bail!("Could not locate live archiso rootfs source on this system.");
    };

    ctx.log(&format!("Using rootfs source: {}", src.display()));
    let target = ctx.target_root.to_string_lossy().to_string();

    if src.is_dir() {
        let src_slash = format!("{}/", src.display());
        let dst_slash = format!("{target}/");
        ctx.run(
            "rsync",
            &[
                "-aHAX",
                "--info=progress2",
                "--exclude=/dev/*",
                "--exclude=/proc/*",
                "--exclude=/sys/*",
                "--exclude=/tmp/*",
                "--exclude=/run/*",
                "--exclude=/mnt/*",
                "--exclude=/media/*",
                "--exclude=/lost+found",
                &src_slash,
                &dst_slash,
            ],
            None,
            true,
        )?;
        return Ok(());
    }

    if src.extension().and_then(|s| s.to_str()) == Some("sfs") && which_exists("unsquashfs") {
        let src_s = src.to_string_lossy().to_string();
        ctx.run("unsquashfs", &["-f", "-d", &target, &src_s], None, true)?;
        return Ok(());
    }

    let stage = Path::new("/tmp/parch-rootfs-mount");
    let stage_s = stage.to_string_lossy().to_string();
    if !ctx.dry_run {
        let _ = ctx.run("umount", &[&stage_s], None, false);
        fs::create_dir_all(stage)?;
    }
    let src_s = src.to_string_lossy().to_string();
    ctx.run("mount", &["-o", "ro,loop", &src_s, &stage_s], None, true)?;

    let src_slash = format!("{stage_s}/");
    let dst_slash = format!("{target}/");
    let res = ctx.run(
        "rsync",
        &[
            "-aHAX",
            "--exclude=/dev/*",
            "--exclude=/proc/*",
            "--exclude=/sys/*",
            "--exclude=/tmp/*",
            "--exclude=/run/*",
            "--exclude=/mnt/*",
            "--exclude=/media/*",
            "--exclude=/lost+found",
            &src_slash,
            &dst_slash,
        ],
        None,
        true,
    );
    let _ = ctx.run("umount", &[&stage_s], None, false);
    res?;
    Ok(())
}

pub fn copy_kernel_images(cfg: &Value, ctx: &MountContext) -> Result<()> {
    let bootmnt = Path::new(get_str(
        cfg,
        "source",
        "bootmnt_dir",
        "/run/archiso/bootmnt",
    ));
    let target_boot = ctx.target_root.join("boot");
    if !ctx.dry_run {
        fs::create_dir_all(&target_boot)?;
    }

    let mut copied = false;
    for rel in get_str_list(cfg, "source", "kernel_rel_paths") {
        let cand = bootmnt.join(&rel);
        if cand.is_file() {
            if let Some(fname) = cand.file_name() {
                let dst = target_boot.join(fname);
                ctx.log(&format!(
                    "Copying kernel {} -> {}",
                    cand.display(),
                    dst.display()
                ));
                if !ctx.dry_run {
                    fs::copy(&cand, &dst)?;
                }
                copied = true;
            }
        }
    }

    if copied {
        return Ok(());
    }

    if let Ok(rd) = fs::read_dir("/boot") {
        let mut items: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        items.sort();
        for p in items {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with("vmlinuz-") && p.is_file() {
                let dst = target_boot.join(name);
                ctx.log(&format!(
                    "Copying live kernel {} -> {}",
                    p.display(),
                    dst.display()
                ));
                if !ctx.dry_run {
                    fs::copy(&p, &dst)?;
                }
                copied = true;
            }
        }
    }

    if !copied {
        if let Ok(rd) = fs::read_dir("/usr/lib/modules") {
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let vmlinuz = entry.path().join("vmlinuz");
                if vmlinuz.is_file() {
                    let pkgbase = fs::read_to_string(entry.path().join("pkgbase"))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "linux".to_string());
                    let dst = target_boot.join(format!("vmlinuz-{pkgbase}"));
                    ctx.log(&format!(
                        "Copying module kernel {} -> {}",
                        vmlinuz.display(),
                        dst.display()
                    ));
                    if !ctx.dry_run {
                        fs::copy(&vmlinuz, &dst)?;
                    }
                    copied = true;
                }
            }
        }
    }

    if !copied && ctx.dry_run {
        ctx.log("[dry-run] Would copy vmlinuz kernel image into /boot");
    }
    Ok(())
}
