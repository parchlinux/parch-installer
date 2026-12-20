use eyre::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use toml::Value;

use crate::config::{get_bool, get_str, get_str_list, get_u64, resolve_distro_branding};
use crate::disk::{blkid_uuid, parent_disk_path, CmdOutput, MountContext, PreparedTarget};
use crate::model::{
    BootloaderBackend, InstallRequest, MigrationItem, NvidiaSupport, RtcMode, SystemProbe,
};
use crate::plugins::{ChoicePluginSpec, LoadedScriptPlugin};
use crate::probe::migration_folder_names;

fn which_exists(bin: &str) -> bool {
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

fn write_target_file(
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

fn target_passwd_home(ctx: &MountContext, username: &str) -> Option<String> {
    if ctx.dry_run || username.is_empty() {
        return None;
    }
    let passwd_path = ctx.target_root.join("etc/passwd");
    let content = fs::read_to_string(passwd_path).ok()?;
    for line in content.lines() {
        let mut fields = line.split(':');
        if fields.next() == Some(username) {
            let home = fields.nth(4).unwrap_or("").trim().to_string();
            return Some(home);
        }
    }
    None
}

fn remove_live_user_account(ctx: &MountContext, live_user: &str) {
    if ctx.dry_run {
        let _ = chroot_run(ctx, &["userdel", "-r", live_user], None, false);
        return;
    }
    let Some(home_inside) = target_passwd_home(ctx, live_user) else {
        return;
    };
    let mail_spool = ctx.target_root.join("var/spool/mail").join(live_user);
    if mail_spool.exists() {
        let _ = chroot_run(ctx, &["userdel", "-r", live_user], None, false);
        return;
    }
    // Arch/Parch live images usually lack /var/spool/mail/<live_user>; removing the home
    // directory here avoids a spurious `userdel: ... mail spool ... not found` warning.
    let _ = chroot_run(ctx, &["userdel", live_user], None, false);
    let home_rel = home_inside.trim_start_matches('/');
    if !home_rel.is_empty() && home_rel != "home" && !home_rel.contains("..") {
        let host_home = ctx.target_root.join(home_rel);
        if host_home.exists() {
            let _ = fs::remove_dir_all(host_home);
        }
    }
}

fn upsert_ini_section_keys(
    existing: &str,
    section_header: &str,
    updates: &[(&str, Option<&str>)],
) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_target = false;
    let mut seen_target = false;
    let mut written_keys: Vec<String> = Vec::new();

    let flush_missing = |out: &mut Vec<String>, written: &mut Vec<String>| {
        for (key, val_opt) in updates {
            if let Some(val) = val_opt {
                if !written.iter().any(|w| w.eq_ignore_ascii_case(key)) {
                    out.push(format!("{key}={val}"));
                    written.push((*key).to_string());
                }
            }
        }
    };

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_target {
                flush_missing(&mut out, &mut written_keys);
            }
            in_target = trimmed.eq_ignore_ascii_case(section_header);
            if in_target {
                seen_target = true;
            }
            out.push(line.to_string());
            continue;
        }

        if in_target
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !trimmed.starts_with(';')
        {
            if let Some((raw_key, _)) = trimmed.split_once('=') {
                let key_trim = raw_key.trim();
                if let Some((upd_key, val_opt)) = updates
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key_trim))
                {
                    if let Some(val) = val_opt {
                        if !written_keys.iter().any(|w| w.eq_ignore_ascii_case(upd_key)) {
                            out.push(format!("{upd_key}={val}"));
                            written_keys.push((*upd_key).to_string());
                        }
                    }
                    continue;
                }
            }
        }

        out.push(line.to_string());
    }

    if in_target {
        flush_missing(&mut out, &mut written_keys);
    } else if !seen_target && updates.iter().any(|(_, v)| v.is_some()) {
        if let Some(last) = out.last() {
            if !last.trim().is_empty() {
                out.push(String::new());
            }
        }
        out.push(section_header.to_string());
        flush_missing(&mut out, &mut written_keys);
    }

    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

fn any_target_path_exists(ctx: &MountContext, rel_paths: &[&str]) -> bool {
    rel_paths
        .iter()
        .any(|rel| ctx.target_root.join(rel.trim_start_matches('/')).exists())
}

fn detect_sddm_default_session(ctx: &MountContext) -> Option<String> {
    if ctx.dry_run {
        return None;
    }
    for dir in ["usr/share/wayland-sessions", "usr/share/xsessions"] {
        let p = ctx.target_root.join(dir);
        if let Ok(rd) = fs::read_dir(&p) {
            let mut entries: Vec<String> = rd
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    (name.ends_with(".desktop") && !name.contains("failsafe")).then_some(name)
                })
                .collect();
            entries.sort();
            if let Some(first) = entries.into_iter().next() {
                return Some(first);
            }
        }
    }
    None
}

