pub(super) mod btrfs;
pub(super) mod ext4;
pub(super) mod fat32;
pub(super) mod ntfs;
pub(super) mod swap;
pub(super) mod xfs;

use eyre::{bail, Result};
use toml::Value;

use super::MountContext;
use crate::model::{FilesystemType, SwapMode};

pub(super) use btrfs::delete_btrfs_subvolume_recursive;
pub(super) use swap::setup_swapfile;

/// Capabilities exposed by a partition filesystem formatter/resizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilesystemCapabilities {
    pub format: bool,
    pub resize_grow: bool,
    pub resize_shrink: bool,
}

/// Shared contract for partition-level format and resize dispatch.
///
/// Root filesystem formatting/mounting stays on the small `FilesystemType` enum
/// because only Btrfs and ext4 support it and their mount contracts differ.
pub trait FilesystemBackend: Sync {
    fn id(&self) -> &'static str;
    fn format_aliases(&self) -> &'static [&'static str];
    fn resize_aliases(&self) -> &'static [&'static str];
    fn capabilities(&self) -> FilesystemCapabilities;
    fn format(&self, ctx: &MountContext, part_path: &str, label: &str) -> Result<()>;
    fn resize(
        &self,
        ctx: &MountContext,
        part_path: &str,
        new_size_mib: u64,
        grow: bool,
    ) -> Result<()>;
}

fn backends() -> [&'static dyn FilesystemBackend; 6] {
    [
        &btrfs::BACKEND,
        &ext4::BACKEND,
        &fat32::BACKEND,
        &xfs::BACKEND,
        &ntfs::BACKEND,
        &swap::BACKEND,
    ]
}

/// Looks up a filesystem backend by canonical id or any supported alias.
pub fn filesystem_backend(name: &str) -> Option<&'static dyn FilesystemBackend> {
    let key = name.trim().to_lowercase();
    backends().into_iter().find(|backend| {
        backend.id() == key
            || backend.format_aliases().contains(&key.as_str())
            || backend.resize_aliases().contains(&key.as_str())
    })
}

fn backend_for_format(key: &str) -> Option<&'static dyn FilesystemBackend> {
    backends()
        .into_iter()
        .find(|backend| backend.format_aliases().contains(&key))
}

fn backend_for_resize(key: &str) -> Option<&'static dyn FilesystemBackend> {
    backends()
        .into_iter()
        .find(|backend| backend.resize_aliases().contains(&key))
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
    match fs_type {
        FilesystemType::Ext4 => ext4::format_and_mount_root(ctx, root_dev, format_root),
        FilesystemType::Btrfs => btrfs::format_and_mount_root(
            ctx,
            root_dev,
            cfg,
            swap_mode,
            format_root,
            has_separate_home,
        ),
    }
}

pub(super) fn format_partition(
    ctx: &MountContext,
    part_path: &str,
    fs: &str,
    label: &str,
) -> Result<()> {
    let fs_l = fs.to_lowercase();
    match backend_for_format(fs_l.trim()) {
        Some(backend) => backend.format(ctx, part_path, label),
        None => Ok(()),
    }
}

pub(super) fn resize_filesystem(
    ctx: &MountContext,
    part_path: &str,
    fs: &str,
    new_size_mib: u64,
    grow: bool,
) -> Result<()> {
    let fs_l = fs.to_lowercase();
    let key = fs_l.trim();
    match backend_for_resize(key) {
        Some(backend) => backend.resize(ctx, part_path, new_size_mib, grow),
        None if !grow => {
            bail!(
                "Shrinking '{key}' filesystem is not supported ({part_path}); refusing to truncate partition."
            )
        }
        None => Ok(()),
    }
}
