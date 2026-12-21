use eyre::{bail, Result};
use toml::Value;

use super::super::filesystem::swap;
use super::super::{
    blkid_uuid, effective_swap_mib, ensure_not_live_media, format_and_mount_root, is_ssd, luks2,
    probe_disk_size_mib, raid_backend_ops, setup_lvm_layout, validate_lvm_vg_name, which_exists,
    wipe_and_partition_disk, MountContext, PreparedTarget,
};
use crate::model::{InstallRequest, RaidBackend, RaidLevel, SystemProbe};

pub(super) fn prepare_erase(
    ctx: &mut MountContext,
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    prepared: &mut PreparedTarget,
    efi_size_mib: u64,
) -> Result<()> {
    let plan = &request.storage;
    let target_uefi = request.parch.effective_target_uefi(probe);
    if plan.raid_enabled && plan.raid_backend == RaidBackend::Btrfs {
        return raid_backend_ops(plan.raid_backend).prepare(
            ctx,
            request,
            probe,
            cfg,
            prepared,
            efi_size_mib,
        );
    }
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
    let need_unencrypted_boot = target_uefi
        && ((request.parch.bootloader == crate::model::BootloaderBackend::Refind
            && (plan.encrypt || need_lvm || use_raid))
            || (plan.encrypt && plan.luks_use_tpm2));
    let boot_size_mib = need_unencrypted_boot.then_some(1024);

    if need_lvm {
        validate_lvm_vg_name(&plan.erase_vg_name)?;
    }
    if plan.encrypt && !plan.luks_use_tpm2 && plan.luks_passphrase.is_empty() {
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
        raid_backend_ops(plan.raid_backend).prepare(
            ctx,
            request,
            probe,
            cfg,
            prepared,
            efi_size_mib,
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

        let (efi_part, boot_part, swap_part, raw_root, phys_home_part) = wipe_and_partition_disk(
            ctx,
            &plan.target_disk,
            probe,
            target_uefi.then_some(efi_size_mib),
            boot_size_mib,
            physical_swap_mib,
            physical_root_for_home,
            ssd,
        )?;

        let mut root_dev = raw_root;
        if !boot_part.is_empty() {
            prepared.boot_partition = boot_part;
        }
        if !phys_home_part.is_empty() {
            prepared.home_partition = phys_home_part;
        }
        if plan.encrypt {
            let crypt_dev = luks2::format_and_open(
                ctx,
                prepared,
                root_dev,
                &plan.erase_vg_name,
                &plan.luks_passphrase,
                plan.luks_use_tpm2,
            )?;
            root_dev = crypt_dev;
        }

        if need_lvm {
            root_dev = setup_lvm_layout(
                ctx,
                prepared,
                &root_dev,
                &plan.erase_vg_name,
                want_swap_part,
                swap_part_mib,
                plan.swap_mode.is_hibernate(),
                want_sep_home,
                sep_root_mib,
            )?;
        } else if !swap_part.is_empty() {
            swap::format(ctx, &swap_part, "ParchSwap")?;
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
    Ok(())
}
