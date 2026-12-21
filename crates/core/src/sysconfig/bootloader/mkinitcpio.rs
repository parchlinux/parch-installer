use eyre::Result;
use std::fs;
use toml::Value;

use super::super::{chroot_run, NvidiaMeta};
use super::plymouth::configure_target_plymouth;
use crate::disk::{MountContext, PreparedTarget};
use crate::model::{InstallRequest, SystemProbe};

pub(super) fn configure_mkinitcpio(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cfg: &Value,
    nvidia_meta: &NvidiaMeta,
    ctx: &MountContext,
) -> Result<bool> {
    let mkinit_conf = ctx.target_root.join("etc/mkinitcpio.conf");
    let plymouth_active = configure_target_plymouth(request, probe, cfg, ctx)?;
    let native_btrfs_raid = !prepared.btrfs_raid_members.is_empty();
    let mut extra_hooks = Vec::new();
    if !prepared.raid_devices.is_empty() {
        extra_hooks.push("mdadm_udev");
    }
    if !prepared.luks_mapper_name.is_empty() {
        if prepared.luks_use_tpm2 {
            extra_hooks.push("systemd");
            extra_hooks.push("sd-encrypt");
        } else {
            extra_hooks.push("encrypt");
        }
    }
    if !prepared.lvm_vg_name.is_empty() {
        extra_hooks.push("lvm2");
    }
    if !prepared.resume_uuid.is_empty() {
        extra_hooks.push("resume");
    }

    // Remove live-ISO mkinitcpio drop-ins (e.g. archiso.conf) BEFORE mkinitcpio -P,
    // because mkinitcpio sources /etc/mkinitcpio.conf.d/*.conf after /etc/mkinitcpio.conf.
    let conf_d_dir = ctx.target_root.join("etc/mkinitcpio.conf.d");
    if !ctx.dry_run && conf_d_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&conf_d_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    if name.starts_with("archiso") && name.ends_with(".conf") {
                        ctx.log(&format!(
                            "Removing live mkinitcpio drop-in /etc/mkinitcpio.conf.d/{name}"
                        ));
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }

    // Replace archiso live preset with standard installed-system preset if present
    let preset_dir = ctx.target_root.join("etc/mkinitcpio.d");
    if !ctx.dry_run && preset_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&preset_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("preset") {
                    if let Ok(content) = fs::read_to_string(&p) {
                        if content.contains("archiso_config")
                            || content.contains("PRESETS=('archiso')")
                        {
                            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("linux");
                            let standard = format!(
                                "ALL_kver=\"/boot/vmlinuz-{stem}\"\n\
                                 PRESETS=('default' 'fallback')\n\
                                 default_image=\"/boot/initramfs-{stem}.img\"\n\
                                 fallback_image=\"/boot/initramfs-{stem}-fallback.img\"\n\
                                 fallback_options=\"-S autodetect\"\n"
                            );
                            let _ = fs::write(&p, standard);
                        }
                    }
                }
            }
        }
    }

    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would configure mkinitcpio (modules={:?}, extra_hooks={extra_hooks:?}, plymouth={plymouth_active}) and run mkinitcpio -P",
            nvidia_meta.mkinitcpio_modules
        ));
        if native_btrfs_raid {
            ctx.log(
                "[dry-run] Native Btrfs RAID1: add mkinitcpio btrfs module and rely on udev/systemd discovery, or insert btrfs hook before filesystems when neither is present",
            );
        }
    } else if mkinit_conf.is_file() {
        let text = fs::read_to_string(&mkinit_conf)?;
        let rendered = render_mkinitcpio_conf_with_btrfs(
            &text,
            &nvidia_meta.mkinitcpio_modules,
            &extra_hooks,
            plymouth_active,
            native_btrfs_raid,
        );
        fs::write(&mkinit_conf, rendered)?;
    }

    chroot_run(ctx, &["mkinitcpio", "-P"], None, true)?;

    if !prepared.lvm_vg_name.is_empty() {
        let _ = chroot_run(
            ctx,
            &["systemctl", "enable", "lvm2-monitor.service"],
            None,
            false,
        );
    }
    if !prepared.raid_devices.is_empty() {
        let _ = chroot_run(
            ctx,
            &["systemctl", "enable", "mdmonitor.service"],
            None,
            false,
        );
    }

    Ok(plymouth_active)
}

#[cfg(test)]
pub(in crate::sysconfig) fn render_mkinitcpio_conf(
    raw: &str,
    nvidia_modules: &[String],
    extra_hooks: &[&str],
    enable_plymouth: bool,
) -> String {
    render_mkinitcpio_conf_with_btrfs(raw, nvidia_modules, extra_hooks, enable_plymouth, false)
}

