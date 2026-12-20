use eyre::Result;
use std::fs;
use toml::Value;

use super::{chroot_run, chroot_run_with_retry, ensure_target_pacman_keyring, write_target_file};
use crate::config::{get_bool, get_str, get_str_list, get_u64};
use crate::disk::MountContext;
use crate::model::{InstallRequest, NvidiaSupport, SystemProbe};

#[derive(Debug, Default)]
pub struct NvidiaMeta {
    pub installed_open: bool,
    pub kernel_params: Vec<String>,
    pub mkinitcpio_modules: Vec<String>,
}

fn detect_target_kernel_packages(ctx: &MountContext) -> Vec<String> {
    let mut kernels = Vec::new();
    let modules_dir = ctx.target_root.join("usr/lib/modules");
    if let Ok(rd) = fs::read_dir(&modules_dir) {
        for entry in rd.flatten() {
            if let Ok(raw) = fs::read_to_string(entry.path().join("pkgbase")) {
                let name = raw.trim().to_string();
                if !name.is_empty() && !kernels.contains(&name) {
                    kernels.push(name);
                }
            }
        }
    }
    kernels.sort();
    if kernels.is_empty() {
        kernels.push("linux".to_string());
    }
    kernels
}

pub(super) fn resolve_nvidia_driver_packages_for_kernels(
    base_pkgs: &[String],
    multilib_ok: bool,
    kernel_pkgs: &[String],
) -> Vec<String> {
    let mut resolved = Vec::new();
    let mut push_unique = |pkg: &str| {
        if !pkg.is_empty() && !resolved.iter().any(|p| p == pkg) {
            resolved.push(pkg.to_string());
        }
    };

    let effective_kernels: Vec<String> = if kernel_pkgs.is_empty() {
        vec!["linux".to_string()]
    } else {
        kernel_pkgs.to_vec()
    };

    let is_stock_linux_only =
        effective_kernels.len() == 1 && effective_kernels[0].as_str() == "linux";
    let is_lts_only = effective_kernels.len() == 1 && effective_kernels[0].as_str() == "linux-lts";

    let mut has_nvidia_open = false;
    for raw in base_pkgs {
        if !multilib_ok && raw.starts_with("lib32-") {
            continue;
        }
        if raw == "nvidia-open" {
            has_nvidia_open = true;
            if is_stock_linux_only {
                push_unique("nvidia-open");
            } else if is_lts_only {
                push_unique("nvidia-open-lts");
            } else {
                push_unique("nvidia-open-dkms");
            }
        } else {
            push_unique(raw);
        }
    }

    // Keep installed kernel package(s) in sync with `nvidia-open*` so `pacman -Sy` + `pacman -S`
    // when `get_latest_packages = false` never leaves an older ISO kernel with a newer module,
    // and ensure `<kernel>-headers` are present when DKMS builds `nvidia-open-dkms`.
    if has_nvidia_open {
        let needs_dkms = !is_stock_linux_only && !is_lts_only;
        for k in &effective_kernels {
            push_unique(k);
            if needs_dkms {
                push_unique(&format!("{k}-headers"));
            }
        }
    }

    resolved
}

#[cfg(test)]
pub(super) fn resolve_nvidia_driver_packages(
    base_pkgs: &[String],
    multilib_ok: bool,
) -> Vec<String> {
    resolve_nvidia_driver_packages_for_kernels(base_pkgs, multilib_ok, &["linux".to_string()])
}

