mod bootloader;
mod nvidia;
#[cfg(test)]
mod tests;
mod users;

use bootloader::is_target_package_installed;
pub use bootloader::{configure_mkinitcpio_and_bootloader, deploy_refind_etc_config_and_themes};
#[cfg(test)]
use bootloader::{
    configure_target_plymouth, configured_plymouth_packages, has_other_efi_bootloader,
    os_prober_output_has_other_os, render_grub_default_config, render_mkinitcpio_conf,
    resolve_grub_timeout, resolve_refind_timeout, resolve_target_plymouth_theme,
};
pub use nvidia::{configure_nvidia, NvidiaMeta};
#[cfg(test)]
use nvidia::{resolve_nvidia_driver_packages, resolve_nvidia_driver_packages_for_kernels};
#[cfg(test)]
use users::{configure_display_manager_autologin, target_passwd_home};
pub use users::{configure_users_and_hostname, migrate_user_data};

use eyre::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use toml::Value;

use crate::config::{get_bool, get_str_list, get_u64};
use crate::disk::{CmdOutput, MountContext};
use crate::model::{InstallRequest, RtcMode, SystemProbe};
use crate::plugins::{ChoicePluginSpec, LoadedScriptPlugin};

pub(super) fn which_exists(bin: &str) -> bool {
    if let Ok(paths) = std::env::var("PATH") {
        for dir in paths.split(':') {
            if Path::new(dir).join(bin).is_file() {
                return true;
            }
        }
    }
    false
}

pub fn chroot_run(
    ctx: &MountContext,
    args: &[&str],
    stdin_text: Option<&str>,
    check: bool,
) -> Result<CmdOutput> {
    let runner = if which_exists("arch-chroot") {
        "arch-chroot"
    } else {
        "chroot"
    };
    let target_s = ctx.target_root.to_string_lossy().to_string();
    let mut full = vec![target_s.as_str()];
    full.extend_from_slice(args);
    ctx.run(runner, &full, stdin_text, check)
}

pub fn chroot_run_with_retry(
    ctx: &MountContext,
    args: &[&str],
    attempts: usize,
    check: bool,
) -> Result<CmdOutput> {
    let tries = if ctx.dry_run { 1 } else { attempts.max(1) };
    let mut last_out = CmdOutput {
        code: -1,
        stdout: String::new(),
        stderr: String::new(),
    };
    for attempt in 1..=tries {
        let out = chroot_run(ctx, args, None, false)?;
        if out.code == 0 {
            return Ok(out);
        }
        last_out = out;
        if attempt < tries {
            let wait_s = (attempt as u64) * 3;
            ctx.log(&format!(
                "Command failed on attempt {attempt}/{tries} (exit {}); retrying in {wait_s}s: {}",
                last_out.code,
                args.join(" ")
            ));
            std::thread::sleep(std::time::Duration::from_secs(wait_s));
        }
    }
    if check {
        eyre::bail!(
            "Command failed after {tries} attempt(s) ({}): {}\n{}",
            last_out.code,
            args.join(" "),
            last_out.stderr
        );
    }
    Ok(last_out)
}

pub fn ensure_target_pacman_keyring(ctx: &MountContext) -> Result<()> {
    let gnupg_dir = ctx.target_root.join("etc/pacman.d/gnupg");
    let pubring = gnupg_dir.join("pubring.gpg");
    let trustdb = gnupg_dir.join("trustdb.gpg");
    if ctx.dry_run {
        ctx.log("[dry-run] Would ensure target pacman keyring is initialized (pacman-key --init && pacman-key --populate)");
        return Ok(());
    }
    let already_initialized =
        pubring.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) && trustdb.is_file();
    if already_initialized {
        return Ok(());
    }
    fs::create_dir_all(&gnupg_dir)?;
    ctx.log("Initializing target system pacman keyring...");
    chroot_run(ctx, &["pacman-key", "--init"], None, true)?;
    chroot_run(ctx, &["pacman-key", "--populate"], None, true)?;
    let _ = chroot_run(
        ctx,
        &[
            "gpgconf",
            "--homedir",
            "/etc/pacman.d/gnupg",
            "--kill",
            "all",
        ],
        None,
        false,
    );
    Ok(())
}

