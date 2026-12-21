use eyre::{Context, Result};
use std::fs;
use std::path::Path;
use toml::Value;

use super::super::{chroot_run, write_target_file};
use super::detect::resolve_refind_timeout;
use super::grub::install_grub;
use super::shared::{ensure_online_bootloader_packages, remove_target_packages_if_installed};
use super::sync::{sync_secondary_boot_partitions, sync_secondary_efi_partitions};
use crate::config::get_str_list;
use crate::disk::{blkid_uuid, MountContext, PreparedTarget};
use crate::model::{InstallRequest, SystemProbe};

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_recursive(&sp, &dp)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_refind(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cmdline: &[String],
    timeout_s: u64,
    grub_id: &str,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    if !ctx.dry_run && !ctx.target_root.join("usr/bin/refind-install").exists() {
        if request.parch.online_mode && probe.internet_connected {
            ensure_online_bootloader_packages(
                request,
                probe,
                cfg,
                ctx,
                &["refind"],
                &["parch-refind"],
                "rEFInd",
            )?;
        } else {
            ctx.log("rEFInd package not present offline; falling back cleanly to GRUB.");
            return install_grub(
                request, probe, prepared, cmdline, timeout_s, grub_id, cfg, ctx,
            );
        }
    } else if !ctx.dry_run && request.parch.online_mode && probe.internet_connected {
        ensure_online_bootloader_packages(
            request,
            probe,
            cfg,
            ctx,
            &[],
            &["parch-refind"],
            "rEFInd",
        )?;
    }
    ctx.log("Installing rEFInd bootloader for UEFI...");
    chroot_run(ctx, &["refind-install", "--yes"], None, true)?;
    let effective_timeout_s = resolve_refind_timeout(timeout_s, request, probe, prepared, ctx);
    deploy_refind_etc_config_and_themes(cfg, effective_timeout_s, ctx)?;

    let root_uuid = blkid_uuid(&prepared.root_partition, ctx.dry_run);
    let subvol_opt = if prepared.filesystem == crate::model::FilesystemType::Btrfs {
        let root_sub = prepared
            .btrfs_subvolumes
            .iter()
            .find(|(mp, _)| mp == "/")
            .map(|(_, s)| s.trim_start_matches('/'))
            .filter(|s| !s.is_empty())
            .unwrap_or("@");
        format!(" rootflags=subvol={root_sub}")
    } else {
        String::new()
    };
    let refind_linux = format!(
        "\"Boot with standard options\"  \"root=UUID={root_uuid} rw{subvol_opt} {}\"\n\
         \"Boot to single-user mode\"     \"root=UUID={root_uuid} rw{subvol_opt} single {}\"\n",
        cmdline.join(" "),
        cmdline.join(" ")
    );
    write_target_file(ctx, "boot/refind_linux.conf", &refind_linux, None)?;
    sync_secondary_boot_partitions(prepared, ctx);
    sync_secondary_efi_partitions(prepared, ctx, grub_id, "EFI/refind/refind_x64.efi");
    remove_target_packages_if_installed(
        ctx,
        &["parch-grub", "parch-grub-theme", "grub"],
        "GRUB",
        cfg,
    );
    let btrfs_prober = ctx.target_root.join("etc/grub.d/35_parch_btrfs_dualboot");
    if !ctx.dry_run && btrfs_prober.exists() {
        let _ = fs::remove_file(btrfs_prober);
    }
    Ok(())
}