fn configure_autologin_ini_dropin(
    ctx: &MountContext,
    dropin_rel: &str,
    main_conf_rel: &str,
    extra_dropin_dir: Option<&str>,
    default_session: Option<&str>,
    username: Option<&str>,
) -> Result<()> {
    let dropin_path = ctx.target_root.join(dropin_rel);
    let main_path = ctx.target_root.join(main_conf_rel);

    if let Some(uname) = username {
        let existing = if !ctx.dry_run && dropin_path.is_file() {
            fs::read_to_string(&dropin_path).unwrap_or_default()
        } else {
            String::new()
        };
        let has_session = existing.lines().any(|l| {
            let t = l.trim();
            !t.starts_with('#')
                && !t.starts_with(';')
                && t.split_once('=').is_some_and(|(k, v)| {
                    k.trim().eq_ignore_ascii_case("Session") && !v.trim().is_empty()
                })
        });
        let content = if !has_session {
            if let Some(sess) = default_session {
                upsert_ini_section_keys(
                    &existing,
                    "[Autologin]",
                    &[("User", Some(uname)), ("Session", Some(sess))],
                )
            } else {
                upsert_ini_section_keys(&existing, "[Autologin]", &[("User", Some(uname))])
            }
        } else {
            upsert_ini_section_keys(&existing, "[Autologin]", &[("User", Some(uname))])
        };
        write_target_file(ctx, dropin_rel, &content, None)?;

        if main_path.is_file() {
            let main_existing = fs::read_to_string(&main_path).unwrap_or_default();
            if main_existing
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("[Autologin]"))
            {
                let updated = upsert_ini_section_keys(
                    &main_existing,
                    "[Autologin]",
                    &[("User", Some(uname))],
                );
                write_target_file(ctx, main_conf_rel, &updated, None)?;
            }
        }
    } else {
        if dropin_path.is_file() {
            let existing = fs::read_to_string(&dropin_path).unwrap_or_default();
            let has_other_sections = existing.lines().any(|l| {
                let t = l.trim();
                t.starts_with('[') && t.ends_with(']') && !t.eq_ignore_ascii_case("[Autologin]")
            });
            if has_other_sections {
                let cleaned = upsert_ini_section_keys(
                    &existing,
                    "[Autologin]",
                    &[("User", None), ("Session", None), ("Relogin", None)],
                );
                write_target_file(ctx, dropin_rel, &cleaned, None)?;
            } else {
                remove_target_rel(dropin_rel, ctx);
            }
        } else {
            remove_target_rel(dropin_rel, ctx);
        }

        if let Some(dir_rel) = extra_dropin_dir {
            let dir_path = ctx.target_root.join(dir_rel);
            if !ctx.dry_run && dir_path.is_dir() {
                if let Ok(rd) = fs::read_dir(&dir_path) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("conf") {
                            if let Ok(raw) = fs::read_to_string(&p) {
                                if raw
                                    .lines()
                                    .any(|l| l.trim().eq_ignore_ascii_case("[Autologin]"))
                                {
                                    let rel = format!(
                                        "{}/{}",
                                        dir_rel.trim_end_matches('/'),
                                        entry.file_name().to_string_lossy()
                                    );
                                    let cleaned = upsert_ini_section_keys(
                                        &raw,
                                        "[Autologin]",
                                        &[("User", None), ("Session", None), ("Relogin", None)],
                                    );
                                    write_target_file(ctx, &rel, &cleaned, None)?;
                                }
                            }
                        }
                    }
                }
            }
        }

        if main_path.is_file() {
            let main_existing = fs::read_to_string(&main_path).unwrap_or_default();
            if main_existing
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("[Autologin]"))
            {
                let cleaned = upsert_ini_section_keys(
                    &main_existing,
                    "[Autologin]",
                    &[("User", None), ("Session", None), ("Relogin", None)],
                );
                write_target_file(ctx, main_conf_rel, &cleaned, None)?;
            }
        }
    }
    Ok(())
}

fn configure_display_manager_autologin(
    ctx: &MountContext,
    user: &crate::model::UserConfig,
) -> Result<()> {
    let autologin_user =
        (user.auto_login && !user.username.is_empty()).then_some(user.username.as_str());

    let has_sddm = any_target_path_exists(
        ctx,
        &[
            "usr/bin/sddm",
            "usr/lib/systemd/system/sddm.service",
            "etc/sddm.conf",
            "etc/sddm.conf.d",
        ],
    );
    let has_plasmalogin = any_target_path_exists(
        ctx,
        &[
            "usr/bin/plasmalogin",
            "usr/lib/systemd/system/plasmalogin.service",
            "usr/lib/plasmalogin",
            "etc/plasmalogin.conf",
            "etc/plasmalogin.conf.d",
        ],
    );
    let has_lightdm = any_target_path_exists(
        ctx,
        &[
            "usr/bin/lightdm",
            "usr/lib/systemd/system/lightdm.service",
            "etc/lightdm/lightdm.conf",
            "etc/lightdm",
        ],
    );
    let has_gdm = any_target_path_exists(
        ctx,
        &[
            "usr/bin/gdm",
            "usr/lib/systemd/system/gdm.service",
            "etc/gdm/custom.conf",
            "etc/gdm",
        ],
    );

    if ctx.dry_run && !has_sddm && !has_plasmalogin && !has_lightdm && !has_gdm {
        ctx.log(&format!(
            "[dry-run] Would configure display manager autologin (auto_login={})",
            autologin_user.is_some()
        ));
        return Ok(());
    }

    if has_sddm {
        let sddm_session = detect_sddm_default_session(ctx);
        configure_autologin_ini_dropin(
            ctx,
            "etc/sddm.conf.d/autologin.conf",
            "etc/sddm.conf",
            Some("etc/sddm.conf.d"),
            sddm_session.as_deref(),
            autologin_user,
        )?;
    }

    if has_plasmalogin {
        let plasma_session = ctx
            .target_root
            .join("usr/share/wayland-sessions/plasma.desktop")
            .exists()
            .then_some("plasma.desktop");
        configure_autologin_ini_dropin(
            ctx,
            "etc/plasmalogin.conf.d/autologin.conf",
            "etc/plasmalogin.conf",
            Some("etc/plasmalogin.conf.d"),
            plasma_session,
            autologin_user,
        )?;
    }

    if has_lightdm {
        let lightdm_rel = "etc/lightdm/lightdm.conf";
        let lightdm_path = ctx.target_root.join(lightdm_rel);
        let existing = if !ctx.dry_run && lightdm_path.is_file() {
            fs::read_to_string(&lightdm_path).unwrap_or_default()
        } else {
            String::new()
        };
        let seat_section = if existing
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("[SeatDefaults]"))
            && !existing
                .lines()
                .any(|l| l.trim().eq_ignore_ascii_case("[Seat:*]"))
        {
            "[SeatDefaults]"
        } else {
            "[Seat:*]"
        };

        if let Some(uname) = autologin_user {
            if ctx.dry_run
                || any_target_path_exists(ctx, &["usr/bin/groupadd", "usr/sbin/groupadd"])
            {
                let _ = chroot_run(ctx, &["groupadd", "-f", "-r", "autologin"], None, false);
                let _ = chroot_run(ctx, &["usermod", "-aG", "autologin", uname], None, false);
            }
            let content = upsert_ini_section_keys(
                &existing,
                seat_section,
                &[
                    ("autologin-user", Some(uname)),
                    ("autologin-user-timeout", Some("0")),
                ],
            );
            write_target_file(ctx, lightdm_rel, &content, None)?;
            remove_target_rel("etc/lightdm/lightdm.conf.d/autologin.conf", ctx);
        } else {
            if lightdm_path.is_file() {
                let cleaned = upsert_ini_section_keys(
                    &existing,
                    seat_section,
                    &[
                        ("autologin-user", None),
                        ("autologin-user-timeout", None),
                        ("autologin-session", None),
                    ],
                );
                write_target_file(ctx, lightdm_rel, &cleaned, None)?;
            }
            remove_target_rel("etc/lightdm/lightdm.conf.d/autologin.conf", ctx);
        }
    }

    if has_gdm {
        let gdm_rel = "etc/gdm/custom.conf";
        let gdm_path = ctx.target_root.join(gdm_rel);
        let existing = if !ctx.dry_run && gdm_path.is_file() {
            fs::read_to_string(&gdm_path).unwrap_or_default()
        } else {
            String::new()
        };

        if let Some(uname) = autologin_user {
            let content = upsert_ini_section_keys(
                &existing,
                "[daemon]",
                &[
                    ("AutomaticLoginEnable", Some("True")),
                    ("AutomaticLogin", Some(uname)),
                    ("TimedLoginEnable", None),
                    ("TimedLogin", None),
                    ("TimedLoginDelay", None),
                ],
            );
            write_target_file(ctx, gdm_rel, &content, None)?;
        } else if gdm_path.is_file() {
            let cleaned = upsert_ini_section_keys(
                &existing,
                "[daemon]",
                &[
                    ("AutomaticLoginEnable", Some("False")),
                    ("AutomaticLogin", None),
                    ("TimedLoginEnable", None),
                    ("TimedLogin", None),
                    ("TimedLoginDelay", None),
                ],
            );
            write_target_file(ctx, gdm_rel, &cleaned, None)?;
        }
    }

    Ok(())
}