pub(super) fn write_target_file(
    ctx: &MountContext,
    rel_path: &str,
    content: &str,
    mode: Option<u32>,
) -> Result<()> {
    let rel = rel_path.trim_start_matches('/');
    if ctx.dry_run {
        ctx.log(&format!("[dry-run] Would write /{rel}"));
        return Ok(());
    }
    let dst = ctx.target_root.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dst, content)?;
    if let Some(m) = mode {
        fs::set_permissions(&dst, fs::Permissions::from_mode(m))?;
    }
    Ok(())
}

pub fn configure_locale_and_keyboard(request: &InstallRequest, ctx: &MountContext) -> Result<()> {
    let zoneinfo = format!("/usr/share/zoneinfo/{}", request.timezone);
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would link /etc/localtime -> {zoneinfo}"
        ));
    } else {
        let tz_link = ctx.target_root.join("etc/localtime");
        if let Some(p) = tz_link.parent() {
            fs::create_dir_all(p)?;
        }
        let _ = fs::remove_file(&tz_link);
        std::os::unix::fs::symlink(&zoneinfo, &tz_link)?;
    }

    let locale_base = request.locale.split('.').next().unwrap_or("en_US");
    let locale_gen = ctx.target_root.join("etc/locale.gen");
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would enable locale {} and run locale-gen",
            request.locale
        ));
    } else if locale_gen.is_file() {
        let text = fs::read_to_string(&locale_gen)?;
        let mut found = false;
        let mut out = Vec::new();
        for line in text.lines() {
            let stripped = line.trim_start_matches('#').trim();
            if stripped.starts_with(&request.locale)
                || stripped.starts_with(&format!("{locale_base}.UTF-8"))
            {
                out.push(stripped.to_string());
                found = true;
            } else {
                out.push(line.to_string());
            }
        }
        if !found {
            out.push(format!("{} UTF-8", request.locale));
        }
        fs::write(&locale_gen, format!("{}\n", out.join("\n")))?;
    } else {
        write_target_file(
            ctx,
            "etc/locale.gen",
            &format!("{} UTF-8\n", request.locale),
            None,
        )?;
    }

    write_target_file(
        ctx,
        "etc/locale.conf",
        &format!("LANG={}\n", request.locale),
        None,
    )?;
    let _ = chroot_run(ctx, &["locale-gen"], None, false);

    let mut vconsole = vec![format!("KEYMAP={}", request.keyboard_layout)];
    if !request.keyboard_variant.is_empty() {
        vconsole.push(format!("XKBLAYOUT={}", request.keyboard_layout));
        vconsole.push(format!("XKBVARIANT={}", request.keyboard_variant));
    }
    write_target_file(
        ctx,
        "etc/vconsole.conf",
        &format!("{}\n", vconsole.join("\n")),
        None,
    )?;

    let variant_line = if request.keyboard_variant.is_empty() {
        String::new()
    } else {
        format!(
            "        Option \"XkbVariant\" \"{}\"\n",
            request.keyboard_variant
        )
    };
    let x11_cfg = format!(
        "Section \"InputClass\"\n\
         \x20       Identifier \"system-keyboard\"\n\
         \x20       MatchIsKeyboard \"on\"\n\
         \x20       Option \"XkbLayout\" \"{}\"\n\
         {variant_line}EndSection\n",
        request.keyboard_layout
    );
    write_target_file(ctx, "etc/X11/xorg.conf.d/00-keyboard.conf", &x11_cfg, None)?;
    Ok(())
}

