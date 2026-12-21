use eyre::Result;
use std::fs;
use std::path::Path;
use toml::Value;

use super::super::{
    chroot_run, chroot_run_with_retry, ensure_target_pacman_keyring, write_target_file,
};
use crate::config::{get_bool, get_str, get_str_list, get_u64};
use crate::disk::MountContext;
use crate::model::{InstallRequest, SystemProbe};

pub(in crate::sysconfig) fn configured_plymouth_packages(cfg: &Value) -> Vec<String> {
    let mut pkgs = get_str_list(cfg, "parch", "plymouth_packages");
    let single = get_str(cfg, "parch", "plymouth_package", "").trim();
    if !single.is_empty() && !pkgs.iter().any(|p| p == single) {
        pkgs.push(single.to_string());
    }
    if pkgs.is_empty() {
        pkgs = vec!["plymouth".into(), "parch-plymouth-waves".into()];
    }
    pkgs
}

pub(in crate::sysconfig) fn resolve_target_plymouth_theme(
    cfg: &Value,
    themes_dir: &Path,
    pkgs: &[String],
) -> Option<String> {
    let configured = get_str(cfg, "parch", "plymouth_theme", "parch-waves").trim();
    if !configured.is_empty() && themes_dir.join(configured).is_dir() {
        return Some(configured.to_string());
    }
    for pkg in pkgs {
        if let Some(short) = pkg.strip_prefix("parch-plymouth-") {
            for cand in [format!("parch-{short}"), short.to_string()] {
                if themes_dir.join(&cand).is_dir() {
                    return Some(cand);
                }
            }
        }
    }
    if themes_dir.join("parch-waves").is_dir() {
        return Some("parch-waves".to_string());
    }
    None
}

pub(in crate::sysconfig) fn configure_target_plymouth(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<bool> {
    if !get_bool(cfg, "parch", "plymouth_enabled", true) {
        return Ok(false);
    }

    let pkgs = configured_plymouth_packages(cfg);
    let themes_dir = ctx.target_root.join("usr/share/plymouth/themes");
    let plymouth_bin = ctx.target_root.join("usr/bin/plymouth");
    let preinstalled = plymouth_bin.exists();

    let need_pkg_install = !ctx.dry_run
        && (!plymouth_bin.exists()
            || resolve_target_plymouth_theme(cfg, &themes_dir, &pkgs).is_none());
    if need_pkg_install && request.parch.online_mode && probe.internet_connected && !pkgs.is_empty()
    {
        ctx.log(&format!("Installing Plymouth packages: {}", pkgs.join(" ")));
        ensure_target_pacman_keyring(ctx)?;
        let retries = get_u64(cfg, "parch", "network_retries", 4).clamp(1, 10) as usize;
        if !request.parch.get_latest_packages {
            let _ = chroot_run_with_retry(ctx, &["pacman", "-Sy", "--noconfirm"], retries, false);
        }
        let mut cmd = vec!["pacman", "-S", "--noconfirm", "--needed"];
        let refs: Vec<&str> = pkgs.iter().map(String::as_str).collect();
        cmd.extend(refs);
        let _ = chroot_run_with_retry(ctx, &cmd, retries, false);
    }

    let has_plymouth = preinstalled || ctx.target_root.join("usr/bin/plymouth").exists();
    if !has_plymouth {
        return Ok(false);
    }

    let chosen_theme = resolve_target_plymouth_theme(cfg, &themes_dir, &pkgs);
    if let Some(ref theme) = chosen_theme {
        ctx.log(&format!("Enabling Plymouth splash theme '{theme}'..."));
        let conf_rel = "etc/plymouth/plymouthd.conf";
        let conf_path = ctx.target_root.join(conf_rel);
        let rendered = if conf_path.is_file() {
            let existing = fs::read_to_string(&conf_path).unwrap_or_default();
            let mut out = Vec::new();
            let mut in_daemon = false;
            let mut saw_daemon = false;
            let mut replaced_theme = false;
            for line in existing.lines() {
                let tr = line.trim();
                if tr.starts_with('[') && tr.ends_with(']') {
                    if in_daemon && !replaced_theme {
                        out.push(format!("Theme={theme}"));
                        replaced_theme = true;
                    }
                    in_daemon = tr.eq_ignore_ascii_case("[Daemon]");
                    if in_daemon {
                        saw_daemon = true;
                    }
                    out.push(line.to_string());
                } else if in_daemon && tr.starts_with("Theme=") {
                    if !replaced_theme {
                        out.push(format!("Theme={theme}"));
                        replaced_theme = true;
                    }
                } else {
                    out.push(line.to_string());
                }
            }
            if in_daemon && !replaced_theme {
                out.push(format!("Theme={theme}"));
            }
            if !saw_daemon {
                out.push("[Daemon]".to_string());
                out.push(format!("Theme={theme}"));
            }
            format!("{}\n", out.join("\n"))
        } else {
            format!("[Daemon]\nTheme={theme}\n")
        };
        write_target_file(ctx, conf_rel, &rendered, None)?;

        if ctx
            .target_root
            .join("usr/bin/plymouth-set-default-theme")
            .exists()
        {
            let _ = chroot_run(ctx, &["plymouth-set-default-theme", theme], None, false);
        }
    } else {
        ctx.log("Plymouth detected on target; enabling boot splash.");
    }

    Ok(true)
}
