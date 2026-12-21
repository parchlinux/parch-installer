use eyre::Result;

use super::super::{blkid_uuid, MountContext, PreparedTarget};
use super::{FilesystemBackend, FilesystemCapabilities};
use crate::model::{FilesystemType, SwapMode};

pub(in crate::disk) fn format(ctx: &MountContext, part_path: &str, label: &str) -> Result<()> {
    let mut args = Vec::new();
    let lbl = label.chars().take(15).collect::<String>();
    if !lbl.is_empty() {
        args.push("-L");
        args.push(&lbl);
    }
    args.push(part_path);
    ctx.run("mkswap", &args, None, true)?;
    Ok(())
}

pub(super) fn write_plain_swapfile(
    ctx: &MountContext,
    swapfile: &str,
    effective_mib: u64,
) -> Result<()> {
    let of_arg = format!("of={swapfile}");
    let count_arg = format!("count={effective_mib}");
    ctx.run(
        "dd",
        &["if=/dev/zero", &of_arg, "bs=1M", &count_arg, "status=none"],
        None,
        true,
    )?;
    ctx.run("chmod", &["600", swapfile], None, true)?;
    ctx.run("mkswap", &[swapfile], None, true)?;
    Ok(())
}

pub(in crate::disk) fn setup_swapfile(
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
        super::btrfs::swapfile_target(ctx)?
    } else {
        (ctx.target_root.join("swapfile"), "/swapfile".to_string())
    };
    let sf_str = swapfile.to_string_lossy().to_string();
    let sz_m = format!("{effective_mib}m");

    if prepared.filesystem == FilesystemType::Btrfs {
        super::btrfs::create_swapfile(ctx, &sf_str, effective_mib, &sz_m)?;
    } else {
        write_plain_swapfile(ctx, &sf_str, effective_mib)?;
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
            if let Some(offset) = super::btrfs::hibernate_resume_offset(ctx, &sf_str)? {
                prepared.resume_uuid = root_uuid;
                prepared.resume_offset = offset;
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

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl FilesystemBackend for Backend {
    fn id(&self) -> &'static str {
        "swap"
    }

    fn format_aliases(&self) -> &'static [&'static str] {
        &["swap", "linux-swap"]
    }

    fn resize_aliases(&self) -> &'static [&'static str] {
        &[]
    }

    fn capabilities(&self) -> FilesystemCapabilities {
        FilesystemCapabilities {
            format: true,
            resize_grow: false,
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
        if grow {
            Ok(())
        } else {
            eyre::bail!(
                "Shrinking 'swap' filesystem is not supported ({part_path}); refusing to truncate partition."
            )
        }
    }
}
