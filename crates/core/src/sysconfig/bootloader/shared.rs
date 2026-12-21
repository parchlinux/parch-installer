use eyre::Result;
use toml::Value;

use super::super::{chroot_run, chroot_run_with_retry, ensure_target_pacman_keyring};
use crate::config::{get_str_list, get_u64};
use crate::disk::MountContext;
use crate::model::{InstallRequest, SystemProbe};

pub(in crate::sysconfig) fn is_target_package_installed(ctx: &MountContext, pkg: &str) -> bool {
    chroot_run(ctx, &["pacman", "-Qq", pkg], None, false)
        .map(|o| o.code == 0)
        .unwrap_or(false)
}

pub(super) fn ensure_online_bootloader_packages(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
    required: &[&str],
    optional: &[&str],
    label: &str,
) -> Result<()> {
    if ctx.dry_run || !request.parch.online_mode || !probe.internet_connected {
        return Ok(());
    }

    let missing_req: Vec<&str> = required
        .iter()
        .copied()
        .filter(|pkg| !is_target_package_installed(ctx, pkg))
        .collect();
    let missing_opt: Vec<&str> = optional
        .iter()
        .copied()
        .filter(|pkg| !is_target_package_installed(ctx, pkg))
        .collect();

    if missing_req.is_empty() && missing_opt.is_empty() {
        return Ok(());
    }

    ensure_target_pacman_keyring(ctx)?;
    let retries = get_u64(cfg, "parch", "network_retries", 4).clamp(1, 10) as usize;
    if !request.parch.get_latest_packages {
        chroot_run_with_retry(ctx, &["pacman", "-Sy", "--noconfirm"], retries, true)?;
    }

    let mut to_install: Vec<&str> = missing_req;
    for pkg in missing_opt {
        let in_repo = chroot_run(ctx, &["pacman", "-Si", pkg], None, false)
            .map(|o| o.code == 0)
            .unwrap_or(false);
        if in_repo {
            to_install.push(pkg);
        }
    }

    if to_install.is_empty() {
        return Ok(());
    }

    ctx.log(&format!(
        "Installing missing {label} packages: {}",
        to_install.join(", ")
    ));
    let mut cmd = Vec::with_capacity(4 + to_install.len());
    cmd.extend(["pacman", "-S", "--noconfirm", "--needed"]);
    cmd.extend(to_install);
    chroot_run_with_retry(ctx, &cmd, retries, true)?;
    Ok(())
}

pub(super) fn remove_target_packages_if_installed(
    ctx: &MountContext,
    candidates: &[&str],
    reason: &str,
    cfg: &Value,
) {
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would remove unused {reason} packages if installed: {}",
            candidates.join(", ")
        ));
        return;
    }
    let installed: Vec<&str> = candidates
        .iter()
        .copied()
        .filter(|pkg| is_target_package_installed(ctx, pkg))
        .collect();
    if installed.is_empty() {
        return;
    }
    ctx.log(&format!(
        "Removing unused {reason} packages: {}",
        installed.join(", ")
    ));
    let mut args = Vec::with_capacity(3 + installed.len());
    args.extend(["pacman", "-R", "--noconfirm"]);
    args.extend(installed);
    if let Err(first_err) = chroot_run(ctx, &args, None, true) {
        // Older live ISOs had `grub`/`refind` as hard dependencies of `parch-installer`;
        // remove live-only packages first if they block dropping the unused bootloader.
        let live_blockers: Vec<String> = get_str_list(cfg, "packages", "remove")
            .into_iter()
            .filter(|p| !p.trim().is_empty() && is_target_package_installed(ctx, p))
            .collect();
        if !live_blockers.is_empty() {
            for pkg in &live_blockers {
                let _ = chroot_run(ctx, &["pacman", "-R", "--noconfirm", pkg], None, false);
            }
            let remaining: Vec<&str> = candidates
                .iter()
                .copied()
                .filter(|pkg| is_target_package_installed(ctx, pkg))
                .collect();
            if remaining.is_empty() {
                return;
            }
            let mut retry_args = Vec::with_capacity(3 + remaining.len());
            retry_args.extend(["pacman", "-R", "--noconfirm"]);
            retry_args.extend(remaining);
            if chroot_run(ctx, &retry_args, None, true).is_ok() {
                return;
            }
        }
        ctx.log(&format!(
            "Warning: failed to remove unused {reason} packages ({first_err}); continuing."
        ));
    }
}
