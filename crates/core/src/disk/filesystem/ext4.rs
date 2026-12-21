use eyre::{bail, Result};

use super::super::MountContext;
use super::{FilesystemBackend, FilesystemCapabilities};

pub(in crate::disk) fn format(ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
    let mut args = vec!["-F"];
    let lbl = label.chars().take(16).collect::<String>();
    if !lbl.is_empty() {
        args.push("-L");
        args.push(&lbl);
    }
    args.push(part_path);
    ctx.run("mkfs.ext4", &args, None, true)?;
    Ok(())
}

pub(in crate::disk) fn format_and_mount_root(
    ctx: &mut MountContext,
    root_dev: &str,
    format_root: bool,
) -> Result<Vec<(String, String)>> {
    if format_root {
        format(ctx, root_dev, "ParchRoot")?;
    }
    let mp = ctx.target_root.clone();
    ctx.mount(root_dev, &mp, None)?;
    Ok(Vec::new())
}

pub(in crate::disk) fn resize(
    ctx: &MountContext,
    part_path: &str,
    new_size_mib: u64,
    grow: bool,
) -> Result<()> {
    if !ctx.dry_run {
        let fsck = ctx.run("e2fsck", &["-fy", part_path], None, false)?;
        if fsck.code >= 4 {
            bail!(
                "e2fsck reported uncorrected errors (exit code {}) on {part_path}; aborting resize.",
                fsck.code
            );
        }
    }
    if grow {
        ctx.run("resize2fs", &[part_path], None, true)?;
    } else {
        let target_mib = new_size_mib.saturating_sub(2).max(1);
        let sz = format!("{target_mib}M");
        ctx.run("resize2fs", &[part_path, &sz], None, true)?;
    }
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "ext4"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &["ext4"]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &["ext4", "ext3", "ext2"]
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
