use eyre::Result;

use super::super::MountContext;
use super::{FilesystemBackend, FilesystemCapabilities};

pub(in crate::disk) fn resize(
    ctx: &MountContext,
    part_path: &str,
    new_size_mib: u64,
    grow: bool,
) -> Result<()> {
    if grow {
        ctx.run("ntfsresize", &["-f", part_path], None, true)?;
    } else {
        // ntfsresize treats bare integers as exact bytes (matching parted MiB, unlike -s NM decimal MB)
        let bytes = new_size_mib.saturating_sub(2).max(1) * 1024 * 1024;
        let sz = bytes.to_string();
        ctx.run("ntfsresize", &["-f", "-s", &sz, part_path], None, true)?;
    }
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "ntfs"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &[]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &["ntfs", "ntfs3"]
    }

    fn capabilities(&self) -> FilesystemCapabilities {
        FilesystemCapabilities {
            format: false,
            resize_grow: true,
            resize_shrink: true,
        }
    }

    fn format(&self, _ctx: &MountContext, _part_path: &str, _label: &str) -> Result<()> {
        // Preserve the historical format_partition fallback: NTFS formatting is a no-op.
        Ok(())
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
