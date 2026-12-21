use super::*;
use crate::disk::PreparedTarget;
use crate::model::BootloaderBackend;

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
    assert!(
        raid_lvm_rendered.contains("GRUB_PRELOAD_MODULES=\"part_gpt part_msdos mdraid1x lvm\"\n")
    );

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

    let custom_cfg: Value = toml::from_str(
        r#"
            [parch]
            plymouth_packages = ["parch-plymouth-custom"]
            plymouth_theme = "missing"
        "#,
    )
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
    let ply_conf =
        fs::read_to_string(tmp.join("etc/plymouth/plymouthd.conf")).expect("test operation failed");
    assert!(ply_conf.contains("Theme=parch-waves"));
    assert!(ply_conf.contains("ShowDelay=0"));
    assert!(!ply_conf.contains("Theme=spinner"));

    let disabled_cfg: Value =
        toml::from_str("[parch]\nplymouth_enabled = false\n").expect("test operation failed");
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
    assert!(
        out_g.contains("Would remove unused rEFInd packages if installed: parch-refind, refind")
    );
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
    fs::create_dir_all(plasma_root.join("etc/plasmalogin.conf.d")).expect("test operation failed");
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
    let gdm_on =
        fs::read_to_string(gdm_root.join("etc/gdm/custom.conf")).expect("test operation failed");
    assert!(gdm_on.contains("AutomaticLoginEnable=true"));
    assert!(gdm_on.contains("AutomaticLogin=alireza"));
    assert!(!gdm_on.contains("liveuser"));
    assert!(gdm_on.contains("WaylandEnable=true"));
    assert!(gdm_on.contains("[security]"));

    configure_display_manager_autologin(&ctx_g, &user_off).expect("test operation failed");
    let gdm_off =
        fs::read_to_string(gdm_root.join("etc/gdm/custom.conf")).expect("test operation failed");
    assert!(gdm_off.contains("AutomaticLoginEnable=false"));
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