pub fn configure_users_and_hostname(
    request: &InstallRequest,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    let user = &request.user;
    let hostname = if user.hostname.trim().is_empty() {
        "parch"
    } else {
        user.hostname.trim()
    };

    write_target_file(ctx, "etc/hostname", &format!("{hostname}\n"), None)?;
    write_target_file(
        ctx,
        "etc/hosts",
        &format!("127.0.0.1 localhost\n::1       localhost\n127.0.1.1 {hostname}.localdomain {hostname}\n"),
        None,
    )?;

    let branding = resolve_distro_branding(cfg);
    if !branding.live_user.is_empty() && branding.live_user != user.username {
        remove_live_user_account(ctx, &branding.live_user);
    }

    if !user.username.is_empty() {
        let user_exists = target_passwd_home(ctx, &user.username).is_some();
        let home_existed_before =
            !ctx.dry_run && ctx.target_root.join("home").join(&user.username).is_dir();
        let full_name = user.full_name.trim().to_string();
        if user_exists {
            let mut args = vec![
                "usermod",
                "-aG",
                "wheel,audio,video,storage,optical,network",
                "-s",
                "/bin/bash",
            ];
            if !full_name.is_empty() {
                args.push("-c");
                args.push(&full_name);
            }
            args.push(&user.username);
            chroot_run(ctx, &args, None, true)?;
        } else {
            let mut args = vec![
                "useradd",
                "-m",
                "-G",
                "wheel,audio,video,storage,optical,network",
                "-s",
                "/bin/bash",
            ];
            if !full_name.is_empty() {
                args.push("-c");
                args.push(&full_name);
            }
            args.push(&user.username);
            chroot_run(ctx, &args, None, true)?;

            if home_existed_before && ctx.target_root.join("etc/skel").is_dir() {
                // `useradd -m` skips /etc/skel when /home/<user> already existed (e.g. Refresh);
                // seed missing skel configs cleanly without overwriting kept user files.
                let home_inside = format!("/home/{}", user.username);
                let home_dst = format!("{home_inside}/");
                let owner = format!("{}:{}", user.username, user.username);
                let _ = chroot_run(
                    ctx,
                    &["rsync", "-a", "--ignore-existing", "/etc/skel/", &home_dst],
                    None,
                    false,
                );
                let _ = chroot_run(ctx, &["chown", "-R", &owner, &home_inside], None, false);
            }
        }

        if !user.password.is_empty() {
            let line = format!("{}:{}\n", user.username, user.password);
            chroot_run(ctx, &["chpasswd"], Some(&line), true)?;
        }
    }

    // Standard Arch desktop security model: user has sudo via wheel, root account is locked.
    let _ = chroot_run(ctx, &["passwd", "-l", "root"], None, false);
    write_target_file(
        ctx,
        "etc/sudoers.d/10-wheel",
        "%wheel ALL=(ALL:ALL) ALL\n",
        Some(0o440),
    )?;

    configure_display_manager_autologin(ctx, user)?;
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

pub fn migrate_user_data(request: &InstallRequest, ctx: &MountContext) -> Result<()> {
    let parch = &request.parch;
    let Some(cand) = &parch.migration_candidate else {
        return Ok(());
    };
    if !parch.enable_migration
        || parch.migration_items.is_empty()
        || request.user.username.is_empty()
    {
        return Ok(());
    }

    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would migrate {} item(s) from {}:{} ({}) -> /home/{}",
            parch.migration_items.len(),
            cand.os_name,
            cand.username,
            cand.partition,
            request.user.username
        ));
        return Ok(());
    }

    let existing_mnt = ctx
        .run(
            "findmnt",
            &["-n", "--first-only", "-o", "TARGET", &cand.partition],
            None,
            false,
        )
        .ok()
        .and_then(|o| {
            o.stdout
                .lines()
                .next()
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let cand_fs = ctx
        .run(
            "blkid",
            &["-o", "value", "-s", "TYPE", &cand.partition],
            None,
            false,
        )
        .ok()
        .map(|o| o.stdout.trim().to_ascii_lowercase())
        .unwrap_or_default();

    let mut mounted_here = false;
    let mount_dir = if let Some(existing) = existing_mnt.as_deref().filter(|_| cand_fs != "btrfs") {
        std::path::PathBuf::from(existing)
    } else {
        let mdir = Path::new("/run/parch-migrate-src");
        let mnt_s = mdir.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&mnt_s], None, false);
        fs::create_dir_all(mdir)?;
        let ro_opts = if cand_fs == "btrfs" {
            "ro,subvolid=5"
        } else {
            "ro"
        };
        let ro_res = ctx.run(
            "mount",
            &["-o", ro_opts, &cand.partition, &mnt_s],
            None,
            false,
        )?;
        if ro_res.code == 0
            || (cand_fs == "btrfs"
                && existing_mnt.is_some()
                && ctx
                    .run(
                        "mount",
                        &["-o", "subvolid=5", &cand.partition, &mnt_s],
                        None,
                        false,
                    )
                    .is_ok_and(|o| o.code == 0))
        {
            mounted_here = true;
            mdir.to_path_buf()
        } else {
            let ntfs_res = ctx.run(
                "mount",
                &["-t", "ntfs-3g", "-o", "ro", &cand.partition, &mnt_s],
                None,
                false,
            )?;
            if ntfs_res.code == 0 {
                mounted_here = true;
                mdir.to_path_buf()
            } else {
                ctx.log(&format!(
                    "Warning: could not mount {} read-only for data migration; skipping migration safely.",
                    cand.partition
                ));
                return Ok(());
            }
        }
    };

    let src_home = if cand.os_name == "Windows" {
        mount_dir.join("Users").join(&cand.username)
    } else {
        let regular = mount_dir.join("home").join(&cand.username);
        let btrfs_home = mount_dir.join("@home").join(&cand.username);
        if regular.is_dir() {
            regular
        } else if btrfs_home.is_dir() {
            btrfs_home
        } else {
            mount_dir.join(&cand.username)
        }
    };

    let target_home = ctx.target_root.join("home").join(&request.user.username);
    if src_home.is_dir() {
        for item in &parch.migration_items {
            if *item == MigrationItem::Bookmarks {
                for (srel, drel) in [
                    (
                        ".config/google-chrome/Default/Bookmarks",
                        ".config/google-chrome/Default/Bookmarks",
                    ),
                    (
                        ".config/chromium/Default/Bookmarks",
                        ".config/chromium/Default/Bookmarks",
                    ),
                    (
                        "AppData/Local/Google/Chrome/User Data/Default/Bookmarks",
                        ".config/google-chrome/Default/Bookmarks",
                    ),
                    (
                        "AppData/Local/Microsoft/Edge/User Data/Default/Bookmarks",
                        ".config/chromium/Default/Bookmarks",
                    ),
                    (
                        "AppData/Local/BraveSoftware/Brave-Browser/User Data/Default/Bookmarks",
                        ".config/BraveSoftware/Brave-Browser/Default/Bookmarks",
                    ),
                ] {
                    let s = src_home.join(srel);
                    if s.is_file() {
                        let d = target_home.join(drel);
                        if let Some(p) = d.parent() {
                            let _ = fs::create_dir_all(p);
                        }
                        let _ = fs::copy(&s, &d);
                    }
                }
                for ff_rel in [".mozilla/firefox", "AppData/Roaming/Mozilla/Firefox"] {
                    let ff_src = src_home.join(ff_rel);
                    if ff_src.is_dir() {
                        let ff_dst = target_home.join(".mozilla/firefox");
                        let _ = fs::create_dir_all(&ff_dst);
                        let s_arg = format!("{}/", ff_src.display());
                        let d_arg = format!("{}/", ff_dst.display());
                        let _ = ctx.run(
                            "rsync",
                            &["-a", "--safe-links", &s_arg, &d_arg],
                            None,
                            false,
                        );
                    }
                }
                continue;
            }
            let dest_name = migration_folder_names(*item)
                .first()
                .copied()
                .unwrap_or("Documents");
            for folder in migration_folder_names(*item) {
                let sdir = src_home.join(folder);
                if sdir.is_dir() && fs::read_dir(&sdir).is_ok() {
                    let ddir = target_home.join(dest_name);
                    let _ = fs::create_dir_all(&ddir);
                    let s_arg = format!("{}/", sdir.display());
                    let d_arg = format!("{}/", ddir.display());
                    let _ = ctx.run(
                        "rsync",
                        &[
                            "-rt",
                            "--safe-links",
                            "--exclude=desktop.ini",
                            "--exclude=Thumbs.db",
                            "--exclude=NTUSER*",
                            &s_arg,
                            &d_arg,
                        ],
                        None,
                        false,
                    );
                    break;
                }
            }
        }
        let owner = format!("{}:{}", request.user.username, request.user.username);
        let h_inside = format!("/home/{}", request.user.username);
        let _ = chroot_run(ctx, &["chown", "-R", &owner, &h_inside], None, false);
    }

    if mounted_here {
        let mnt_s = mount_dir.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&mnt_s], None, false);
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