pub(in crate::sysconfig) fn render_mkinitcpio_conf_with_btrfs(
    raw: &str,
    nvidia_modules: &[String],
    extra_hooks: &[&str],
    enable_plymouth: bool,
    native_btrfs_raid: bool,
) -> String {
    let mut module_additions = nvidia_modules.to_vec();
    if native_btrfs_raid && !module_additions.iter().any(|m| m == "btrfs") {
        module_additions.push("btrfs".to_string());
    }
    let mut out = Vec::new();
    let mut seen_modules = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("MODULES=(") && !module_additions.is_empty() {
            seen_modules = true;
            let body = &trimmed["MODULES=(".len()..];
            let (inner, trailing) = match body.find(')') {
                Some(idx) => (&body[..idx], &body[idx + 1..]),
                None => (body, ""),
            };
            let mut existing: Vec<String> = inner.split_whitespace().map(str::to_string).collect();
            for m in &module_additions {
                if !existing.contains(m) {
                    existing.push(m.clone());
                }
            }
            out.push(format!("MODULES=({}){trailing}", existing.join(" ")));
        } else if let Some(body) = trimmed.strip_prefix("HOOKS=(") {
            let (inner, trailing) = match body.find(')') {
                Some(idx) => (&body[..idx], &body[idx + 1..]),
                None => (body, ""),
            };
            let mut existing: Vec<String> = inner
                .split_whitespace()
                .filter(|h| *h != "memdisk" && !h.starts_with("archiso"))
                .map(str::to_string)
                .collect();
            if enable_plymouth && !existing.iter().any(|x| x == "plymouth") {
                let insert_pos = existing
                    .iter()
                    .position(|x| {
                        matches!(
                            x.as_str(),
                            "mdadm_udev" | "encrypt" | "sd-encrypt" | "lvm2" | "filesystems"
                        )
                    })
                    .unwrap_or(existing.len());
                existing.insert(insert_pos, "plymouth".to_string());
            }
            for h in extra_hooks {
                if *h == "sd-encrypt" {
                    existing.retain(|x| x != "udev" && x != "encrypt" && x != "keymap");
                }
                if !existing.iter().any(|x| x.as_str() == *h) {
                    if *h == "systemd" {
                        if let Some(pos) = existing.iter().position(|x| x == "base") {
                            existing.insert(pos + 1, (*h).to_string());
                        } else {
                            existing.insert(0, (*h).to_string());
                        }
                    } else if let Some(idx) = existing.iter().position(|x| x == "filesystems") {
                        let pos = if matches!(*h, "mdadm_udev" | "encrypt" | "sd-encrypt" | "lvm2")
                        {
                            idx
                        } else {
                            idx + 1
                        };
                        existing.insert(pos, (*h).to_string());
                    } else {
                        existing.push((*h).to_string());
                    }
                }
            }
            // Ensure `mdadm_udev` precedes `encrypt`, `sd-encrypt`, `lvm2`, and `filesystems`
            if let (Some(md_idx), Some(after_idx)) = (
                existing.iter().position(|x| x == "mdadm_udev"),
                existing.iter().position(|x| {
                    matches!(
                        x.as_str(),
                        "encrypt" | "sd-encrypt" | "lvm2" | "filesystems"
                    )
                }),
            ) {
                if md_idx > after_idx {
                    let md = existing.remove(md_idx);
                    existing.insert(after_idx, md);
                }
            }
            // Ensure `encrypt` precedes `lvm2` so LUKS unlocks before LVM activation
            if let (Some(enc_idx), Some(lvm_idx)) = (
                existing
                    .iter()
                    .position(|x| x == "encrypt" || x == "sd-encrypt"),
                existing.iter().position(|x| x == "lvm2"),
            ) {
                if enc_idx > lvm_idx {
                    let enc = existing.remove(enc_idx);
                    existing.insert(lvm_idx, enc);
                }
            }
            // Ensure `plymouth` precedes `encrypt`/`sd-encrypt` so LUKS prompt renders inside splash
            if let (Some(enc_idx), Some(ply_idx)) = (
                existing
                    .iter()
                    .position(|x| x == "encrypt" || x == "sd-encrypt"),
                existing.iter().position(|x| x == "plymouth"),
            ) {
                if ply_idx > enc_idx {
                    let ply = existing.remove(ply_idx);
                    existing.insert(enc_idx, ply);
                }
            }
            // Ensure `keyboard` and `keymap` precede `encrypt` so non-US passphrases work in early userspace
            if let (Some(enc_idx), Some(kb_idx)) = (
                existing.iter().position(|x| x == "encrypt"),
                existing.iter().position(|x| x == "keyboard"),
            ) {
                if kb_idx > enc_idx {
                    let kb = existing.remove(kb_idx);
                    existing.insert(enc_idx, kb);
                }
            }
            if let (Some(enc_idx), Some(km_idx)) = (
                existing.iter().position(|x| x == "encrypt"),
                existing.iter().position(|x| x == "keymap"),
            ) {
                if km_idx > enc_idx {
                    let km = existing.remove(km_idx);
                    existing.insert(enc_idx, km);
                }
            }
            // Multi-device Btrfs needs early device discovery. With udev/systemd hooks the
            // packaged udev rules handle Btrfs member scanning; without either hook, use the
            // mkinitcpio-btrfs hook before `filesystems`.
            if native_btrfs_raid && !existing.iter().any(|x| x == "udev" || x == "systemd") {
                if let Some(btrfs_idx) = existing.iter().position(|x| x == "btrfs") {
                    existing.remove(btrfs_idx);
                }
                if let Some(fs_idx) = existing.iter().position(|x| x == "filesystems") {
                    existing.insert(fs_idx, "btrfs".to_string());
                } else {
                    existing.push("btrfs".to_string());
                }
            }
            out.push(format!("HOOKS=({}){trailing}", existing.join(" ")));
        } else {
            out.push(line.to_string());
        }
    }
    if !seen_modules && !module_additions.is_empty() {
        out.push(format!("MODULES=({})", module_additions.join(" ")));
    }
    format!("{}\n", out.join("\n"))
}