pub fn configure_network_carryover(ctx: &MountContext) -> Result<()> {
    let src_nm = Path::new("/etc/NetworkManager/system-connections");
    let dst_nm = ctx
        .target_root
        .join("etc/NetworkManager/system-connections");
    if src_nm.is_dir() {
        if ctx.dry_run {
            ctx.log("[dry-run] Would copy NetworkManager saved profiles");
        } else {
            fs::create_dir_all(&dst_nm)?;
            if let Ok(rd) = fs::read_dir(src_nm) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("nmconnection") {
                        if let Some(name) = p.file_name() {
                            let d = dst_nm.join(name);
                            fs::copy(&p, &d)?;
                            fs::set_permissions(&d, fs::Permissions::from_mode(0o600))?;
                        }
                    }
                }
            }
        }
    }

    let src_iwd = Path::new("/var/lib/iwd");
    let dst_iwd = ctx.target_root.join("var/lib/iwd");
    if src_iwd.is_dir() {
        if ctx.dry_run {
            ctx.log("[dry-run] Would copy iwd saved Wi-Fi profiles");
        } else {
            fs::create_dir_all(&dst_iwd)?;
            if let Ok(rd) = fs::read_dir(src_iwd) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && matches!(
                            p.extension().and_then(|s| s.to_str()),
                            Some("psk" | "8021x" | "open")
                        )
                    {
                        if let Some(name) = p.file_name() {
                            let d = dst_iwd.join(name);
                            fs::copy(&p, &d)?;
                            fs::set_permissions(&d, fs::Permissions::from_mode(0o600))?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub fn run_online_updates(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    ensure_target_pacman_keyring(ctx)?;
    if !request.parch.online_mode || !probe.internet_connected {
        ctx.log("Online Mode inactive or offline: using extracted live filesystem packages.");
        return Ok(());
    }
    if !request.parch.get_latest_packages {
        ctx.log("Online Mode enabled without package upgrades; keeping live filesystem versions.");
        return Ok(());
    }

    let retries = get_u64(cfg, "parch", "network_retries", 4).clamp(1, 10) as usize;

    for cmd in get_str_list(cfg, "parch", "pre_update_commands") {
        ctx.log(&format!("Running pre-update hook: {cmd}"));
        let _ = chroot_run(ctx, &["bash", "-lc", &cmd], None, false);
    }

    let keyrings = get_str_list(cfg, "parch", "keyring_packages");
    ctx.log("Synchronizing package databases (pacman -Sy)...");
    chroot_run_with_retry(ctx, &["pacman", "-Sy", "--noconfirm"], retries, true)?;

    if !keyrings.is_empty() {
        ctx.log(&format!(
            "Updating keyring packages: {}",
            keyrings.join(" ")
        ));
        let mut args = vec!["pacman", "-S", "--noconfirm", "--needed"];
        let refs: Vec<&str> = keyrings.iter().map(String::as_str).collect();
        args.extend(refs);
        let _ = chroot_run_with_retry(ctx, &args, retries, false);
    }

    if ctx.dry_run {
        ctx.log("[dry-run] Would check outdated packages (pacman -Quq) and upgrade outdated packages via pacman -Su --noconfirm while keeping up-to-date packages from rootfs.");
        return Ok(());
    }

    let qu = chroot_run(ctx, &["pacman", "-Quq"], None, false)?;
    let outdated: Vec<&str> = qu.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    if outdated.is_empty() {
        ctx.log("All extracted packages are already up to date with repositories.");
    } else {
        ctx.log(&format!(
            "Found {} outdated package(s); updating from repositories while preserving up-to-date packages from rootfs...",
            outdated.len()
        ));
        chroot_run_with_retry(ctx, &["pacman", "-Su", "--noconfirm"], retries, true)?;
    }

    Ok(())
}

fn find_case_insensitive_child(parent: &Path, name: &str) -> Option<std::path::PathBuf> {
    let entries = fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .eq_ignore_ascii_case(name)
        {
            return Some(entry.path());
        }
    }
    None
}

fn find_windows_system_hive(root: &Path) -> Option<std::path::PathBuf> {
    let mut cur = root.to_path_buf();
    for seg in ["Windows", "System32", "config", "SYSTEM"] {
        cur = find_case_insensitive_child(&cur, seg)?;
    }
    cur.is_file().then_some(cur)
}

fn detect_windows_control_set(hive: &Path, ctx: &MountContext) -> String {
    let hive_s = hive.to_string_lossy().to_string();
    let script = "cd Select\ncat Current\nq\n";
    if let Ok(out) = ctx.run("reged", &["-e", &hive_s], Some(script), false) {
        for line in out.stdout.lines() {
            if let Some(hex_part) = line.split("0x").nth(1) {
                let digits: String = hex_part
                    .chars()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .collect();
                if let Ok(num) = u32::from_str_radix(&digits, 16) {
                    if (1..=9).contains(&num) {
                        return format!("ControlSet{num:03}");
                    }
                }
            }
        }
    }
    "ControlSet001".to_string()
}

pub(super) fn configure_windows_utc_registry(probe: &SystemProbe, ctx: &MountContext) -> bool {
    let ntfs_parts: Vec<&crate::model::PartitionInfo> = probe
        .disks
        .iter()
        .filter(|d| !d.is_live_media)
        .flat_map(|d| d.partitions.iter())
        .filter(|p| {
            let fs_l = p.fs_type.to_lowercase();
            fs_l == "ntfs" || fs_l == "ntfs3"
        })
        .collect();

    if ntfs_parts.is_empty() {
        ctx.log("Warning: Windows UTC registry option enabled, but no NTFS partition was found.");
        return false;
    }

    let mnt = Path::new("/tmp/parch-win-rtc");
    let mnt_s = mnt.to_string_lossy().to_string();

    if ctx.dry_run {
        let first = &ntfs_parts[0].path;
        ctx.log(&format!(
            "[dry-run] Would mount Windows NTFS partition {first} at {mnt_s} and set RealTimeIsUniversal=1 (DWORD) via reged"
        ));
        let _ = ctx.run("mount", &["-t", "ntfs3", first, &mnt_s], None, false);
        let _ = ctx.run(
            "reged",
            &["-e", "/tmp/parch-win-rtc/Windows/System32/config/SYSTEM"],
            Some("cd ControlSet001\\Control\\TimeZoneInformation\ndv RealTimeIsUniversal\nnv 4 RealTimeIsUniversal\ned RealTimeIsUniversal\n1\nq\ny\n"),
            false,
        );
        let _ = ctx.run("umount", &[&mnt_s], None, false);
        return true;
    }

    if !which_exists("reged") {
        ctx.log(
            "Warning: 'reged' (from chntpw) is not installed; skipping Windows UTC registry update.",
        );
        return false;
    }

    let mount_type = if which_exists("ntfs-3g") {
        "ntfs-3g"
    } else {
        "ntfs3"
    };

    if let Err(e) = fs::create_dir_all(mnt) {
        ctx.log(&format!(
            "Warning: Failed to create {mnt_s} for Windows UTC registry update: {e}"
        ));
        return false;
    }

    let mut updated = false;
    for part_info in &ntfs_parts {
        let part = &part_info.path;
        if part_info.hibernated_ntfs {
            ctx.log(&format!(
                "Warning: Skipping hibernated/Fast-Startup NTFS partition {part} for Windows UTC registry update."
            ));
            continue;
        }
        if !part_info.mountpoint.is_empty() {
            ctx.log(&format!(
                "Warning: Skipping already-mounted NTFS partition {part} ({}) for Windows UTC registry update.",
                part_info.mountpoint
            ));
            continue;
        }
        let _ = ctx.run("umount", &[&mnt_s], None, false);
        let mounted = if mount_type == "ntfs-3g" {
            ctx.run("ntfs-3g", &["-o", "rw", part, &mnt_s], None, false)
        } else {
            ctx.run(
                "mount",
                &["-t", "ntfs3", "-o", "rw", part, &mnt_s],
                None,
                false,
            )
        };
        if mounted.map(|o| o.code != 0).unwrap_or(true) {
            ctx.log(&format!(
                "Warning: Could not mount {part} read-write (it may be hibernated or BitLocker-encrypted); skipping."
            ));
            continue;
        }

        if let Some(hive) = find_windows_system_hive(mnt) {
            let cs = detect_windows_control_set(&hive, ctx);
            let hive_s = hive.to_string_lossy().to_string();
            let reg_script = format!(
                "cd {cs}\\Control\\TimeZoneInformation\ndv RealTimeIsUniversal\nnv 4 RealTimeIsUniversal\ned RealTimeIsUniversal\n1\nq\ny\n"
            );
            ctx.log(&format!(
                "Setting Windows UTC hardware clock ({cs}\\Control\\TimeZoneInformation\\RealTimeIsUniversal = 1) on {part}..."
            ));
            // chntpw's reged exits with status 2 when a modified hive is successfully written to disk.
            match ctx.run("reged", &["-e", &hive_s], Some(&reg_script), false) {
                Ok(out) if out.code == 2 => {
                    updated = true;
                    ctx.log("Successfully updated Windows SYSTEM registry hive for UTC clock.");
                }
                Ok(out) => {
                    ctx.log(&format!(
                        "Warning: reged exited with status {} while updating {hive_s} (expected 2 when committed).",
                        out.code
                    ));
                }
                Err(e) => {
                    ctx.log(&format!("Warning: Failed to run reged on {hive_s}: {e}"));
                }
            }
        }

        let _ = ctx.run("umount", &[&mnt_s], None, false);
        if updated {
            break;
        }
    }

    if !updated {
        ctx.log(
            "Warning: Could not locate or update Windows SYSTEM registry hive; falling back to selected Linux RTC mode.",
        );
    }
    updated
}

pub fn configure_parch_tuning(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    let parch = &request.parch;

    let win_utc_applied = if parch.windows_utc_registry && probe.windows_detected {
        configure_windows_utc_registry(probe, ctx)
    } else {
        false
    };

    let use_localtime = if win_utc_applied {
        false
    } else {
        match parch.rtc_mode {
            RtcMode::Localtime => true,
            RtcMode::Utc => false,
            RtcMode::Auto => probe.windows_detected,
        }
    };
    if use_localtime {
        write_target_file(ctx, "etc/adjtime", "0.0 0 0.0\n0\nLOCAL\n", None)?;
    } else {
        write_target_file(ctx, "etc/adjtime", "0.0 0 0.0\n0\nUTC\n", None)?;
    }

    if parch.hidpi_autoscale {
        write_target_file(
            ctx,
            "etc/profile.d/parch-hidpi.sh",
            "export QT_AUTO_SCREEN_SCALE_FACTOR=1\nexport GDK_SCALE=1\n",
            Some(0o644),
        )?;
    }

    if parch.battery_guard && probe.has_battery {
        let limit = parch.battery_limit.clamp(50, 100);
        let rule = format!(
            "ACTION==\"add\", SUBSYSTEM==\"power_supply\", TEST==\"charge_control_end_threshold\", ATTR{{charge_control_end_threshold}}=\"{limit}\"\n"
        );
        write_target_file(
            ctx,
            "etc/udev/rules.d/80-parch-battery-limit.rules",
            &rule,
            None,
        )?;
    }

    if parch.enable_zram {
        let frac = crate::config::get_f64(cfg, "parch", "zram_fraction", 0.5);
        write_target_file(
            ctx,
            "etc/systemd/zram-generator.conf",
            &format!(
                "[zram0]\nzram-size = min(ram * {frac:.2}, 8192)\ncompression-algorithm = zstd\n"
            ),
            None,
        )?;
    }

    if get_bool(cfg, "parch", "systuner_enabled", true)
        && (ctx.dry_run || ctx.target_root.join("usr/bin/parch-systuner").exists())
    {
        let _ = chroot_run(
            ctx,
            &["systemctl", "enable", "parch-systuner.service"],
            None,
            false,
        );
    }

    Ok(())
}

fn expand_user_var(input: &str, username: &str) -> String {
    if username.is_empty() {
        input.to_string()
    } else {
        input.replace("{username}", username)
    }
}

pub fn apply_plugins_to_target(
    request: &InstallRequest,
    probe: &SystemProbe,
    choice_plugins: &BTreeMap<String, ChoicePluginSpec>,
    script_plugins: &BTreeMap<String, LoadedScriptPlugin>,
    ctx: &MountContext,
) -> Result<()> {
    let uname = &request.user.username;
    let is_online = request.parch.online_mode && probe.internet_connected;

    for (pid, spec) in choice_plugins {
        let sel = request
            .plugin_answers
            .get(pid)
            .and_then(|m| m.get("selected"))
            .and_then(|v| v.as_str())
            .unwrap_or(&spec.default_option);
        let Some(opt) = spec.options.iter().find(|o| o.id == sel) else {
            continue;
        };

        ctx.log(&format!(
            "Applying choice plugin '{pid}' option '{}'",
            opt.id
        ));

        if !opt.packages_install.is_empty() && is_online {
            ensure_target_pacman_keyring(ctx)?;
            if !request.parch.get_latest_packages {
                chroot_run_with_retry(ctx, &["pacman", "-Sy", "--noconfirm"], 4, true)?;
            }
            let mut cmd = vec!["pacman", "-S", "--noconfirm", "--needed"];
            let refs: Vec<&str> = opt.packages_install.iter().map(String::as_str).collect();
            cmd.extend(refs);
            chroot_run_with_retry(ctx, &cmd, 4, true)?;
        }
        if !opt.packages_remove.is_empty() {
            let mut cmd = vec!["pacman", "-Rns", "--noconfirm"];
            let refs: Vec<&str> = opt.packages_remove.iter().map(String::as_str).collect();
            cmd.extend(refs);
            let _ = chroot_run(ctx, &cmd, None, false);
        }
        for rel in &opt.remove_files {
            remove_target_rel(&expand_user_var(rel, uname), ctx);
        }
        for pair in &opt.move_files {
            move_target_rel(
                &expand_user_var(&pair[0], uname),
                &expand_user_var(&pair[1], uname),
                ctx,
            )?;
        }
        for svc in &opt.enable_services {
            let _ = chroot_run(ctx, &["systemctl", "enable", svc], None, false);
        }
        for svc in &opt.disable_services {
            let _ = chroot_run(ctx, &["systemctl", "disable", svc], None, false);
        }
        for cmd in &opt.post_commands {
            let expanded = expand_user_var(cmd, uname);
            let _ = chroot_run(ctx, &["bash", "-lc", &expanded], None, false);
        }
    }

    for (pid, loaded) in script_plugins {
        let Some(apply_script) = &loaded.apply_script else {
            continue;
        };
        let answer = request.plugin_answers.get(pid);
        if ctx.dry_run {
            // Never execute arbitrary script plugin hooks in dry-run, even when the
            // manifest opts in with `supports_dry_run = true` (accepted for compatibility).
            ctx.log(&format!(
                "[dry-run] Would run script plugin '{pid}' ({}); skipping because script plugin hooks are disabled in dry-run",
                apply_script.display()
            ));
            continue;
        }
        ctx.log(&format!("Executing script plugin '{pid}' apply hook..."));
        let mut child = Command::new("bash")
            .arg(apply_script)
            .env("PARCH_TARGET_ROOT", &ctx.target_root)
            .env("PARCH_PLUGIN_DIR", &loaded.plugin_dir)
            .env("PARCH_USERNAME", &request.user.username)
            .env("PARCH_HOSTNAME", &request.user.hostname)
            .env("PARCH_TIMEZONE", &request.timezone)
            .env("PARCH_ONLINE_MODE", if is_online { "1" } else { "0" })
            .env(
                "PARCH_BIOS_MODE",
                if request.parch.effective_target_uefi(probe) {
                    "uefi"
                } else {
                    "bios"
                },
            )
            .env("PARCH_DRY_RUN", if ctx.dry_run { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("Failed to spawn {}", apply_script.display()))?;

        if let Some(mut stdin) = child.stdin.take() {
            let payload = match answer {
                Some(answer) => serde_json::to_string(answer)?,
                None => "{}".to_string(),
            };
            if let Err(e) = stdin.write_all(payload.as_bytes()) {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    return Err(e.into());
                }
            }
        }
        let output = child.wait_with_output()?;
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            ctx.log(line);
        }
        for line in String::from_utf8_lossy(&output.stderr).lines() {
            ctx.log(line);
        }
        if !output.status.success() {
            eyre::bail!(
                "Plugin '{pid}' apply script failed with status {:?}",
                output.status.code()
            );
        }
    }

    Ok(())
}

fn safe_target_rel_path(target_root: &Path, rel: &str) -> Option<std::path::PathBuf> {
    use std::path::Component;
    let clean = rel.trim_start_matches('/');
    if clean.is_empty() {
        return None;
    }
    let rel_path = Path::new(clean);
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(target_root.join(rel_path))
}

pub(super) fn remove_target_rel(rel: &str, ctx: &MountContext) {
    let Some(tp) = safe_target_rel_path(&ctx.target_root, rel) else {
        return;
    };
    let clean = rel.trim_start_matches('/');
    if ctx.dry_run {
        ctx.log(&format!("[dry-run] Would remove /{clean}"));
        return;
    }
    if tp.is_dir() && !tp.is_symlink() {
        let _ = fs::remove_dir_all(&tp);
    } else if tp.exists() || tp.is_symlink() {
        let _ = fs::remove_file(&tp);
    }
}

fn move_target_rel(src: &str, dst: &str, ctx: &MountContext) -> Result<()> {
    let (Some(sp), Some(dp)) = (
        safe_target_rel_path(&ctx.target_root, src),
        safe_target_rel_path(&ctx.target_root, dst),
    ) else {
        return Ok(());
    };
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would move /{} -> /{}",
            src.trim_start_matches('/'),
            dst.trim_start_matches('/')
        ));
        return Ok(());
    }
    if sp.exists() || sp.is_symlink() {
        if let Some(p) = dp.parent() {
            fs::create_dir_all(p)?;
        }
        if let Err(err) = fs::rename(&sp, &dp) {
            if err.raw_os_error() == Some(18) {
                // EXDEV: cross-device move between mountpoints/subvolumes
                fs::copy(&sp, &dp)?;
                fs::remove_file(&sp)?;
            } else {
                return Err(err.into());
            }
        }
    }
    Ok(())
}