pub fn configure_nvidia(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<NvidiaMeta> {
    let source_policy = get_str(cfg, "nvidia", "source", "auto").to_lowercase();
    let mut meta = NvidiaMeta::default();

    if source_policy == "none" || probe.nvidia_support == NvidiaSupport::None {
        ctx.log("No NVIDIA GPU detected (or NVIDIA handling disabled); skipping NVIDIA driver.");
        return Ok(meta);
    }

    if source_policy == "nouveau" || probe.nvidia_support == NvidiaSupport::LegacyDropped {
        ctx.log(
            "Pre-Turing / dropped-support NVIDIA GPU (or nouveau policy): using in-kernel nouveau driver.",
        );
        return Ok(meta);
    }

    // Turing+ GPUs: install nvidia-open strictly when Online Mode is active & internet connected.
    if !(request.parch.online_mode && probe.internet_connected) {
        ctx.log("Offline or Online Mode disabled: skipping online nvidia-open install; using in-kernel nouveau.");
        return Ok(meta);
    }

    let mut base_pkgs = get_str_list(cfg, "nvidia", "open_packages");
    if base_pkgs.is_empty() {
        base_pkgs = vec!["nvidia-open".into(), "nvidia-utils".into()];
    }
    if probe.has_hybrid_gpu {
        for p in get_str_list(cfg, "nvidia", "prime_packages") {
            if !base_pkgs.contains(&p) {
                base_pkgs.push(p);
            }
        }
    }

    ensure_target_pacman_keyring(ctx)?;
    let retries = get_u64(cfg, "parch", "network_retries", 4).clamp(1, 10) as usize;
    if !request.parch.get_latest_packages {
        let sync_res =
            chroot_run_with_retry(ctx, &["pacman", "-Sy", "--noconfirm"], retries, false)?;
        if sync_res.code != 0 && !ctx.dry_run {
            ctx.log("Failed to synchronize repositories for NVIDIA install; falling back safely to nouveau.");
            return Ok(meta);
        }
    }

    let multilib_ok = if ctx.dry_run || !base_pkgs.iter().any(|p| p.starts_with("lib32-")) {
        true
    } else {
        let ok = chroot_run(ctx, &["pacman", "-Si", "lib32-nvidia-utils"], None, false)
            .map(|o| o.code == 0)
            .unwrap_or(false);
        if !ok {
            ctx.log(
                "Skipping lib32-* NVIDIA packages because [multilib] repository is not enabled.",
            );
        }
        ok
    };

    let target_kernels = detect_target_kernel_packages(ctx);
    let install_pkgs =
        resolve_nvidia_driver_packages_for_kernels(&base_pkgs, multilib_ok, &target_kernels);

    ctx.log(&format!(
        "Online Mode active + Turing+ NVIDIA GPU detected: installing {}",
        install_pkgs.join(" ")
    ));
    let mut cmd = vec!["pacman", "-S", "--noconfirm", "--needed"];
    let refs: Vec<&str> = install_pkgs.iter().map(String::as_str).collect();
    cmd.extend(refs);

    let res = chroot_run_with_retry(ctx, &cmd, retries, false)?;
    if res.code != 0 && !ctx.dry_run {
        let mut recovered = false;
        if install_pkgs.iter().any(|p| p.starts_with("lib32-")) {
            let core_pkgs: Vec<String> = install_pkgs
                .iter()
                .filter(|p| !p.starts_with("lib32-"))
                .cloned()
                .collect();
            if !core_pkgs.is_empty() {
                ctx.log(&format!(
                    "NVIDIA install with lib32-* failed; retrying core packages: {}",
                    core_pkgs.join(" ")
                ));
                let mut retry_cmd = vec!["pacman", "-S", "--noconfirm", "--needed"];
                let retry_refs: Vec<&str> = core_pkgs.iter().map(String::as_str).collect();
                retry_cmd.extend(retry_refs);
                recovered = chroot_run_with_retry(ctx, &retry_cmd, retries, false)
                    .map(|o| o.code == 0)
                    .unwrap_or(false);
            }
        }
        if !recovered {
            ctx.log(
                "nvidia-open installation failed online; falling back safely to in-kernel nouveau.",
            );
            return Ok(meta);
        }
    }

    write_target_file(
        ctx,
        "etc/modprobe.d/nvidia-power.conf",
        "options nvidia NVreg_PreserveVideoMemoryAllocations=1 NVreg_TemporaryFilePath=/var/tmp\n",
        None,
    )?;
    write_target_file(
        ctx,
        "etc/modprobe.d/nvidia-drm.conf",
        "options nvidia_drm modeset=1 fbdev=1\n",
        None,
    )?;

    if get_bool(cfg, "nvidia", "enable_power_services", true) {
        for svc in [
            "nvidia-suspend.service",
            "nvidia-hibernate.service",
            "nvidia-resume.service",
        ] {
            let _ = chroot_run(ctx, &["systemctl", "enable", svc], None, false);
        }
    }

    meta.installed_open = true;
    meta.kernel_params = get_str_list(cfg, "nvidia", "kernel_params");
    meta.mkinitcpio_modules = get_str_list(cfg, "nvidia", "mkinitcpio_modules");
    Ok(meta)
}
