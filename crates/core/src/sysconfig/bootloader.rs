use eyre::{Context, Result};
use std::fs;
use std::path::Path;
use std::process::Command;
use toml::Value;

use super::{
    chroot_run, chroot_run_with_retry, ensure_target_pacman_keyring, which_exists,
    write_target_file, NvidiaMeta,
};
use crate::config::{get_bool, get_str, get_str_list, get_u64};
use crate::disk::{blkid_uuid, parent_disk_path, MountContext, PreparedTarget};
use crate::model::{BootloaderBackend, InstallRequest, SystemProbe};

pub(super) fn configured_plymouth_packages(cfg: &Value) -> Vec<String> {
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

pub(super) fn resolve_target_plymouth_theme(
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

pub(super) fn configure_target_plymouth(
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

pub(super) fn render_mkinitcpio_conf(
    raw: &str,
    nvidia_modules: &[String],
    extra_hooks: &[&str],
    enable_plymouth: bool,
) -> String {
    let mut out = Vec::new();
    let mut seen_modules = false;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("MODULES=(") && !nvidia_modules.is_empty() {
            seen_modules = true;
            let body = &trimmed["MODULES=(".len()..];
            let (inner, trailing) = match body.find(')') {
                Some(idx) => (&body[..idx], &body[idx + 1..]),
                None => (body, ""),
            };
            let mut existing: Vec<String> = inner.split_whitespace().map(str::to_string).collect();
            for m in nvidia_modules {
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
                let hs = (*h).to_string();
                if !existing.contains(&hs) {
                    if let Some(idx) = existing.iter().position(|x| x == "filesystems") {
                        let pos = if matches!(*h, "mdadm_udev" | "encrypt" | "lvm2") {
                            idx
                        } else {
                            idx + 1
                        };
                        existing.insert(pos, hs);
                    } else {
                        existing.push(hs);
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
            out.push(format!("HOOKS=({}){trailing}", existing.join(" ")));
        } else {
            out.push(line.to_string());
        }
    }
    if !seen_modules && !nvidia_modules.is_empty() {
        out.push(format!("MODULES=({})", nvidia_modules.join(" ")));
    }
    format!("{}\n", out.join("\n"))
}

pub fn configure_mkinitcpio_and_bootloader(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cfg: &Value,
    nvidia_meta: &NvidiaMeta,
    ctx: &MountContext,
) -> Result<()> {
    let mkinit_conf = ctx.target_root.join("etc/mkinitcpio.conf");
    let plymouth_active = configure_target_plymouth(request, probe, cfg, ctx)?;
    let mut extra_hooks = Vec::new();
    if !prepared.raid_devices.is_empty() {
        extra_hooks.push("mdadm_udev");
    }
    if !prepared.luks_mapper_name.is_empty() {
        extra_hooks.push("encrypt");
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
    } else if mkinit_conf.is_file() {
        let text = fs::read_to_string(&mkinit_conf)?;
        let rendered = render_mkinitcpio_conf(
            &text,
            &nvidia_meta.mkinitcpio_modules,
            &extra_hooks,
            plymouth_active,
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

    let mut cmdline = vec!["quiet".to_string(), "loglevel=3".to_string()];
    if plymouth_active {
        cmdline.push("splash".to_string());
    }
    if !prepared.luks_backing_partition.is_empty() {
        let luks_uuid = blkid_uuid(&prepared.luks_backing_partition, ctx.dry_run);
        if !luks_uuid.is_empty() {
            cmdline.push(format!(
                "cryptdevice=UUID={luks_uuid}:{}",
                prepared.luks_mapper_name
            ));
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
                        request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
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
            let effective_timeout_s =
                resolve_refind_timeout(timeout_s, request, probe, prepared, ctx);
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
        }
        BootloaderBackend::Refind => {
            ctx.log("rEFInd requires UEFI; using GRUB on Legacy BIOS.");
            install_grub(
                request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
            )?;
        }
        BootloaderBackend::Grub => {
            install_grub(
                request, probe, prepared, &cmdline, timeout_s, grub_id, cfg, ctx,
            )?;
        }
    }

    Ok(())
}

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

fn is_foreign_efi_dir_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.starts_with('.')
        && !matches!(
            lower.as_str(),
            "refind"
                | "boot"
                | "tools"
                | "parch"
                | "parchlinux"
                | "dell"
                | "hp"
                | "hewlett-packard"
                | "lenovo"
                | "asus"
                | "acer"
                | "msi"
                | "gigabyte"
                | "insyde"
                | "phoenix"
                | "ami"
                | "updatecapsule"
                | "system volume information"
                | "recovery"
        )
}

fn dir_contains_efi_file(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if dir_contains_efi_file(&path) {
                return true;
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("efi"))
        {
            return true;
        }
    }
    false
}

pub(super) fn has_other_efi_bootloader(ctx: &MountContext) -> bool {
    let efi_dir = ctx.target_root.join("boot/efi/EFI");
    let Ok(entries) = fs::read_dir(efi_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let p = entry.path();
        if !p.is_dir() {
            return false;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            return false;
        };
        if !is_foreign_efi_dir_name(&name) {
            return false;
        }
        // Ignore empty systemd/Linux capsule directory often created with no foreign OS present.
        if name.eq_ignore_ascii_case("linux") && !dir_contains_efi_file(&p) {
            return false;
        }
        true
    })
}

fn same_block_dev(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

pub(super) fn os_prober_output_has_other_os(
    output: &str,
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    let live_disks: Vec<&str> = probe
        .disks
        .iter()
        .filter(|d| d.is_live_media && !d.path.is_empty())
        .map(|d| d.path.as_str())
        .collect();
    let target_erased_disk = (request.storage.mode == crate::model::PartitionMode::Erase
        && !request.storage.target_disk.is_empty())
    .then_some(request.storage.target_disk.as_str());

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dev_part = trimmed.split(':').next().unwrap_or("").trim();
        let (base_part, efi_subpath) = match dev_part.split_once('@') {
            Some((p, sub)) => (p, Some(sub)),
            None => (dev_part, None),
        };
        if base_part.starts_with("/dev/sr")
            || base_part.starts_with("/dev/loop")
            || base_part.starts_with("/dev/zram")
            || base_part.starts_with("/dev/fd")
        {
            continue;
        }
        let parent_disk = crate::disk::parent_disk_path(base_part);
        if live_disks
            .iter()
            .any(|ld| same_block_dev(base_part, ld) || same_block_dev(&parent_disk, ld))
        {
            continue;
        }
        if let Some(erased) = target_erased_disk {
            if same_block_dev(base_part, erased) || same_block_dev(&parent_disk, erased) {
                continue;
            }
        }
        if !prepared.root_partition.is_empty() {
            let root_match = same_block_dev(base_part, &prepared.root_partition)
                || (!prepared.lvm_vg_name.is_empty()
                    && same_block_dev(
                        base_part,
                        &format!(
                            "/dev/mapper/{}-{}",
                            prepared.lvm_vg_name.replace('-', "--"),
                            prepared
                                .root_partition
                                .rsplit('/')
                                .next()
                                .unwrap_or("root")
                                .replace('-', "--")
                        ),
                    ));
            if root_match {
                continue;
            }
        }
        if same_block_dev(base_part, &prepared.boot_partition)
            || same_block_dev(base_part, &prepared.home_partition)
            || same_block_dev(base_part, &prepared.swap_partition)
            || same_block_dev(base_part, &prepared.luks_backing_partition)
        {
            continue;
        }
        if let Some(sub) = efi_subpath {
            let sub_low = sub.to_ascii_lowercase();
            if sub_low.starts_with("/efi/refind/")
                || sub_low.starts_with("/efi/boot/")
                || sub_low.starts_with("/efi/parch/")
                || sub_low.starts_with("/efi/parchlinux/")
            {
                continue;
            }
        }
        return true;
    }
    false
}

fn os_prober_detects_other_os(
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    if !which_exists("os-prober") {
        return false;
    }
    let Ok(out) = Command::new("os-prober").output() else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    os_prober_output_has_other_os(&text, request, prepared, probe)
}

fn detect_other_btrfs_linux_os(
    request: &InstallRequest,
    prepared: &PreparedTarget,
    probe: &SystemProbe,
) -> bool {
    if probe.disks.is_empty() || !nix::unistd::geteuid().is_root() {
        return false;
    }
    let target_erased_disk = (request.storage.mode == crate::model::PartitionMode::Erase
        && !request.storage.target_disk.is_empty())
    .then_some(request.storage.target_disk.as_str());

    let mnt_dir = std::path::PathBuf::from(format!(
        "/tmp/parch-probe-other-btrfs-{}",
        std::process::id()
    ));

    for disk in &probe.disks {
        if disk.is_live_media {
            continue;
        }
        if let Some(erased) = target_erased_disk {
            if same_block_dev(&disk.path, erased) {
                continue;
            }
        }
        for part in &disk.partitions {
            if !part.fs_type.eq_ignore_ascii_case("btrfs") {
                continue;
            }
            if same_block_dev(&part.path, &prepared.root_partition)
                || same_block_dev(&part.path, &prepared.boot_partition)
                || same_block_dev(&part.path, &prepared.home_partition)
                || same_block_dev(&part.path, &prepared.swap_partition)
                || same_block_dev(&part.path, &prepared.luks_backing_partition)
            {
                continue;
            }
            if fs::create_dir_all(&mnt_dir).is_err() {
                continue;
            }
            let mnt_s = mnt_dir.to_string_lossy().to_string();
            let _ = Command::new("umount").arg(&mnt_s).output();
            let mounted = Command::new("mount")
                .args(["-o", "ro,subvol=@", &part.path, &mnt_s])
                .output()
                .is_ok_and(|o| o.status.success());
            let found = if mounted {
                let has_os_release = mnt_dir.join("etc/os-release").is_file()
                    || mnt_dir.join("usr/lib/os-release").is_file();
                let has_kernel_or_grub = mnt_dir.join("boot/grub/grub.cfg").is_file()
                    || fs::read_dir(mnt_dir.join("boot"))
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|e| {
                            e.file_name()
                                .to_str()
                                .is_some_and(|n| n.starts_with("vmlinuz-"))
                        });
                has_os_release && has_kernel_or_grub
            } else {
                false
            };
            if mounted {
                let _ = Command::new("umount").arg(&mnt_s).output();
            }
            let _ = fs::remove_dir(&mnt_dir);
            if found {
                return true;
            }
        }
    }
    false
}

fn detect_multiple_oses(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
    bootloader_name: &str,
) -> bool {
    if ctx.dry_run {
        return request.storage.mode == crate::model::PartitionMode::Alongside
            || (probe.windows_detected
                && request.storage.mode != crate::model::PartitionMode::Erase);
    }
    let other_efi = has_other_efi_bootloader(ctx);
    let other_probed = os_prober_detects_other_os(request, prepared, probe);
    let other_btrfs = detect_other_btrfs_linux_os(request, prepared, probe);
    let multi_os = other_efi || other_probed || other_btrfs;
    if multi_os {
        ctx.log(&format!(
            "Multiple OSes detected (efi={other_efi}, os_prober={other_probed}, btrfs_subvol={other_btrfs}) for {bootloader_name}."
        ));
    }
    multi_os
}

pub(super) fn resolve_refind_timeout(
    configured_timeout_s: u64,
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
) -> i64 {
    let dual_timeout = configured_timeout_s.max(1) as i64;
    if detect_multiple_oses(request, probe, prepared, ctx, "rEFInd") {
        ctx.log(&format!("Keeping rEFInd timeout at {dual_timeout}s."));
        dual_timeout
    } else {
        // In rEFInd, timeout -1 boots the default entry immediately unless a key is pressed,
        // whereas timeout 0 disables auto-boot and waits forever at the menu.
        ctx.log("Single OS detected: setting rEFInd timeout to -1 (immediate boot).");
        -1
    }
}

pub(super) fn resolve_grub_timeout(
    configured_timeout_s: u64,
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    ctx: &MountContext,
) -> u64 {
    let dual_timeout = configured_timeout_s.max(1);
    if detect_multiple_oses(request, probe, prepared, ctx, "GRUB") {
        ctx.log(&format!("Keeping GRUB timeout at {dual_timeout}s (menu)."));
        dual_timeout
    } else {
        ctx.log("Single OS detected: setting GRUB_TIMEOUT=0 (immediate boot).");
        0
    }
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

pub(super) fn is_target_package_installed(ctx: &MountContext, pkg: &str) -> bool {
    chroot_run(ctx, &["pacman", "-Qq", pkg], None, false)
        .map(|o| o.code == 0)
        .unwrap_or(false)
}

fn ensure_online_bootloader_packages(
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

const PARCH_BTRFS_GRUB_PROBER_SCRIPT: &str = r#"#!/bin/sh
# Detect other Linux installations on Btrfs @ subvolumes missed by stock os-prober.

[ "${GRUB_DISABLE_OS_PROBER:-false}" = "true" ] && exit 0
command -v blkid >/dev/null 2>&1 || exit 0
command -v findmnt >/dev/null 2>&1 || exit 0

cur_src=$(findmnt -no SOURCE / 2>/dev/null || true)
cur_dev=${cur_src%%\[*}
[ -n "$cur_dev" ] && cur_dev=$(readlink -f "$cur_dev" 2>/dev/null || printf '%s' "$cur_dev")

probed_devs=""
if command -v os-prober >/dev/null 2>&1; then
    probed_devs=$(os-prober 2>/dev/null | cut -d: -f1 | cut -d@ -f1 || true)
fi

mnt_dir="/tmp/parch-btrfs-prober.$$"
mkdir -p "$mnt_dir" 2>/dev/null || mnt_dir="/tmp/parch-btrfs-prober.$$"
mkdir -p "$mnt_dir" 2>/dev/null || exit 0
cleanup() {
    umount "$mnt_dir" 2>/dev/null || true
    rmdir "$mnt_dir" 2>/dev/null || true
}
trap cleanup EXIT

for dev in $(blkid -t TYPE=btrfs -o device 2>/dev/null); do
    case "$dev" in
        /dev/sr*|/dev/loop*|/dev/zram*|/dev/fd*) continue ;;
    esac
    can_dev=$(readlink -f "$dev" 2>/dev/null || printf '%s' "$dev")
    [ "$can_dev" = "$cur_dev" ] && continue

    already_probed=0
    for pdev in $probed_devs; do
        can_p=$(readlink -f "$pdev" 2>/dev/null || printf '%s' "$pdev")
        if [ "$can_p" = "$can_dev" ]; then
            already_probed=1
            break
        fi
    done
    [ "$already_probed" = "1" ] && continue

    if ! mount -o ro,subvol=@ "$can_dev" "$mnt_dir" 2>/dev/null; then
        mount -o subvol=@ "$can_dev" "$mnt_dir" 2>/dev/null || continue
    fi

    os_rel=""
    if [ -f "$mnt_dir/etc/os-release" ]; then
        os_rel="$mnt_dir/etc/os-release"
    elif [ -f "$mnt_dir/usr/lib/os-release" ]; then
        os_rel="$mnt_dir/usr/lib/os-release"
    fi

    if [ -n "$os_rel" ]; then
        pretty=$(grep -E '^PRETTY_NAME=' "$os_rel" | head -n1 | sed 's/^PRETTY_NAME=//; s/^"//; s/"$//')
        [ -n "$pretty" ] || pretty="Linux"
        uuid=$(blkid -s UUID -o value "$can_dev" 2>/dev/null || true)
        if [ -n "$uuid" ]; then
            ucodes=""
            for uc in intel-ucode.img amd-ucode.img; do
                [ -f "$mnt_dir/boot/$uc" ] && ucodes="$ucodes /@/boot/$uc"
            done
            emitted=0
            for kpath in "$mnt_dir"/boot/vmlinuz-linux "$mnt_dir"/boot/vmlinuz-linux-* "$mnt_dir"/boot/vmlinuz-*; do
                [ -f "$kpath" ] || continue
                kfile=$(basename "$kpath")
                ksuf=${kfile#vmlinuz-}
                initrd_file="initramfs-${ksuf}.img"
                [ -f "$mnt_dir/boot/$initrd_file" ] || continue
                safe_title=$(printf '%s' "$pretty ($ksuf on $dev)" | sed "s/'/'\\\\''/g")
                cat <<EOF
menuentry '${safe_title}' --class arch --class gnu-linux --class gnu --class os {
	insmod gzio
	insmod part_gpt
	insmod part_msdos
	insmod btrfs
	search --no-floppy --fs-uuid --set=root ${uuid}
	linux /@/boot/${kfile} root=UUID=${uuid} rw rootflags=subvol=@ quiet splash
	initrd${ucodes} /@/boot/${initrd_file}
}
EOF
                emitted=1
                break
            done
            if [ "$emitted" = "0" ] && [ -f "$mnt_dir/boot/grub/grub.cfg" ]; then
                safe_title=$(printf '%s' "$pretty (on $dev)" | sed "s/'/'\\\\''/g")
                cat <<EOF
menuentry '${safe_title}' --class arch --class gnu-linux --class gnu --class os {
	insmod gzio
	insmod part_gpt
	insmod part_msdos
	insmod btrfs
	search --no-floppy --fs-uuid --set=root ${uuid}
	configfile /@/boot/grub/grub.cfg
}
EOF
            fi
        fi
    fi

    umount "$mnt_dir" 2>/dev/null || true
done

exit 0
"#;

pub(super) fn render_grub_default_config(
    existing: &str,
    cmdline_str: &str,
    timeout_s: u64,
    need_cryptodisk: bool,
    preload_modules: &[&str],
) -> String {
    let timeout_style = if timeout_s == 0 { "hidden" } else { "menu" };
    let mut updated = Vec::new();
    let (
        mut seen_cmd,
        mut seen_to,
        mut seen_style,
        mut seen_prober,
        mut seen_crypto,
        mut seen_preload,
    ) = (false, false, false, false, false, false);
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("GRUB_CMDLINE_LINUX_DEFAULT=") {
            updated.push(format!("GRUB_CMDLINE_LINUX_DEFAULT=\"{cmdline_str}\""));
            seen_cmd = true;
        } else if trimmed.starts_with("GRUB_TIMEOUT=") {
            updated.push(format!("GRUB_TIMEOUT={timeout_s}"));
            seen_to = true;
        } else if trimmed.starts_with("GRUB_TIMEOUT_STYLE=")
            || trimmed.starts_with("#GRUB_TIMEOUT_STYLE=")
        {
            updated.push(format!("GRUB_TIMEOUT_STYLE={timeout_style}"));
            seen_style = true;
        } else if trimmed.starts_with("GRUB_DISABLE_OS_PROBER=")
            || trimmed.starts_with("#GRUB_DISABLE_OS_PROBER=")
        {
            updated.push("GRUB_DISABLE_OS_PROBER=false".to_string());
            seen_prober = true;
        } else if need_cryptodisk
            && (trimmed.starts_with("GRUB_ENABLE_CRYPTODISK=")
                || trimmed.starts_with("#GRUB_ENABLE_CRYPTODISK="))
        {
            updated.push("GRUB_ENABLE_CRYPTODISK=y".to_string());
            seen_crypto = true;
        } else if !preload_modules.is_empty()
            && (trimmed.starts_with("GRUB_PRELOAD_MODULES=")
                || trimmed.starts_with("#GRUB_PRELOAD_MODULES="))
        {
            let val = trimmed
                .split_once('=')
                .map(|(_, v)| v.trim().trim_matches('"').trim_matches('\''))
                .unwrap_or("");
            let mut mods: Vec<String> = val.split_whitespace().map(str::to_string).collect();
            for m in preload_modules {
                if !mods.iter().any(|x| x == m) {
                    mods.push((*m).to_string());
                }
            }
            updated.push(format!("GRUB_PRELOAD_MODULES=\"{}\"", mods.join(" ")));
            seen_preload = true;
        } else {
            updated.push(line.to_string());
        }
    }
    if !seen_cmd {
        updated.push(format!("GRUB_CMDLINE_LINUX_DEFAULT=\"{cmdline_str}\""));
    }
    if !seen_to {
        updated.push(format!("GRUB_TIMEOUT={timeout_s}"));
    }
    if !seen_style {
        updated.push(format!("GRUB_TIMEOUT_STYLE={timeout_style}"));
    }
    if !seen_prober {
        updated.push("GRUB_DISABLE_OS_PROBER=false".to_string());
    }
    if need_cryptodisk && !seen_crypto {
        updated.push("GRUB_ENABLE_CRYPTODISK=y".to_string());
    }
    if !preload_modules.is_empty() && !seen_preload {
        updated.push(format!(
            "GRUB_PRELOAD_MODULES=\"{}\"",
            preload_modules.join(" ")
        ));
    }
    format!("{}\n", updated.join("\n"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_grub(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cmdline: &[String],
    timeout_s: u64,
    grub_id: &str,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    if !ctx.dry_run && request.parch.online_mode && probe.internet_connected {
        ensure_online_bootloader_packages(
            request,
            probe,
            cfg,
            ctx,
            &["grub"],
            &["parch-grub"],
            "GRUB",
        )?;
    }

    let effective_timeout_s = resolve_grub_timeout(timeout_s, request, probe, prepared, ctx);
    let cmdline_str = cmdline.join(" ");
    let need_cryptodisk =
        !prepared.luks_backing_partition.is_empty() && prepared.boot_partition.is_empty();
    let mut preload_modules = Vec::new();
    if !prepared.raid_devices.is_empty() {
        preload_modules.push("mdraid1x");
    }
    if !prepared.lvm_vg_name.is_empty() {
        preload_modules.push("lvm");
    }
    let grub_default = ctx.target_root.join("etc/default/grub");
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would configure GRUB cmdline: {cmdline_str} (GRUB_TIMEOUT={effective_timeout_s}, preload={preload_modules:?})"
        ));
    } else {
        let existing = if grub_default.is_file() {
            fs::read_to_string(&grub_default)?
        } else {
            String::new()
        };
        let rendered = render_grub_default_config(
            &existing,
            &cmdline_str,
            effective_timeout_s,
            need_cryptodisk,
            &preload_modules,
        );
        if let Some(p) = grub_default.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&grub_default, rendered)?;
    }

    write_target_file(
        ctx,
        "etc/grub.d/35_parch_btrfs_dualboot",
        PARCH_BTRFS_GRUB_PROBER_SCRIPT,
        Some(0o755),
    )?;

    let target_uefi = request.parch.effective_target_uefi(probe);
    if target_uefi {
        let id_arg = format!("--bootloader-id={grub_id}");
        let mut grub_args = vec![
            "grub-install",
            "--target=x86_64-efi",
            "--efi-directory=/boot/efi",
            &id_arg,
            "--recheck",
        ];
        if !probe.is_uefi {
            grub_args.push("--removable");
            grub_args.push("--no-nvram");
        }
        chroot_run(ctx, &grub_args, None, true)?;
        sync_secondary_boot_partitions(prepared, ctx);
        let grub_loader = format!("EFI/{grub_id}/grubx64.efi");
        sync_secondary_efi_partitions(prepared, ctx, grub_id, &grub_loader);
    } else {
        let bios_disks: Vec<String> = if !prepared.raid_member_disks.is_empty() {
            prepared.raid_member_disks.clone()
        } else if !request.storage.target_disk.is_empty() {
            vec![request.storage.target_disk.clone()]
        } else {
            vec![parent_disk_path(&prepared.root_partition)]
        };
        for target_disk in &bios_disks {
            chroot_run(
                ctx,
                &["grub-install", "--target=i386-pc", "--recheck", target_disk],
                None,
                true,
            )?;
        }
    }

    chroot_run(
        ctx,
        &["grub-mkconfig", "-o", "/boot/grub/grub.cfg"],
        None,
        true,
    )?;
    remove_target_packages_if_installed(ctx, &["parch-refind", "refind"], "rEFInd", cfg);
    Ok(())
}

fn sync_secondary_boot_partitions(prepared: &PreparedTarget, ctx: &MountContext) {
    if prepared.secondary_boot_partitions.is_empty() {
        return;
    }
    let primary_boot_dir = ctx.target_root.join("boot");
    let src_arg = format!("{}/", primary_boot_dir.display());
    for sec_part in &prepared.secondary_boot_partitions {
        if ctx.dry_run {
            ctx.log(&format!(
                "[dry-run] Would mirror /boot contents to secondary RAID /boot partition {sec_part}"
            ));
            continue;
        }
        let tmp_mnt = Path::new("/tmp/parch-boot-clone");
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&tmp_s], None, false);
        if let Err(e) = fs::create_dir_all(tmp_mnt) {
            ctx.log(&format!(
                "Warning: failed to create temp mountpoint for secondary /boot {sec_part}: {e}"
            ));
            continue;
        }
        match ctx.run("mount", &[sec_part, &tmp_s], None, false) {
            Ok(out) if out.code == 0 => {
                let dst_arg = format!("{}/", tmp_mnt.display());
                // Exclude /efi mountpoint so we don't recursively copy the mounted ESP into /boot
                match ctx.run(
                    "rsync",
                    &["-a", "--delete", "--exclude=/efi", &src_arg, &dst_arg],
                    None,
                    false,
                ) {
                    Ok(r) if r.code == 0 => {}
                    Ok(r) => ctx.log(&format!(
                        "Warning: rsync to secondary /boot {sec_part} exited with code {}",
                        r.code
                    )),
                    Err(e) => ctx.log(&format!(
                        "Warning: failed to run rsync for secondary /boot {sec_part}: {e}"
                    )),
                }
                let _ = ctx.run("sync", &[], None, false);
                let _ = ctx.run("umount", &[&tmp_s], None, false);
            }
            Ok(out) => ctx.log(&format!(
                "Warning: could not mount secondary /boot {sec_part} (exit {})",
                out.code
            )),
            Err(e) => ctx.log(&format!(
                "Warning: failed to mount secondary /boot {sec_part}: {e}"
            )),
        }
    }
}

fn sync_secondary_efi_partitions(
    prepared: &PreparedTarget,
    ctx: &MountContext,
    boot_label: &str,
    loader_rel: &str,
) {
    if prepared.secondary_efi_partitions.is_empty() {
        return;
    }
    let primary_efi_dir = ctx.target_root.join("boot/efi");
    let src_arg = format!("{}/", primary_efi_dir.display());
    for (idx, sec_part) in prepared.secondary_efi_partitions.iter().enumerate() {
        if ctx.dry_run {
            ctx.log(&format!(
                "[dry-run] Would clone ESP contents from /boot/efi to secondary RAID ESP {sec_part} (fallback BOOTX64.EFI + efibootmgr entry)"
            ));
            continue;
        }
        let tmp_mnt = Path::new("/tmp/parch-esp-clone");
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&tmp_s], None, false);
        if let Err(e) = fs::create_dir_all(tmp_mnt) {
            ctx.log(&format!(
                "Warning: failed to create temp mountpoint for secondary ESP {sec_part}: {e}"
            ));
            continue;
        }
        match ctx.run("mount", &[sec_part, &tmp_s], None, false) {
            Ok(out) if out.code == 0 => {
                let dst_arg = format!("{}/", tmp_mnt.display());
                // FAT32 does not support POSIX perms/owners/groups; avoid rsync exit 23 skipping fallback EFI copy.
                match ctx.run(
                    "rsync",
                    &[
                        "-rt",
                        "--delete",
                        "--no-perms",
                        "--no-owner",
                        "--no-group",
                        "--modify-window=1",
                        &src_arg,
                        &dst_arg,
                    ],
                    None,
                    false,
                ) {
                    Ok(r) if r.code == 0 => {
                        let loader_src = tmp_mnt.join(loader_rel);
                        let fallback_dir = tmp_mnt.join("EFI/BOOT");
                        let fallback_efi = fallback_dir.join("BOOTX64.EFI");
                        if loader_src.is_file() && !fallback_efi.is_file() {
                            if let Err(e) = fs::create_dir_all(&fallback_dir)
                                .and_then(|_| fs::copy(&loader_src, &fallback_efi).map(|_| ()))
                            {
                                ctx.log(&format!(
                                    "Warning: failed to install fallback EFI/BOOT/BOOTX64.EFI on {sec_part}: {e}"
                                ));
                            }
                        }
                    }
                    Ok(r) => ctx.log(&format!(
                        "Warning: rsync to secondary ESP {sec_part} exited with code {}",
                        r.code
                    )),
                    Err(e) => ctx.log(&format!(
                        "Warning: failed to run rsync for secondary ESP {sec_part}: {e}"
                    )),
                }
                let _ = ctx.run("sync", &[], None, false);
                let _ = ctx.run("umount", &[&tmp_s], None, false);

                if which_exists("efibootmgr") {
                    let disk = parent_disk_path(sec_part);
                    let part_num: String = sec_part
                        .chars()
                        .rev()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    if !disk.is_empty() && !part_num.is_empty() {
                        let sec_label = format!("{boot_label} (RAID Backup {})", idx + 2);
                        let win_loader = format!("\\{}", loader_rel.replace('/', "\\"));
                        let res = ctx.run(
                            "efibootmgr",
                            &[
                                "--create",
                                "--disk",
                                &disk,
                                "--part",
                                &part_num,
                                "--label",
                                &sec_label,
                                "--loader",
                                &win_loader,
                            ],
                            None,
                            false,
                        );
                        if res.map(|o| o.code != 0).unwrap_or(true) {
                            ctx.log(&format!(
                                "Warning: could not register backup UEFI NVRAM entry for {sec_part}"
                            ));
                        }
                    }
                }
            }
            Ok(out) => ctx.log(&format!(
                "Warning: could not mount secondary ESP {sec_part} (exit {})",
                out.code
            )),
            Err(e) => ctx.log(&format!(
                "Warning: failed to mount secondary ESP {sec_part}: {e}"
            )),
        }
    }
}
