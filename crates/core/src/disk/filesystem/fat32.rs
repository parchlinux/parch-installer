use eyre::{bail, Result};

use super::super::{which_exists, MountContext};
use super::{FilesystemBackend, FilesystemCapabilities};

pub(in crate::disk) fn format(ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
    let mut args = vec!["-F32"];
    let lbl = label.chars().take(11).collect::<String>();
    if !lbl.is_empty() {
        args.push("-n");
        args.push(&lbl);
    }
    args.push(part_path);
    ctx.run("mkfs.fat", &args, None, true)?;
    Ok(())
}

pub(in crate::disk) fn resize(
    ctx: &MountContext,
    part_path: &str,
    new_size_mib: u64,
) -> Result<()> {
    if which_exists("fatresize") {
        let sz = format!("{new_size_mib}MiB");
        ctx.run("fatresize", &["-s", &sz, part_path], None, true)?;
    } else if !ctx.dry_run {
        bail!("Cannot resize FAT32 partition {part_path}: 'fatresize' tool is not installed.");
    } else {
        ctx.log(&format!(
            "[dry-run] Would run fatresize on {part_path} ({new_size_mib}MiB)"
        ));
    }
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "fat32"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &["fat32", "vfat"]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &["fat32", "vfat"]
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
        let _ = grow;
        self::resize(ctx, part_path, new_size_mib)
    }
}