#[test]
fn test_windows_utc_registry_forces_utc_and_logs_reged_dry_run() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let mut req = InstallRequest::default();
    req.parch.rtc_mode = RtcMode::Auto;
    req.parch.windows_utc_registry = true;

    let probe = SystemProbe {
        windows_detected: true,
        disks: vec![crate::model::DiskInfo {
            path: "/dev/nvme0n1".into(),
            name: "nvme0n1".into(),
            partitions: vec![crate::model::PartitionInfo {
                path: "/dev/nvme0n1p3".into(),
                fs_type: "ntfs".into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let ctx = MountContext::new(
        std::path::PathBuf::from("/tmp/parch-test-win-utc"),
        true,
        move |line| {
            if let Ok(mut g) = logs_c.lock() {
                g.push(line.to_string());
            }
        },
    );

    configure_parch_tuning(&req, &probe, &cfg, &ctx).expect("configure_parch_tuning dry-run");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(
        joined.contains("RealTimeIsUniversal=1"),
        "expected RealTimeIsUniversal log:\n{joined}"
    );
    assert!(
        joined.contains("reged -e /tmp/parch-win-rtc/Windows/System32/config/SYSTEM"),
        "expected reged command in log:\n{joined}"
    );
    assert!(
        joined.contains("/dev/nvme0n1p3 /tmp/parch-win-rtc"),
        "expected mount of NTFS partition in log:\n{joined}"
    );
    let idx_reged = joined.find("reged -e").expect("reged log");
    let idx_adj = joined
        .find("Would write /etc/adjtime")
        .expect("adjtime log");
    assert!(
        idx_reged < idx_adj,
        "reged must run before writing /etc/adjtime:\n{joined}"
    );
}

#[test]
fn test_mkinitcpio_trailing_comment_and_keymap_ordering() {
    let raw = "MODULES=(btrfs) # root fs\nHOOKS=(base udev autodetect block filesystems keyboard keymap fsck) # default\n";
    let rendered = render_mkinitcpio_conf(raw, &["nvidia".into()], &["encrypt"], true);
    assert!(
        rendered.contains("MODULES=(btrfs nvidia) # root fs"),
        "trailing comment corrupted in MODULES: {rendered}"
    );
    assert!(
        rendered.contains(") # default"),
        "trailing comment corrupted in HOOKS: {rendered}"
    );
    let kb_pos = rendered.find("keyboard").expect("keyboard hook");
    let km_pos = rendered.find("keymap").expect("keymap hook");
    let enc_pos = rendered.find("encrypt").expect("encrypt hook");
    assert!(
        kb_pos < enc_pos && km_pos < enc_pos,
        "keyboard and keymap must precede encrypt: {rendered}"
    );
}

#[test]
fn test_mkinitcpio_tpm2_switches_to_systemd_sd_encrypt() {
    let raw = "HOOKS=(base udev autodetect block filesystems keyboard keymap fsck)\n";
    let rendered = render_mkinitcpio_conf(raw, &[], &["systemd", "sd-encrypt"], false);
    assert!(rendered.contains("systemd"), "missing systemd: {rendered}");
    assert!(
        rendered.contains("sd-encrypt"),
        "missing sd-encrypt: {rendered}"
    );
    assert!(
        !rendered.contains(" udev "),
        "udev should be replaced by systemd: {rendered}"
    );
    assert!(
        !rendered.contains(" keymap "),
        "keymap should be removed for sd-encrypt: {rendered}"
    );
}

#[test]
fn test_raid_backend_contract_defaults_and_serde() {
    assert_eq!(
        crate::model::RaidBackend::default(),
        crate::model::RaidBackend::Mdadm
    );
    assert_eq!(
        crate::model::StoragePlan::default().raid_backend,
        crate::model::RaidBackend::Mdadm
    );
    assert_eq!(
        serde_json::to_string(&crate::model::RaidBackend::Mdadm).expect("serialize mdadm"),
        "\"mdadm\""
    );
    assert_eq!(
        serde_json::to_string(&crate::model::RaidBackend::Btrfs).expect("serialize btrfs"),
        "\"btrfs\""
    );
    let legacy: crate::model::StoragePlan =
        serde_json::from_str(r#"{"mode":"erase"}"#).expect("deserialize legacy plan");
    assert_eq!(legacy.raid_backend, crate::model::RaidBackend::Mdadm);
    let native = crate::model::StoragePlan {
        mode: crate::model::PartitionMode::Erase,
        raid_backend: crate::model::RaidBackend::Btrfs,
        ..Default::default()
    };
    let round_trip: crate::model::StoragePlan =
        serde_json::from_str(&serde_json::to_string(&native).expect("serialize native plan"))
            .expect("deserialize native plan");
    assert_eq!(round_trip.raid_backend, crate::model::RaidBackend::Btrfs);
    assert_eq!(round_trip.raid_level, crate::model::RaidLevel::None);
}

#[test]
fn test_render_mkinitcpio_conf_native_btrfs_raid() {
    use super::bootloader::render_mkinitcpio_conf_with_btrfs;

    // udev/systemd discover multi-device Btrfs members via udev rules; only the module is explicit.
    let raw_udev =
        "MODULES=()\nHOOKS=(base udev autodetect modconf block filesystems keyboard fsck)\n";
    let udev_rendered = render_mkinitcpio_conf_with_btrfs(raw_udev, &[], &[], false, true);
    assert!(
        udev_rendered.contains("MODULES=(btrfs)\n"),
        "native Btrfs must add btrfs module: {udev_rendered}"
    );
    assert!(
        udev_rendered
            .contains("HOOKS=(base udev autodetect modconf block filesystems keyboard fsck)\n"),
        "udev hook must remain unchanged without duplicate btrfs hook: {udev_rendered}"
    );
    assert!(
        !udev_rendered.contains("btrfs filesystems") && !udev_rendered.contains("btrfs autodetect"),
        "udev present should not add btrfs hook: {udev_rendered}"
    );

    let raw_systemd =
        "MODULES=(btrfs)\nHOOKS=(base systemd autodetect modconf block filesystems keyboard fsck)\n";
    let systemd_rendered = render_mkinitcpio_conf_with_btrfs(raw_systemd, &[], &[], false, true);
    assert!(
        systemd_rendered.contains("MODULES=(btrfs)\n"),
        "existing btrfs module must not be duplicated: {systemd_rendered}"
    );
    assert!(
        systemd_rendered
            .contains("HOOKS=(base systemd autodetect modconf block filesystems keyboard fsck)\n"),
        "systemd hook must remain unchanged without duplicate btrfs hook: {systemd_rendered}"
    );

    let raw_no_udev =
        "MODULES=()\nHOOKS=(base autodetect modconf block filesystems keyboard fsck)\n";
    let no_udev_rendered = render_mkinitcpio_conf_with_btrfs(raw_no_udev, &[], &[], false, true);
    assert!(
        no_udev_rendered.contains("MODULES=(btrfs)\n"),
        "native Btrfs must add btrfs module: {no_udev_rendered}"
    );
    assert!(
        no_udev_rendered
            .contains("HOOKS=(base autodetect modconf block btrfs filesystems keyboard fsck)\n"),
        "btrfs hook must precede filesystems without udev/systemd: {no_udev_rendered}"
    );

    let raw_misordered = "MODULES=()\nHOOKS=(base autodetect block filesystems btrfs keyboard)\n";
    let misordered = render_mkinitcpio_conf_with_btrfs(raw_misordered, &[], &[], false, true);
    assert!(
        misordered.contains("HOOKS=(base autodetect block btrfs filesystems keyboard)\n"),
        "existing btrfs hook must be moved before filesystems: {misordered}"
    );

    let raw_no_modules = "HOOKS=(base autodetect block filesystems)\n";
    let appended = render_mkinitcpio_conf_with_btrfs(raw_no_modules, &[], &[], false, true);
    assert!(
        appended.contains("MODULES=(btrfs)\n") && appended.contains("btrfs filesystems"),
        "native Btrfs must add module even when MODULES line is absent: {appended}"
    );

    // Non-native targets keep prior rendering behavior (no btrfs module or hook injected).
    let unchanged = render_mkinitcpio_conf_with_btrfs(raw_udev, &[], &[], false, false);
    assert_eq!(unchanged, raw_udev);
    let unchanged_no_udev = render_mkinitcpio_conf_with_btrfs(raw_no_udev, &[], &[], false, false);
    assert_eq!(unchanged_no_udev, raw_no_udev);
}

#[test]
fn test_native_btrfs_raid_bootloader_dry_run_uses_normal_uefi_and_secondary_copy() {
    let cfg = crate::config::load_config(None).expect("test operation failed");
    let nv = NvidiaMeta::default();
    let probe = SystemProbe {
        is_uefi: true,
        ..Default::default()
    };
    let prepared = PreparedTarget {
        root_partition: "/dev/vda2".into(),
        boot_partition: "/dev/vda3".into(),
        efi_partition: "/dev/vda1".into(),
        filesystem: crate::model::FilesystemType::Btrfs,
        btrfs_subvolumes: vec![("/".into(), "@".into())],
        btrfs_raid_members: vec!["/dev/vda2".into(), "/dev/vdb2".into()],
        secondary_boot_partitions: vec!["/dev/vdb3".into()],
        secondary_efi_partitions: vec!["/dev/vdb1".into()],
        ..Default::default()
    };

    for (bootloader, expect_grub, expect_refind) in [
        (BootloaderBackend::Grub, true, false),
        (BootloaderBackend::Refind, false, true),
    ] {
        let mut req = InstallRequest::default();
        req.parch.bootloader = bootloader;
        req.storage.mode = crate::model::PartitionMode::Erase;
        req.storage.raid_enabled = true;
        req.storage.raid_backend = crate::model::RaidBackend::Btrfs;
        req.storage.raid_level = crate::model::RaidLevel::Raid1;
        req.storage.raid_disks = vec!["/dev/vda".into(), "/dev/vdb".into()];

        let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let logs_c = std::sync::Arc::clone(&logs);
        let ctx = MountContext::new(
            std::path::PathBuf::from("/mnt/dry-native-btrfs-raid"),
            true,
            move |line| {
                if let Ok(mut g) = logs_c.lock() {
                    g.push(line.to_string());
                }
            },
        );
        configure_mkinitcpio_and_bootloader(&req, &probe, &prepared, &cfg, &nv, &ctx)
            .expect("native btrfs dry-run");
        let joined = logs.lock().expect("test operation failed").join("\n");

        assert!(
            joined.contains("Native Btrfs RAID1"),
            "expected native Btrfs dry-run note: {joined}"
        );
        assert!(
            joined.contains(
                "Would mirror /boot contents to secondary RAID /boot partition /dev/vdb3"
            ),
            "expected existing secondary /boot mirror path: {joined}"
        );
        assert!(
            joined.contains(
                "Would clone ESP contents from /boot/efi to secondary RAID ESP /dev/vdb1"
            ),
            "expected existing secondary ESP copy path: {joined}"
        );
        assert!(
            !joined.contains("mdadm_udev")
                && !joined.contains("mdmonitor")
                && !joined.contains("mdraid1x"),
            "native Btrfs must not enable mdadm integration: {joined}"
        );
        if expect_grub {
            assert!(
                joined.contains(
                    "grub-install --target=x86_64-efi --efi-directory=/boot/efi --bootloader-id=Parch --recheck"
                ),
                "expected normal UEFI GRUB install: {joined}"
            );
        }
        if expect_refind {
            assert!(
                joined.contains("refind-install --yes")
                    && joined.contains("Would write /boot/refind_linux.conf"),
                "expected normal UEFI rEFInd install and ESP config: {joined}"
            );
        }
    }
}
