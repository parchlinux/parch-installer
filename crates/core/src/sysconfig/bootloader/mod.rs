mod detect;
mod grub;
mod mkinitcpio;
mod plymouth;
mod refind;
mod shared;
mod sync;

use eyre::Result;
use toml::Value;

use super::NvidiaMeta;
use crate::config::{get_str, get_u64};
use crate::disk::{blkid_uuid, MountContext, PreparedTarget};
use crate::model::{BootloaderBackend, InstallRequest, SystemProbe};

#[cfg(test)]
pub(super) use detect::{
    has_other_efi_bootloader, os_prober_output_has_other_os, resolve_grub_timeout,
    resolve_refind_timeout,
};
#[cfg(test)]
pub(super) use grub::render_grub_default_config;
#[cfg(test)]
pub(super) use mkinitcpio::{render_mkinitcpio_conf, render_mkinitcpio_conf_with_btrfs};
#[cfg(test)]
pub(super) use plymouth::{
    configure_target_plymouth, configured_plymouth_packages, resolve_target_plymouth_theme,
};
pub use refind::deploy_refind_etc_config_and_themes;
pub(super) use shared::is_target_package_installed;

pub fn configure_mkinitcpio_and_bootloader(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cfg: &Value,
    nvidia_meta: &NvidiaMeta,
    ctx: &MountContext,
) -> Result<()> {
    let plymouth_active =
        mkinitcpio::configure_mkinitcpio(request, probe, prepared, cfg, nvidia_meta, ctx)?;

    let mut cmdline = vec!["quiet".to_string(), "loglevel=3".to_string()];
    if plymouth_active {
        cmdline.push("splash".to_string());
    }
    if !prepared.luks_backing_partition.is_empty() {
        let luks_uuid = blkid_uuid(&prepared.luks_backing_partition, ctx.dry_run);
        if !luks_uuid.is_empty() {
            if prepared.luks_use_tpm2 {
                cmdline.push(format!(
                    "rd.luks.name={luks_uuid}={}",
                    prepared.luks_mapper_name
                ));
                cmdline.push(format!("rd.luks.options={luks_uuid}=tpm2-device=auto"));
            } else {
                cmdline.push(format!(
                    "cryptdevice=UUID={luks_uuid}:{}",
                    prepared.luks_mapper_name
                ));
            }
        }
    }
    if !prepared.resume_uuid.is_empty() {
        cmdline.push(format!("resume=UUID={}", prepared.resume_uuid));
        if !prepared.resume_offset.is_empty() {
            cmdline.push(format!("resume_offset={}", prepared.resume_offset));
        }
    }
    cmdline.extend(nvidia_meta.kernel_params.clone());

    let timeout_s = get_u64(cfg, "bootloader", "timeout_seconds", 5);
    let grub_id = get_str(cfg, "bootloader", "grub_id", "Parch");

    match request.parch.bootloader {
        BootloaderBackend::Refind if probe.is_uefi => {
            refind::install_refind(
                request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
            )?;
        }
        BootloaderBackend::Refind => {
            ctx.log("rEFInd requires UEFI; using GRUB on Legacy BIOS.");
            grub::install_grub(
                request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
            )?;
        }
        BootloaderBackend::Grub => {
            grub::install_grub(
                request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
            )?;
        }
    }

    Ok(())
}
