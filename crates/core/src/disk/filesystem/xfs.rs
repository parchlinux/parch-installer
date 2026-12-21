use eyre::{bail, Result};

use super::super::MountContext;
use super::{FilesystemBackend, FilesystemCapabilities};

pub(in crate::disk) fn format(ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
    let mut args = vec!["-f"];
    let lbl = label.chars().take(12).collect::<String>();
    if !lbl.is_empty() {
        args.push("-L");
        args.push(&lbl);
    }
    args.push(part_path);
    ctx.run("mkfs.xfs", &args, None, true)?;
    Ok(())
}

pub(in crate::disk) fn resize(part_path: &str, grow: bool) -> Result<()> {
    if !grow {
        bail!("Shrinking XFS filesystems is not supported ({part_path}).");
    }
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "xfs"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &["xfs"]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &["xfs"]
    }

    fn capabilities(&self) -> FilesystemCapabilities {
        FilesystemCapabilities {
            format: true,
            resize_grow: true,
            resize_shrink: false,
        }
    }

    fn format(&self, ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
        self::format(ctx, part_path, label)
    }

    fn resize(
        &self,
        _ctx: &MountContext,
        part_path: &str,
        _new_size_mib: u64,
        grow: bool,
    ) -> Result<()> {
        self::resize(part_path, grow)
    }
}