pub fn configure_parch_tuning(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    let parch = &request.parch;

    let use_localtime = match parch.rtc_mode {
        RtcMode::Localtime => true,
        RtcMode::Utc => false,
        RtcMode::Auto => probe.windows_detected,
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

fn resolve_nvidia_driver_packages_for_kernels(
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
fn resolve_nvidia_driver_packages(base_pkgs: &[String], multilib_ok: bool) -> Vec<String> {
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

fn configured_plymouth_packages(cfg: &Value) -> Vec<String> {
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

fn resolve_target_plymouth_theme(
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

fn configure_target_plymouth(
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

fn render_mkinitcpio_conf(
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
            let mut existing: Vec<String> = trimmed["MODULES=(".len()..]
                .trim_end_matches(')')
                .split_whitespace()
                .map(str::to_string)
                .collect();
            for m in nvidia_modules {
                if !existing.contains(m) {
                    existing.push(m.clone());
                }
            }
            out.push(format!("MODULES=({})", existing.join(" ")));
        } else if trimmed.starts_with("HOOKS=(") {
            let mut existing: Vec<String> = line.trim_start()["HOOKS=(".len()..]
                .trim_end_matches(')')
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
            // Ensure `keyboard` precedes `encrypt` so passphrase entry works in early userspace
            if let (Some(enc_idx), Some(kb_idx)) = (
                existing.iter().position(|x| x == "encrypt"),
                existing.iter().position(|x| x == "keyboard"),
            ) {
                if kb_idx > enc_idx {
                    let kb = existing.remove(kb_idx);
                    existing.insert(enc_idx, kb);
                }
            }
            out.push(format!("HOOKS=({})", existing.join(" ")));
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

fn has_other_efi_bootloader(ctx: &MountContext) -> bool {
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

fn os_prober_output_has_other_os(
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
        "/run/parch-probe-other-btrfs-{}",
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
                .is_ok_and(|o| o.status.success())
                || Command::new("mount")
                    .args(["-o", "subvol=@", &part.path, &mnt_s])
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

fn resolve_refind_timeout(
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

fn resolve_grub_timeout(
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

fn render_refind_conf_with_timeout(raw: &str, timeout_s: i64) -> String {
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

fn is_target_package_installed(ctx: &MountContext, pkg: &str) -> bool {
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

fn remove_target_packages_if_installed(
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

mnt_dir="/run/parch-btrfs-prober.$$"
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

fn render_grub_default_config(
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
fn install_grub(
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
        let tmp_mnt = Path::new("/run/parch-boot-clone");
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
        let tmp_mnt = Path::new("/run/parch-esp-clone");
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
                match ctx.run(
                    "rsync",
                    &["-a", "--delete", &src_arg, &dst_arg],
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
        let answer = request.plugin_answers.get(pid).cloned().unwrap_or_default();
        if ctx.dry_run && !loaded.manifest.supports_dry_run {
            ctx.log(&format!(
                "[dry-run] Would run script plugin '{pid}' ({})",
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
            let payload = serde_json::to_string(&answer)?;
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

fn remove_target_rel(rel: &str, ctx: &MountContext) {
    let clean = rel.trim_start_matches('/');
    if clean.is_empty() {
        return;
    }
    if ctx.dry_run {
        ctx.log(&format!("[dry-run] Would remove /{clean}"));
        return;
    }
    let tp = ctx.target_root.join(clean);
    if tp.is_dir() && !tp.is_symlink() {
        let _ = fs::remove_dir_all(&tp);
    } else if tp.exists() || tp.is_symlink() {
        let _ = fs::remove_file(&tp);
    }
}

fn move_target_rel(src: &str, dst: &str, ctx: &MountContext) -> Result<()> {
    let sc = src.trim_start_matches('/');
    let dc = dst.trim_start_matches('/');
    if sc.is_empty() || dc.is_empty() {
        return Ok(());
    }
    if ctx.dry_run {
        ctx.log(&format!("[dry-run] Would move /{sc} -> /{dc}"));
        return Ok(());
    }
    let sp = ctx.target_root.join(sc);
    let dp = ctx.target_root.join(dc);
    if sp.exists() || sp.is_symlink() {
        if let Some(p) = dp.parent() {
            fs::create_dir_all(p)?;
        }
        fs::rename(&sp, &dp)?;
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
                "lvm2",
                "mdadm",
                "os-prober",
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
            let installed: Vec<String> = remove_pkgs
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty() && is_target_package_installed(ctx, p))
                .map(str::to_string)
                .collect();
            if !installed.is_empty() {
                let mut batch_args = Vec::with_capacity(3 + installed.len());
                batch_args.extend(["pacman", "-Rns", "--noconfirm"]);
                batch_args.extend(installed.iter().map(String::as_str));
                if chroot_run(ctx, &batch_args, None, false)
                    .map(|o| o.code != 0)
                    .unwrap_or(true)
                {
                    for pkg in &installed {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_target_passwd_home_parses_exact_username() {
        let tmp = std::env::temp_dir().join(format!("parch_passwd_test_{}", std::process::id()));
        let etc_dir = tmp.join("etc");
        fs::create_dir_all(&etc_dir).expect("test operation failed");
        fs::write(
            etc_dir.join("passwd"),
            "root:x:0:0::/root:/bin/bash\n\
             liveuser:x:1000:1000:Live User:/home/liveuser:/bin/bash\n\
             alice:x:1001:1001::/home/alice:/bin/bash\n",
        )
        .expect("test operation failed");

        let ctx = MountContext::new(tmp.clone(), false, |_| {});
        assert_eq!(
            target_passwd_home(&ctx, "liveuser").as_deref(),
            Some("/home/liveuser")
        );
        assert_eq!(
            target_passwd_home(&ctx, "alice").as_deref(),
            Some("/home/alice")
        );
        assert_eq!(target_passwd_home(&ctx, "a"), None);
        assert_eq!(target_passwd_home(&ctx, "nonexistent"), None);

        let dry_ctx = MountContext::new(tmp.clone(), true, |_| {});
        assert_eq!(target_passwd_home(&dry_ctx, "liveuser"), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_has_other_efi_bootloader_single_vs_dual_boot() {
        let tmp = std::env::temp_dir().join(format!("parch_efi_detect_{}", std::process::id()));
        let efi_root = tmp.join("boot/efi/EFI");
        fs::create_dir_all(efi_root.join("refind")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("BOOT")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("tools")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("Linux")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("HP")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("UpdateCapsule")).expect("test operation failed");

        let ctx = MountContext::new(tmp.clone(), false, |_| {});
        assert!(!has_other_efi_bootloader(&ctx));

        fs::create_dir_all(efi_root.join("Microsoft")).expect("test operation failed");
        assert!(has_other_efi_bootloader(&ctx));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_os_prober_output_filters_target_and_live_usb() {
        let req = InstallRequest {
            storage: crate::model::StoragePlan {
                mode: crate::model::PartitionMode::Erase,
                target_disk: "/dev/vda".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let prepared = PreparedTarget {
            efi_partition: "/dev/vda1".into(),
            root_partition: "/dev/vda2".into(),
            ..Default::default()
        };
        let probe = SystemProbe {
            disks: vec![crate::model::DiskInfo {
                path: "/dev/sdb".into(),
                is_live_media: true,
                ..Default::default()
            }],
            ..Default::default()
        };

        let single_out = "\
/dev/vda2:Parch Linux:Parch:linux
/dev/vda1@/EFI/refind/refind_x64.efi:rEFInd:rEFInd:efi
/dev/sdb1@/EFI/BOOT/bootx64.efi:LiveUSB:LiveUSB:efi
/dev/sr0@/EFI/systemd/systemd-bootx64.efi:LiveCD:LiveCD:efi
/dev/loop0:ParchLive:Parch:linux
";
        assert!(!os_prober_output_has_other_os(
            single_out, &req, &prepared, &probe
        ));

        let req_refresh = InstallRequest {
            storage: crate::model::StoragePlan {
                mode: crate::model::PartitionMode::Refresh,
                ..Default::default()
            },
            ..Default::default()
        };
        let dual_same_esp = "\
/dev/vda2:Parch Linux:Parch:linux
/dev/vda1@/EFI/Microsoft/Boot/bootmgfw.efi:Windows Boot Manager:Windows:efi
";
        assert!(os_prober_output_has_other_os(
            dual_same_esp,
            &req_refresh,
            &prepared,
            &probe
        ));

        let dual_other_disk = "/dev/nvme0n1p2:Ubuntu 24.04 LTS:Ubuntu:linux\n";
        assert!(os_prober_output_has_other_os(
            dual_other_disk,
            &req,
            &prepared,
            &probe
        ));
    }

    #[test]
    fn test_resolve_refind_timeout_single_vs_dual_boot() {
        let tmp = std::env::temp_dir().join(format!("parch_refind_to_{}", std::process::id()));
        let efi_root = tmp.join("boot/efi/EFI");
        fs::create_dir_all(efi_root.join("refind")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("BOOT")).expect("test operation failed");

        let prepared = PreparedTarget {
            efi_partition: "/dev/vda1".into(),
            root_partition: "/dev/vda2".into(),
            ..Default::default()
        };
        let mut req = InstallRequest::default();
        req.storage.mode = crate::model::PartitionMode::Erase;
        let probe = SystemProbe::default();
        let ctx = MountContext::new(tmp.clone(), false, |_| {});

        assert_eq!(resolve_refind_timeout(5, &req, &probe, &prepared, &ctx), -1);

        fs::create_dir_all(efi_root.join("Microsoft")).expect("test operation failed");
        assert_eq!(resolve_refind_timeout(5, &req, &probe, &prepared, &ctx), 5);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_grub_timeout_and_render_grub_default() {
        let tmp = std::env::temp_dir().join(format!("parch_grub_to_{}", std::process::id()));
        let efi_root = tmp.join("boot/efi/EFI");
        fs::create_dir_all(efi_root.join("Parch")).expect("test operation failed");
        fs::create_dir_all(efi_root.join("BOOT")).expect("test operation failed");

        let prepared = PreparedTarget {
            efi_partition: "/dev/vda1".into(),
            root_partition: "/dev/vda2".into(),
            ..Default::default()
        };
        let req = InstallRequest {
            storage: crate::model::StoragePlan {
                mode: crate::model::PartitionMode::Erase,
                ..Default::default()
            },
            ..Default::default()
        };
        let probe = SystemProbe::default();
        let ctx = MountContext::new(tmp.clone(), false, |_| {});

        assert_eq!(resolve_grub_timeout(5, &req, &probe, &prepared, &ctx), 0);

        fs::create_dir_all(efi_root.join("Microsoft")).expect("test operation failed");
        assert_eq!(resolve_grub_timeout(5, &req, &probe, &prepared, &ctx), 5);

        let raw = "GRUB_DEFAULT=0\nGRUB_TIMEOUT=5\nGRUB_TIMEOUT_STYLE=menu\nGRUB_CMDLINE_LINUX_DEFAULT=\"quiet\"\n#GRUB_ENABLE_CRYPTODISK=y\n#GRUB_DISABLE_OS_PROBER=false\n";
        let single_rendered = render_grub_default_config(raw, "quiet splash", 0, false, &[]);
        assert!(single_rendered.contains("GRUB_TIMEOUT=0\n"));
        assert!(single_rendered.contains("GRUB_TIMEOUT_STYLE=hidden\n"));
        assert!(single_rendered.contains("GRUB_DISABLE_OS_PROBER=false\n"));
        assert!(single_rendered.contains("#GRUB_ENABLE_CRYPTODISK=y\n"));

        let dual_luks_rendered = render_grub_default_config(raw, "quiet splash", 5, true, &[]);
        assert!(dual_luks_rendered.contains("GRUB_TIMEOUT=5\n"));
        assert!(dual_luks_rendered.contains("GRUB_TIMEOUT_STYLE=menu\n"));
        assert!(dual_luks_rendered.contains("GRUB_DISABLE_OS_PROBER=false\n"));
        assert!(dual_luks_rendered.contains("\nGRUB_ENABLE_CRYPTODISK=y\n"));

        let raid_lvm_rendered = render_grub_default_config(
            "GRUB_PRELOAD_MODULES=\"part_gpt part_msdos\"\n",
            "quiet",
            5,
            false,
            &["mdraid1x", "lvm"],
        );
        assert!(raid_lvm_rendered
            .contains("GRUB_PRELOAD_MODULES=\"part_gpt part_msdos mdraid1x lvm\"\n"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_configured_plymouth_packages_and_theme_resolution() {
        let cfg = crate::config::load_config(None).expect("test operation failed");
        let pkgs = configured_plymouth_packages(&cfg);
        assert!(pkgs.contains(&"plymouth".to_string()));
        assert!(pkgs.contains(&"parch-plymouth-waves".to_string()));

        let tmp = std::env::temp_dir().join(format!("parch_ply_res_{}", std::process::id()));
        let themes = tmp.join("usr/share/plymouth/themes");
        fs::create_dir_all(themes.join("parch-waves")).expect("test operation failed");
        assert_eq!(
            resolve_target_plymouth_theme(&cfg, &themes, &pkgs).as_deref(),
            Some("parch-waves")
        );

        let custom_cfg: Value = r#"
            [parch]
            plymouth_packages = ["parch-plymouth-custom"]
            plymouth_theme = "missing"
        "#
        .parse()
        .expect("test operation failed");
        fs::create_dir_all(themes.join("parch-custom")).expect("test operation failed");
        let custom_pkgs = configured_plymouth_packages(&custom_cfg);
        assert_eq!(
            resolve_target_plymouth_theme(&custom_cfg, &themes, &custom_pkgs).as_deref(),
            Some("parch-custom")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_render_mkinitcpio_conf_plymouth_and_encrypt_ordering() {
        let raw = "MODULES=()\nHOOKS=(base udev modconf kms memdisk archiso archiso_loop_mnt block filesystems keyboard)\n";
        let rendered = render_mkinitcpio_conf(raw, &[], &["encrypt", "lvm2"], true);
        assert!(!rendered.contains("memdisk"));
        assert!(!rendered.contains("archiso"));
        assert!(rendered.contains(
            "HOOKS=(base udev modconf kms block plymouth keyboard encrypt lvm2 filesystems)"
        ));

        let raid_rendered =
            render_mkinitcpio_conf(raw, &[], &["mdadm_udev", "encrypt", "lvm2", "resume"], true);
        assert!(
            raid_rendered.contains(
                "HOOKS=(base udev modconf kms block plymouth mdadm_udev keyboard encrypt lvm2 filesystems resume)"
            ),
            "unexpected raid hooks: {raid_rendered}"
        );
    }

    #[test]
    fn test_configure_target_plymouth_writes_theme_and_respects_disable() {
        let tmp = std::env::temp_dir().join(format!("parch_ply_cfg_{}", std::process::id()));
        fs::create_dir_all(tmp.join("usr/bin")).expect("test operation failed");
        fs::write(tmp.join("usr/bin/plymouth"), b"").expect("test operation failed");
        fs::create_dir_all(tmp.join("usr/share/plymouth/themes/parch-waves"))
            .expect("test operation failed");
        fs::create_dir_all(tmp.join("etc/plymouth")).expect("test operation failed");
        fs::write(
            tmp.join("etc/plymouth/plymouthd.conf"),
            "[Daemon]\nTheme=spinner\nShowDelay=0\n",
        )
        .expect("test operation failed");

        let cfg = crate::config::load_config(None).expect("test operation failed");
        let req = InstallRequest::default();
        let probe = SystemProbe::default();
        let ctx = MountContext::new(tmp.clone(), false, |_| {});

        assert!(configure_target_plymouth(&req, &probe, &cfg, &ctx).expect("test operation failed"));
        let ply_conf = fs::read_to_string(tmp.join("etc/plymouth/plymouthd.conf"))
            .expect("test operation failed");
        assert!(ply_conf.contains("Theme=parch-waves"));
        assert!(ply_conf.contains("ShowDelay=0"));
        assert!(!ply_conf.contains("Theme=spinner"));

        let disabled_cfg: Value = "[parch]\nplymouth_enabled = false\n"
            .parse()
            .expect("test operation failed");
        assert!(
            !configure_target_plymouth(&req, &probe, &disabled_cfg, &ctx)
                .expect("test operation failed")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_configure_bootloader_removes_opposite_bootloader_packages() {
        let cfg = crate::config::load_config(None).expect("test operation failed");
        let prepared = PreparedTarget {
            efi_partition: "/dev/vda1".into(),
            root_partition: "/dev/vda2".into(),
            ..Default::default()
        };
        let probe = SystemProbe {
            is_uefi: true,
            ..Default::default()
        };
        let nv = NvidiaMeta::default();

        // Case 1: rEFInd removes unused GRUB packages
        let mut req_refind = InstallRequest::default();
        req_refind.parch.bootloader = BootloaderBackend::Refind;
        let logs_refind = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs_rc = std::sync::Arc::clone(&logs_refind);
        let ctx_r = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-refind-rm"),
            true,
            move |l| {
                logs_rc
                    .lock()
                    .expect("test operation failed")
                    .push(l.to_string());
            },
        );
        configure_mkinitcpio_and_bootloader(&req_refind, &probe, &prepared, &cfg, &nv, &ctx_r)
            .expect("test operation failed");
        let out_r = logs_refind
            .lock()
            .expect("test operation failed")
            .join("\n");
        assert!(out_r.contains(
            "Would remove unused GRUB packages if installed: parch-grub, parch-grub-theme, grub"
        ));

        // Case 2: GRUB removes unused rEFInd packages
        let mut req_grub = InstallRequest::default();
        req_grub.parch.bootloader = BootloaderBackend::Grub;
        let logs_grub = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs_gc = std::sync::Arc::clone(&logs_grub);
        let ctx_g = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-grub-rm"),
            true,
            move |l| {
                logs_gc
                    .lock()
                    .expect("test operation failed")
                    .push(l.to_string());
            },
        );
        configure_mkinitcpio_and_bootloader(&req_grub, &probe, &prepared, &cfg, &nv, &ctx_g)
            .expect("test operation failed");
        let out_g = logs_grub.lock().expect("test operation failed").join("\n");
        assert!(out_g.contains("--bootloader-id=Parch"));
        assert!(out_g
            .contains("Would remove unused rEFInd packages if installed: parch-refind, refind"));
    }

    #[test]
    fn test_grub_follows_host_uefi_and_legacy_bios() {
        let cfg = crate::config::load_config(None).expect("test operation failed");
        let nv = NvidiaMeta::default();
        let prepared = PreparedTarget {
            efi_partition: "/dev/vda1".into(),
            root_partition: "/dev/vda2".into(),
            ..Default::default()
        };

        // Case 1: Host booted UEFI -> GRUB installs strictly in UEFI mode even if grub_mode differs
        let probe_uefi = SystemProbe {
            is_uefi: true,
            ..Default::default()
        };
        let mut req_uefi = InstallRequest::default();
        req_uefi.parch.bootloader = BootloaderBackend::Grub;
        req_uefi.parch.grub_mode = crate::model::GrubMode::Bios;
        req_uefi.storage.target_disk = "/dev/vda".into();
        let logs_uefi = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs_uc = std::sync::Arc::clone(&logs_uefi);
        let ctx_u = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-grub-uefi"),
            true,
            move |l| {
                logs_uc
                    .lock()
                    .expect("test operation failed")
                    .push(l.to_string());
            },
        );
        configure_mkinitcpio_and_bootloader(&req_uefi, &probe_uefi, &prepared, &cfg, &nv, &ctx_u)
            .expect("test operation failed");
        let out_u = logs_uefi.lock().expect("test operation failed").join("\n");
        assert!(
            out_u.contains(
                "grub-install --target=x86_64-efi --efi-directory=/boot/efi --bootloader-id=Parch --recheck"
            ),
            "expected x86_64-efi on UEFI host: {out_u}"
        );

        // Case 2: Host booted Legacy BIOS -> GRUB and rEFInd fallback both install strictly in Legacy BIOS mode
        let probe_bios = SystemProbe {
            is_uefi: false,
            ..Default::default()
        };
        let mut req_bios = InstallRequest::default();
        req_bios.parch.bootloader = BootloaderBackend::Grub;
        req_bios.parch.grub_mode = crate::model::GrubMode::Uefi;
        req_bios.storage.target_disk = "/dev/vda".into();
        let logs_bios = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs_bc = std::sync::Arc::clone(&logs_bios);
        let ctx_b = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-grub-bios"),
            true,
            move |l| {
                logs_bc
                    .lock()
                    .expect("test operation failed")
                    .push(l.to_string());
            },
        );
        configure_mkinitcpio_and_bootloader(&req_bios, &probe_bios, &prepared, &cfg, &nv, &ctx_b)
            .expect("test operation failed");
        let out_b = logs_bios.lock().expect("test operation failed").join("\n");
        assert!(
            out_b.contains("grub-install --target=i386-pc --recheck /dev/vda"),
            "expected i386-pc on Legacy BIOS host: {out_b}"
        );
    }

    #[test]
    fn test_resolve_nvidia_driver_packages_sync_and_multilib() {
        let base = vec![
            "nvidia-open".to_string(),
            "nvidia-utils".to_string(),
            "lib32-nvidia-utils".to_string(),
            "egl-wayland".to_string(),
            "nvidia-prime".to_string(),
        ];

        assert_eq!(
            resolve_nvidia_driver_packages(&base, true),
            vec![
                "nvidia-open",
                "nvidia-utils",
                "lib32-nvidia-utils",
                "egl-wayland",
                "nvidia-prime",
                "linux",
            ]
        );

        assert_eq!(
            resolve_nvidia_driver_packages(&base, false),
            vec![
                "nvidia-open",
                "nvidia-utils",
                "egl-wayland",
                "nvidia-prime",
                "linux"
            ]
        );

        assert_eq!(
            resolve_nvidia_driver_packages_for_kernels(&base, false, &["linux-lts".to_string()]),
            vec![
                "nvidia-open-lts",
                "nvidia-utils",
                "egl-wayland",
                "nvidia-prime",
                "linux-lts",
            ]
        );

        assert_eq!(
            resolve_nvidia_driver_packages_for_kernels(&base, false, &["linux-zen".to_string()]),
            vec![
                "nvidia-open-dkms",
                "nvidia-utils",
                "egl-wayland",
                "nvidia-prime",
                "linux-zen",
                "linux-zen-headers",
            ]
        );

        assert_eq!(
            resolve_nvidia_driver_packages_for_kernels(
                &base,
                false,
                &["linux".to_string(), "linux-lts".to_string()],
            ),
            vec![
                "nvidia-open-dkms",
                "nvidia-utils",
                "egl-wayland",
                "nvidia-prime",
                "linux",
                "linux-headers",
                "linux-lts",
                "linux-lts-headers",
            ]
        );
    }

    #[test]
    fn test_offline_run_online_updates_initializes_keyring() {
        let mut req = InstallRequest::default();
        req.parch.online_mode = false;
        let probe = SystemProbe {
            internet_connected: false,
            ..Default::default()
        };
        let cfg = Value::Table(toml::map::Map::new());
        let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let logs_c = std::sync::Arc::clone(&logs);
        let ctx = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-offline-keyring"),
            true,
            move |l| {
                logs_c
                    .lock()
                    .expect("test operation failed")
                    .push(l.to_string());
            },
        );
        run_online_updates(&req, &probe, &cfg, &ctx).expect("test operation failed");
        let joined = logs.lock().expect("test operation failed").join("\n");
        assert!(
            joined.contains("pacman-key --init") && joined.contains("pacman-key --populate"),
            "expected keyring init even during offline install: {joined}"
        );
    }

    #[test]
    fn test_autologin_sddm_plasmalogin_lightdm_and_gdm() {
        let base_tmp =
            std::env::temp_dir().join(format!("parch_dm_autologin_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base_tmp);

        // 1. Plasma Login Manager (existing liveuser drop-in)
        let plasma_root = base_tmp.join("plasma");
        fs::create_dir_all(plasma_root.join("etc/plasmalogin.conf.d"))
            .expect("test operation failed");
        fs::write(
            plasma_root.join("etc/plasmalogin.conf"),
            "[Users]\nMinimumUid=100\nMaximumUid=60000\n",
        )
        .expect("test operation failed");
        fs::write(
            plasma_root.join("etc/plasmalogin.conf.d/autologin.conf"),
            "[Autologin]\nUser=liveuser\nSession=plasma.desktop\nRelogin=false\n\n[Users]\nMinimumUid=100\n",
        )
        .expect("test operation failed");
        let ctx_p = MountContext::new(plasma_root.clone(), false, |_| {});
        let user_on = crate::model::UserConfig {
            username: "alireza".into(),
            auto_login: true,
            ..Default::default()
        };
        configure_display_manager_autologin(&ctx_p, &user_on).expect("test operation failed");
        let plasma_enabled =
            fs::read_to_string(plasma_root.join("etc/plasmalogin.conf.d/autologin.conf"))
                .expect("test operation failed");
        assert!(plasma_enabled.contains("User=alireza"));
        assert!(plasma_enabled.contains("Session=plasma.desktop"));
        assert!(!plasma_enabled.contains("liveuser"));

        let user_off = crate::model::UserConfig {
            username: "alireza".into(),
            auto_login: false,
            ..Default::default()
        };
        configure_display_manager_autologin(&ctx_p, &user_off).expect("test operation failed");
        let plasma_disabled =
            fs::read_to_string(plasma_root.join("etc/plasmalogin.conf.d/autologin.conf"))
                .expect("test operation failed");
        assert!(!plasma_disabled.contains("User="));
        assert!(plasma_disabled.contains("MinimumUid=100"));

        // 2. LightDM (preserve greeter-session/user-session while toggling autologin-user)
        let lightdm_root = base_tmp.join("lightdm");
        fs::create_dir_all(lightdm_root.join("etc/lightdm")).expect("test operation failed");
        fs::write(
            lightdm_root.join("etc/lightdm/lightdm.conf"),
            "[Seat:*]\ngreeter-session=lightdm-slick-greeter\nuser-session=xfce\nautologin-user=liveuser\nautologin-user-timeout=0\nautologin-session=xfce\n",
        )
        .expect("test operation failed");
        let ctx_l = MountContext::new(lightdm_root.clone(), false, |_| {});
        configure_display_manager_autologin(&ctx_l, &user_on).expect("test operation failed");
        let ldm_on = fs::read_to_string(lightdm_root.join("etc/lightdm/lightdm.conf"))
            .expect("test operation failed");
        assert!(ldm_on.contains("autologin-user=alireza"));
        assert!(ldm_on.contains("greeter-session=lightdm-slick-greeter"));
        assert!(ldm_on.contains("autologin-session=xfce"));

        configure_display_manager_autologin(&ctx_l, &user_off).expect("test operation failed");
        let ldm_off = fs::read_to_string(lightdm_root.join("etc/lightdm/lightdm.conf"))
            .expect("test operation failed");
        assert!(!ldm_off.contains("autologin-user="));
        assert!(ldm_off.contains("greeter-session=lightdm-slick-greeter"));
        assert!(ldm_off.contains("user-session=xfce"));

        // 3. GDM (update [daemon] and clear live TimedLogin)
        let gdm_root = base_tmp.join("gdm");
        fs::create_dir_all(gdm_root.join("etc/gdm")).expect("test operation failed");
        fs::write(
            gdm_root.join("etc/gdm/custom.conf"),
            "[daemon]\nAutomaticLoginEnable=true\nAutomaticLogin=liveuser\nTimedLoginEnable=true\nTimedLogin=liveuser\nTimedLoginDelay=1\nWaylandEnable=true\n\n[security]\n",
        )
        .expect("test operation failed");
        let ctx_g = MountContext::new(gdm_root.clone(), false, |_| {});
        configure_display_manager_autologin(&ctx_g, &user_on).expect("test operation failed");
        let gdm_on = fs::read_to_string(gdm_root.join("etc/gdm/custom.conf"))
            .expect("test operation failed");
        assert!(gdm_on.contains("AutomaticLoginEnable=True"));
        assert!(gdm_on.contains("AutomaticLogin=alireza"));
        assert!(!gdm_on.contains("liveuser"));
        assert!(gdm_on.contains("WaylandEnable=true"));
        assert!(gdm_on.contains("[security]"));

        configure_display_manager_autologin(&ctx_g, &user_off).expect("test operation failed");
        let gdm_off = fs::read_to_string(gdm_root.join("etc/gdm/custom.conf"))
            .expect("test operation failed");
        assert!(gdm_off.contains("AutomaticLoginEnable=False"));
        assert!(!gdm_off.contains("AutomaticLogin="));
        assert!(gdm_off.contains("WaylandEnable=true"));

        // 4. SDDM (creates/updates drop-in, removes when disabled)
        let sddm_root = base_tmp.join("sddm");
        fs::create_dir_all(sddm_root.join("etc/sddm.conf.d")).expect("test operation failed");
        let ctx_s = MountContext::new(sddm_root.clone(), false, |_| {});
        configure_display_manager_autologin(&ctx_s, &user_on).expect("test operation failed");
        let sddm_on = fs::read_to_string(sddm_root.join("etc/sddm.conf.d/autologin.conf"))
            .expect("test operation failed");
        assert!(sddm_on.contains("[Autologin]"));
        assert!(sddm_on.contains("User=alireza"));
        configure_display_manager_autologin(&ctx_s, &user_off).expect("test operation failed");
        assert!(!sddm_root.join("etc/sddm.conf.d/autologin.conf").exists());

        let _ = fs::remove_dir_all(&base_tmp);
    }
}
