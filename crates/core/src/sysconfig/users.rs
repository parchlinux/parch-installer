use eyre::{bail, Result};
use std::fs;
use std::path::Path;
use toml::Value;

use super::{chroot_run, remove_target_rel, write_target_file};
use crate::config::resolve_distro_branding;
use crate::disk::MountContext;
use crate::model::{InstallRequest, MigrationItem};
use crate::probe::migration_folder_names;

pub(super) fn target_passwd_home(ctx: &MountContext, username: &str) -> Option<String> {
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
    let _ = chroot_run(ctx, &["userdel", "--", live_user], None, false);
    let home_rel = home_inside.trim_matches('/');
    if !home_rel.is_empty() && home_rel != "home" && home_rel != "root" && !home_rel.contains("..")
    {
        let host_home = ctx.target_root.join(home_rel);
        if host_home.exists() && !host_home.is_symlink() {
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

pub(super) fn configure_display_manager_autologin(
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
                    ("AutomaticLoginEnable", Some("true")),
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
                    ("AutomaticLoginEnable", Some("false")),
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
        let h = user.hostname.trim();
        if h.contains('\n') || h.contains('\r') || h.contains(char::is_whitespace) {
            bail!("Invalid hostname '{h}': whitespace and newlines are not allowed.");
        }
        h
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
        let uname = &user.username;
        if uname.starts_with('-')
            || uname.contains(':')
            || uname.contains('/')
            || uname.contains("..")
            || uname.contains('\n')
            || uname.contains('\r')
            || uname.contains(char::is_whitespace)
        {
            bail!("Invalid username '{uname}'.");
        }
        let user_exists = target_passwd_home(ctx, uname).is_some();
        let home_existed_before = !ctx.dry_run && ctx.target_root.join("home").join(uname).is_dir();
        let full_name = user.full_name.trim().to_string();
        if full_name.contains(':') || full_name.contains('\n') || full_name.contains('\r') {
            bail!("Full name may not contain ':' or newlines.");
        }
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
            args.push("--");
            args.push(uname);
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
            args.push("--");
            args.push(uname);
            chroot_run(ctx, &args, None, true)?;

            if home_existed_before && ctx.target_root.join("etc/skel").is_dir() {
                // `useradd -m` skips /etc/skel when /home/<user> already existed (e.g. Refresh);
                // seed missing skel configs cleanly without overwriting kept user files.
                let home_inside = format!("/home/{uname}");
                let home_dst = format!("{home_inside}/");
                let owner = format!("{uname}:{uname}");
                let _ = chroot_run(
                    ctx,
                    &["rsync", "-a", "--ignore-existing", "/etc/skel/", &home_dst],
                    None,
                    false,
                );
                let _ = chroot_run(
                    ctx,
                    &["chown", "-R", "--", &owner, &home_inside],
                    None,
                    false,
                );
            }
        }

        if !user.password.is_empty() {
            if user.password.contains('\n') || user.password.contains('\r') {
                bail!("Password may not contain newlines.");
            }
            let line = format!("{uname}:{}\n", user.password);
            chroot_run(ctx, &["chpasswd"], Some(&line), true)?;
        }

        // Standard Arch desktop security model: user has sudo via wheel, root account is locked.
        let _ = chroot_run(ctx, &["passwd", "-l", "root"], None, false);
    }
    write_target_file(
        ctx,
        "etc/sudoers.d/10-wheel",
        "%wheel ALL=(ALL:ALL) ALL\n",
        Some(0o440),
    )?;

    configure_display_manager_autologin(ctx, user)?;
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
        let mdir = Path::new("/tmp/parch-migrate-src");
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