pub(super) fn render_refind_conf_with_timeout(raw: &str, timeout_s: i64) -> String {
    let mut lines = Vec::new();
    let mut replaced_timeout = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('#')
            && (trimmed == "timeout"
                || trimmed.starts_with("timeout ")
                || trimmed.starts_with("timeout\t"))
        {
            if !replaced_timeout {
                lines.push(format!("timeout {timeout_s}"));
                replaced_timeout = true;
            }
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced_timeout {
        lines.insert(0, format!("timeout {timeout_s}"));
    }
    format!("{}\n", lines.join("\n"))
}

/// Reads rEFInd config from `/etc` (e.g. `/etc/refind.d/refind.conf`), deploys it to ESP
/// `/boot/efi/EFI/refind/refind.conf`, and copies any referenced `themes/<name>` directories.
pub fn deploy_refind_etc_config_and_themes(
    cfg: &Value,
    timeout_s: i64,
    ctx: &MountContext,
) -> Result<()> {
    let mut conf_candidates = get_str_list(cfg, "bootloader", "refind_conf_candidates");
    if conf_candidates.is_empty() {
        conf_candidates = vec![
            "/etc/parch-installer/refind.conf".into(),
            "/etc/refind.d/refind.conf".into(),
            "/etc/refind.conf".into(),
        ];
    }

    let found_conf = conf_candidates.iter().find_map(|raw| {
        let rel = raw.trim_start_matches('/');
        if rel.is_empty() {
            return None;
        }
        let target_p = ctx.target_root.join(rel);
        if target_p.is_file() {
            Some((raw.clone(), target_p))
        } else {
            let live_p = Path::new("/").join(rel);
            live_p.is_file().then(|| (raw.clone(), live_p))
        }
    });

    let Some((src_label, src_conf_path)) = found_conf else {
        let efi_conf_rel = "boot/efi/EFI/refind/refind.conf";
        let efi_conf_path = ctx.target_root.join(efi_conf_rel);
        if efi_conf_path.is_file() {
            let raw_conf = fs::read_to_string(&efi_conf_path).with_context(|| {
                format!("Failed to read rEFInd config {}", efi_conf_path.display())
            })?;
            let rendered = render_refind_conf_with_timeout(&raw_conf, timeout_s);
            write_target_file(ctx, efi_conf_rel, &rendered, None)?;
        }
        return Ok(());
    };

    let raw_conf = fs::read_to_string(&src_conf_path)
        .with_context(|| format!("Failed to read rEFInd config {}", src_conf_path.display()))?;
    let rendered = render_refind_conf_with_timeout(&raw_conf, timeout_s);

    ctx.log(&format!(
        "Deploying rEFInd config from {src_label} -> /boot/efi/EFI/refind/refind.conf"
    ));
    write_target_file(ctx, "boot/efi/EFI/refind/refind.conf", &rendered, None)?;

    let mut theme_dirs = get_str_list(cfg, "bootloader", "refind_theme_dirs");
    if theme_dirs.is_empty() {
        theme_dirs = vec![
            "/usr/share/refind/themes".into(),
            "/etc/refind.d/themes".into(),
        ];
    }

    let mut copied_themes = std::collections::BTreeSet::new();
    for line in rendered.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };
        if kw != "include" {
            continue;
        }
        let Some(inc_path) = parts.next() else {
            continue;
        };
        let clean_inc = inc_path.trim_matches('"').trim_start_matches('/');
        let Some(after_themes) = clean_inc.strip_prefix("themes/") else {
            continue;
        };
        let Some(theme_name) = after_themes.split('/').next() else {
            continue;
        };
        if theme_name.is_empty()
            || theme_name == "."
            || theme_name == ".."
            || !copied_themes.insert(theme_name.to_string())
        {
            continue;
        }

        let src_theme = theme_dirs.iter().find_map(|base| {
            let rel_base = base.trim_start_matches('/');
            let t_cand = ctx.target_root.join(rel_base).join(theme_name);
            if t_cand.is_dir() {
                Some(t_cand)
            } else {
                let l_cand = Path::new("/").join(rel_base).join(theme_name);
                l_cand.is_dir().then_some(l_cand)
            }
        });

        if let Some(theme_src) = src_theme {
            ctx.log(&format!(
                "Copying rEFInd theme '{theme_name}' ({}) -> /boot/efi/EFI/refind/themes/{theme_name}",
                theme_src.display()
            ));
            if !ctx.dry_run {
                let theme_dst = ctx
                    .target_root
                    .join("boot/efi/EFI/refind/themes")
                    .join(theme_name);
                copy_dir_recursive(&theme_src, &theme_dst)?;
            }
        }
    }

    Ok(())
}