pub fn run_post_install_cleanup(cfg: &Value, ctx: &MountContext) -> Result<()> {
    let remove_pkgs = get_str_list(cfg, "packages", "remove");
    if !remove_pkgs.is_empty() {
        if !ctx.dry_run {
            let keep_explicit = [
                "btrfs-progs",
                "cryptsetup",
                "dosfstools",
                "e2fsprogs",
                "efibootmgr",
                "f2fs-tools",
                "gptfdisk",
                "grub",
                "lvm2",
                "mdadm",
                "os-prober",
                "parch-grub",
                "parch-refind",
                "plymouth",
                "polkit",
                "refind",
                "rsync",
                "util-linux",
                "xfsprogs",
            ];
            for pkg in keep_explicit {
                if is_target_package_installed(ctx, pkg) {
                    let _ = chroot_run(ctx, &["pacman", "-D", "--asexplicit", pkg], None, false);
                }
            }
        }
        ctx.log(&format!(
            "Removing live packages: {}",
            remove_pkgs.join(" ")
        ));
        if ctx.dry_run {
            for pkg in &remove_pkgs {
                if !pkg.trim().is_empty() {
                    let _ = chroot_run(ctx, &["pacman", "-Rns", "--noconfirm", pkg], None, false);
                }
            }
        } else {
            let installed: Vec<&str> = remove_pkgs
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty() && is_target_package_installed(ctx, p))
                .collect();
            if !installed.is_empty() {
                let mut batch_args = Vec::with_capacity(3 + installed.len());
                batch_args.extend(["pacman", "-Rns", "--noconfirm"]);
                batch_args.extend(installed.iter().copied());
                if chroot_run(ctx, &batch_args, None, false)
                    .map(|o| o.code != 0)
                    .unwrap_or(true)
                {
                    for &pkg in &installed {
                        if let Err(err) =
                            chroot_run(ctx, &["pacman", "-Rns", "--noconfirm", pkg], None, true)
                        {
                            ctx.log(&format!(
                                "Warning: failed to remove live package '{pkg}' ({err}); continuing."
                            ));
                        }
                    }
                }
            }
        }
    }

    for rel in get_str_list(cfg, "cleanup", "remove_files") {
        remove_target_rel(&rel, ctx);
    }

    if let Some(pairs) = cfg
        .get("cleanup")
        .and_then(|c| c.get("move_files"))
        .and_then(Value::as_array)
    {
        for pair in pairs {
            if let Some(items) = pair.as_array() {
                if items.len() == 2 {
                    if let (Some(a), Some(b)) = (items[0].as_str(), items[1].as_str()) {
                        move_target_rel(a, b, ctx)?;
                    }
                }
            }
        }
    }

    for cmd in get_str_list(cfg, "cleanup", "post_commands") {
        let _ = chroot_run(ctx, &["bash", "-lc", &cmd], None, false);
    }

    if !ctx.dry_run {
        let session_log = Path::new("/tmp/parch-installer.log");
        if session_log.is_file() {
            let log_dst = ctx.target_root.join("var/log/parch-installer.log");
            if let Some(p) = log_dst.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::copy(session_log, &log_dst);
        }
    }

    Ok(())
}
