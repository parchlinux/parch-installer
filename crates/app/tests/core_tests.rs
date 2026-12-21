use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use parch_installer_core::config::{load_config, resolve_distro_branding, validate_config};
use parch_installer_core::disk::{prepare_storage, render_fstab, MountContext};
use parch_installer_core::engine::execute_install;
use parch_installer_core::model::{
    is_extended_part_type, is_mbr_table, AlongsideConfig, BootloaderBackend, DiskInfo,
    FilesystemType, GrubMode, InstallRequest, ManualPartitionConfig, NvidiaSupport, ParchSettings,
    PartitionInfo, PartitionMode, PartitionOpKind, PartitionOperation, RefreshHomeMigration,
    StoragePlan, SwapMode, SystemProbe, WorkerEvent,
};
use parch_installer_core::plugins::{load_script_plugin, run_plugin_validate};
use parch_installer_core::probe::classify_nvidia_device_id;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let mut p = std::env::temp_dir();
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("test operation failed")
            .as_nanos();
        p.push(format!("parch_test_{prefix}_{pid}_{nanos}"));
        fs::create_dir_all(&p).expect("test operation failed");
        Self { path: p }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn test_config_merge_and_distro_branding() {
    let tmp = TempDir::new("cfg");
    fs::create_dir_all(tmp.path.join("conf.d")).expect("test operation failed");
    fs::write(
        tmp.path.join("config.toml"),
        "[distro]\nname = \"Parch Linux\"\nedition = \"Hyprland\"\n",
    )
    .expect("test operation failed");
    fs::write(
        tmp.path.join("conf.d/10-extra.toml"),
        "[cleanup]\nremove_files_extra = [\"/etc/live-marker\"]\n",
    )
    .expect("test operation failed");

    let cfg = load_config(Some(&tmp.path)).expect("test operation failed");
    let branding = resolve_distro_branding(&cfg);

    assert_eq!(branding.distro_label, "Parch Linux Hyprland");
    assert_eq!(branding.window_title, "Parch Linux Hyprland Installer");
    assert_eq!(
        branding.welcome_title,
        "Welcome to Parch Linux Hyprland installation"
    );

    let rem = cfg
        .get("cleanup")
        .and_then(|c| c.get("remove_files"))
        .and_then(|v| v.as_array())
        .expect("test operation failed");
    assert!(rem.iter().any(|v| v.as_str() == Some("/etc/live-marker")));

    validate_config(Some(&tmp.path)).expect("test operation failed");
}

#[test]
fn test_distro_branding_without_edition_collapses_spaces() {
    let cfg: toml::Value = toml::from_str(
        "[distro]\nname = \"Parch Linux\"\nedition = \"\"\nwelcome_title = \"Welcome to {name} {edition} installation\"\n",
    )
    .expect("test operation failed");
    let branding = resolve_distro_branding(&cfg);
    assert_eq!(branding.distro_label, "Parch Linux");
    assert_eq!(
        branding.welcome_title,
        "Welcome to Parch Linux installation"
    );
}

#[test]
fn test_nvidia_classification() {
    for id in ["0x1e87", "0x2504", "0x2184"] {
        assert_eq!(classify_nvidia_device_id(id), NvidiaSupport::SupportedOpen);
    }
    for id in ["0x1c03", "0x13c2", "0x104a", ""] {
        assert_eq!(classify_nvidia_device_id(id), NvidiaSupport::LegacyDropped);
    }
}

#[test]
fn test_btrfs_hibernate_swap_subvolume_autosizes_to_ram() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        total_ram_bytes: 16 * 1024 * 1024 * 1024,
        disks: vec![DiskInfo {
            path: "/dev/nvme0n1".into(),
            name: "nvme0n1".into(),
            model: "TestNVMe".into(),
            size_bytes: 256 * 1024 * 1024 * 1024,
            is_rotational: false,
            ..Default::default()
        }],
        ..Default::default()
    };

    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/nvme0n1".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::FileHibernate,
            swap_size_mib: 4096,
            ..Default::default()
        },
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/test-dry"), true, move |line| {
        logs_c
            .lock()
            .expect("test operation failed")
            .push(line.to_string());
    });
    let prepared = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    assert!(prepared
        .btrfs_subvolumes
        .contains(&("/swap".into(), "/@swap".into())));
    assert_eq!(prepared.swapfile_path, "/swap/swapfile");

    let joined = logs.lock().expect("test operation failed").join("\n");
    assert!(joined.contains("--size 16384m"));
    let fstab = render_fstab(&prepared, true);
    assert!(fstab.contains("subvol=@swap"));
}

#[test]
fn test_dual_boot_alongside_and_manual_ops_dry_run() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        internet_connected: true,
        windows_detected: true,
        nvidia_support: NvidiaSupport::SupportedOpen,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        ..Default::default()
    };

    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Alongside,
            filesystem: FilesystemType::Btrfs,
            alongside: Some(AlongsideConfig {
                disk_path: "/dev/vda".into(),
                shrink_partition: "/dev/vda2".into(),
                shrink_partition_fs: "ntfs".into(),
                shrink_partition_number: 2,
                shrink_start_mib: 513,
                shrink_original_mib: 100_000,
                shrink_new_mib: 60_000,
                new_root_start_mib: 60_513,
                new_root_size_mib: 40_000,
                new_root_number: 3,
                efi_partition: "/dev/vda1".into(),
                filesystem: FilesystemType::Btrfs,
            }),
            operations: vec![
                PartitionOperation {
                    kind: PartitionOpKind::Resize,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda2".into(),
                    partition_number: 2,
                    start_mib: 513,
                    new_start_mib: 0,
                    size_mib: 100_000,
                    new_size_mib: 60_000,
                    filesystem: "ntfs".into(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Shrink Windows".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda3".into(),
                    partition_number: 3,
                    start_mib: 60_513,
                    new_start_mib: 0,
                    size_mib: 40_000,
                    new_size_mib: 0,
                    filesystem: "btrfs".into(),
                    mountpoint: "/".into(),
                    label: "ParchLinux".into(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Create ParchLinux".into(),
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let mut req = req;
    req.user.username = "alireza".into();
    req.user.password = "secret123".into();
    req.parch.online_mode = true;
    req.parch.get_latest_packages = true;
    req.parch.bootloader = BootloaderBackend::Refind;

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    execute_install(
        &req,
        &probe,
        &cfg,
        &PathBuf::from("/mnt/dry-alongside"),
        None,
        true,
        move |ev| {
            if let WorkerEvent::Log { line } = ev {
                logs_c.lock().expect("test operation failed").push(line);
            }
        },
    )
    .expect("test operation failed");

    let joined = logs.lock().expect("test operation failed").join("\n");
    let expected_ntfs_bytes = (60_000u64 - 2) * 1024 * 1024;
    assert!(joined.contains(&format!("ntfsresize -f -s {expected_ntfs_bytes} /dev/vda2")));
    assert!(joined.contains("pacman -Sy --noconfirm"));
    assert!(joined.contains("nvidia-open"));
    assert!(joined.contains("refind-install"));
    assert!(joined.contains("passwd -l root"));
}

#[test]
fn test_choice_and_script_plugins_dry_run() {
    let tmp = TempDir::new("plugins");
    let pdir = tmp.path.join("plugins/custom_addon");
    fs::create_dir_all(&pdir).expect("test operation failed");
    fs::write(
        tmp.path.join("config.toml"),
        r#"
[workflow]
steps_extra = ["choice:sample_choice", "plugin:custom_addon"]

[plugins.sample_choice]
step_title = "Sample Choice"
headline = "Pick One"
default = "opt_a"

[[plugins.sample_choice.options]]
id = "opt_a"
title = "Option A"
packages_remove = ["unwanted-pkg"]
remove_files = ["/home/{username}/.obsolete"]
"#,
    )
    .expect("test operation failed");
    fs::write(
        pdir.join("plugin.toml"),
        r#"
id = "custom_addon"
step_title = "Custom Addon"
headline = "Custom Addon Headline"
supports_dry_run = true
"#,
    )
    .expect("test operation failed");
    let apply_p = pdir.join("apply.sh");
    let apply_marker = tmp.path.join("custom_addon_apply_ran");
    fs::write(
        &apply_p,
        format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"CUSTOM_PLUGIN_APPLIED user=$PARCH_USERNAME dry=$PARCH_DRY_RUN\" | tee {:?}\n",
            apply_marker
        ),
    )
    .expect("test operation failed");
    fs::set_permissions(&apply_p, fs::Permissions::from_mode(0o755))
        .expect("test operation failed");
    let validate_p = pdir.join("validate.sh");
    let validate_marker = tmp.path.join("custom_addon_validate_ran");
    fs::write(
        &validate_p,
        format!(
            "#!/usr/bin/env bash\nprintf '%s\\n' \"CUSTOM_PLUGIN_VALIDATED\" > {:?}\n",
            validate_marker
        ),
    )
    .expect("test operation failed");
    fs::set_permissions(&validate_p, fs::Permissions::from_mode(0o755))
        .expect("test operation failed");

    let cfg = load_config(Some(&tmp.path)).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        internet_connected: false,
        nvidia_support: NvidiaSupport::SupportedOpen,
        ..Default::default()
    };

    let mut req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/sda3".into(),
                boot_partition: "/dev/sda2".into(),
                efi_partition: "/dev/sda1".into(),
                root_filesystem: FilesystemType::Ext4,
                format_root: true,
                format_boot: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    req.user.username = "parchuser".into();
    req.user.password = "secret123".into();
    req.parch.online_mode = false;
    req.plugin_answers.insert("sample_choice".into(), {
        let mut m = BTreeMap::new();
        m.insert("selected".into(), json!("opt_a"));
        m
    });

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    execute_install(
        &req,
        &probe,
        &cfg,
        &PathBuf::from("/mnt/dry-plugins"),
        Some(&tmp.path),
        true,
        move |ev| {
            if let WorkerEvent::Log { line } = ev {
                logs_c.lock().expect("test operation failed").push(line);
            }
        },
    )
    .expect("test operation failed");

    let steps = cfg
        .get("workflow")
        .and_then(|w| w.get("steps"))
        .and_then(|v| v.as_array())
        .expect("test operation failed");
    let idx_choice = steps
        .iter()
        .position(|v| v.as_str() == Some("choice:sample_choice"))
        .expect("test operation failed");
    let idx_summary = steps
        .iter()
        .position(|v| v.as_str() == Some("summary"))
        .expect("test operation failed");
    assert!(
        idx_choice < idx_summary,
        "steps_extra must be placed before summary/install"
    );

    let joined = logs.lock().expect("test operation failed").join("\n");
    assert!(joined.contains("mkfs.ext4 -F -L ParchBoot /dev/sda2"));
    assert!(joined.contains("mount /dev/sda2 /mnt/dry-plugins/boot"));
    assert!(joined.contains("pacman -Rns --noconfirm unwanted-pkg"));
    assert!(joined.contains("Would remove /home/parchuser/.obsolete"));
    assert!(
        !apply_marker.exists(),
        "apply.sh must not run in dry-run even when supports_dry_run = true"
    );
    assert!(
        !joined.contains("CUSTOM_PLUGIN_APPLIED"),
        "dry-run must not execute or emit output from script plugin apply hooks"
    );
    assert!(
        joined.contains("[dry-run] Would run script plugin 'custom_addon'")
            && joined.contains("disabled in dry-run"),
        "dry-run must log a clear script plugin skip message"
    );
    let plugin_off = joined
        .find("[dry-run] Would run script plugin 'custom_addon'")
        .expect("plugin skip log missing");
    let useradd_off = joined
        .find("useradd -m -G wheel")
        .expect("useradd log missing");
    assert!(
        plugin_off < useradd_off,
        "plugins must run before useradd so /etc/skel changes are copied to new user"
    );
    assert!(joined.contains("using in-kernel nouveau"));

    let loaded = load_script_plugin("custom_addon", Some(&tmp.path))
        .expect("test operation failed")
        .expect("test operation failed");
    run_plugin_validate(&loaded, &BTreeMap::new(), false, true).expect("test operation failed");
    assert!(
        !validate_marker.exists(),
        "validate.sh must not run in dry-run even when supports_dry_run = true"
    );
}

#[test]
fn test_gui_templates_and_dry_run_ipc() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        return;
    }

    use gtk4::prelude::*;
    use libadwaita as adw;
    use parch_installer_ui::window::InstallerWindow;
    use parch_installer_ui::{register_resources, InstallerState};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    let _ = register_resources();
    let app = adw::Application::builder()
        .application_id("com.parchlinux.installerTest")
        .build();
    let observed_title: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let obs_c = Rc::clone(&observed_title);

    app.connect_activate(move |app| {
        let mut cfg = load_config(None).expect("test operation failed");
        if let Some(d) = cfg.get_mut("distro").and_then(|v| v.as_table_mut()) {
            d.insert("edition".into(), toml::Value::String("Hyprland".into()));
        }
        let branding = resolve_distro_branding(&cfg);
        let probe = SystemProbe {
            is_uefi: true,
            internet_connected: true,
            total_ram_bytes: 8 * 1024 * 1024 * 1024,
            cpu_cores: 4,
            disks: vec![DiskInfo {
                path: "/dev/sda".into(),
                name: "sda".into(),
                model: "TestDisk".into(),
                size_bytes: 120 * 1024 * 1024 * 1024,
                is_rotational: false,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut request = InstallRequest::default();
        request.storage.target_disk = "/dev/sda".into();
        request.user.username = "tester".into();
        request.user.password = "secret123".into();

        let shared = Rc::new(RefCell::new(InstallerState {
            cfg,
            branding,
            probe,
            request,
            config_dir: None,
            dry_run: true,
        }));

        let win = InstallerWindow::new(app, shared);
        assert_eq!(win.title().as_deref(), Some("Parch Linux Hyprland Installer"));
        assert_eq!(win.step_count(), 9);

        win.toggle_online_mode_for_test(false);
        win.toggle_online_mode_for_test(true);
        win.toggle_online_mode_for_test(false);

        win.go_to_step(6, false); // Summary
        assert_eq!(win.current_step_key(), "summary");
        win.go_to_step(7, false); // Install -> spawns dry-run worker
        assert_eq!(win.current_step_key(), "install");

        let (cnt, prev_w, dots_w, next_w, first_dot_w) =
            win.install_nav_geometry_for_test().expect("install page must exist");
        assert_eq!(cnt, 10);
        assert!(
            dots_w >= 120 && prev_w > 0 && next_w > 0 && first_dot_w <= 24,
            "slide dots must reserve full width without colliding with nav arrows (cnt={cnt}, prev={prev_w}, dots={dots_w}, next={next_w}, dot0={first_dot_w})"
        );

        let win_c = win.clone();
        let app_c = app.clone();
        let obs_poll = Rc::clone(&obs_c);
        glib::timeout_add_local(Duration::from_millis(80), move || {
            if win_c.current_step_key() == "finished" {
                assert!(!win_c.action_bar_visible(), "Cancel/action bar should be hidden on finished page");
                *obs_poll.borrow_mut() = win_c.finished_title_text();
                win_c.destroy();
                app_c.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });

        let app_to = app.clone();
        glib::timeout_add_local_once(Duration::from_secs(6), move || {
            app_to.quit();
        });
    });

    app.run_with_args(&["parch-installer-test"]);
    assert_eq!(
        observed_title.borrow().as_deref(),
        Some("Dry-Run Mode (Safe Preview)")
    );
}

#[test]
fn test_manual_end_of_disk_uses_100_percent() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 30 * 1024 * 1024 * 1024, // 30720 MiB
            ..Default::default()
        }],
        ..Default::default()
    };

    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            filesystem: FilesystemType::Btrfs,
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/vda2".into(),
                efi_partition: "/dev/vda1".into(),
                root_filesystem: FilesystemType::Btrfs,
                format_root: true,
                ..Default::default()
            }),
            operations: vec![
                PartitionOperation {
                    kind: PartitionOpKind::Delete,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda2".into(),
                    partition_number: 2,
                    start_mib: 0,
                    new_start_mib: 0,
                    size_mib: 0,
                    new_size_mib: 0,
                    filesystem: String::new(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Delete vda2".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda2".into(),
                    partition_number: 2,
                    start_mib: 1001,
                    new_start_mib: 0,
                    size_mib: 29_719, // end_mib = 30720 == disk_mib -> must emit 100%
                    new_size_mib: 0,
                    filesystem: "btrfs".into(),
                    mountpoint: "/".into(),
                    label: "ParchRoot".into(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Create vda2".into(),
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/test-end-100"), true, move |line| {
        logs_c
            .lock()
            .expect("test operation failed")
            .push(line.to_string());
    });
    let _prepared = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    let joined = logs.lock().expect("test operation failed").join("\n");
    assert!(
        joined.contains("parted -s -f -a optimal /dev/vda mkpart primary btrfs 1001MiB 100%"),
        "expected parted to use 100% at end of disk, got:\n{joined}"
    );
    assert!(
        !joined.contains("30720MiB"),
        "must not emit exact disk_mib 30720MiB which fails on GPT:\n{joined}"
    );
}

#[test]
fn test_erase_swap_partition_hibernate_and_luks_lvm() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        total_ram_bytes: 16 * 1024 * 1024 * 1024, // 16 GiB RAM -> 16384 MiB swap
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 60 * 1024 * 1024 * 1024,
            ..Default::default()
        }],
        ..Default::default()
    };

    // 1. Unencrypted Erase + Swap Partition with Hibernate
    let req_plain = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::PartitionHibernate,
            swap_size_mib: 4096,
            ..Default::default()
        },
        ..Default::default()
    };

    let logs1 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs1_c = std::sync::Arc::clone(&logs1);
    let mut ctx1 = MountContext::new(PathBuf::from("/mnt/test-swappart"), true, move |l| {
        logs1_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let prep1 =
        prepare_storage(&req_plain, &probe, &cfg, &mut ctx1).expect("test operation failed");
    assert_eq!(prep1.efi_partition, "/dev/vda1");
    assert_eq!(prep1.swap_partition, "/dev/vda2");
    assert_eq!(prep1.root_partition, "/dev/vda3");
    assert!(!prep1.resume_uuid.is_empty());
    assert!(prep1.resume_offset.is_empty());
    assert!(!prep1.btrfs_subvolumes.iter().any(|(mp, _)| mp == "/swap"));

    parch_installer_core::sysconfig::configure_mkinitcpio_and_bootloader(
        &req_plain,
        &probe,
        &prep1,
        &cfg,
        &parch_installer_core::sysconfig::NvidiaMeta::default(),
        &ctx1,
    )
    .expect("test operation failed");
    let fstab1 = render_fstab(&prep1, true);
    assert!(fstab1.contains("none swap defaults 0 0"));
    assert!(!fstab1.contains("/swap/swapfile"));

    let log_str1 = logs1.lock().expect("test operation failed").join("\n");
    assert!(log_str1.contains("mkswap -L ParchSwap /dev/vda2"));
    assert!(log_str1.contains("extra_hooks=[\"resume\"]"));

    // 2. Encrypted (LUKS2 + LVM2) Erase + Swap Partition with Hibernate
    let req_enc = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::PartitionHibernate,
            swap_size_mib: 4096,
            encrypt: true,
            luks_passphrase: "supersecret".into(),
            ..Default::default()
        },
        ..Default::default()
    };

    let logs2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs2_c = std::sync::Arc::clone(&logs2);
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/test-luks-swappart"), true, move |l| {
        logs2_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let prep2 = prepare_storage(&req_enc, &probe, &cfg, &mut ctx2).expect("test operation failed");
    assert_eq!(prep2.luks_mapper_name, "parch_crypt");
    assert_eq!(prep2.lvm_vg_name, "vgparch");
    assert_eq!(prep2.swap_partition, "/dev/vgparch/swap");
    assert_eq!(prep2.root_partition, "/dev/vgparch/root");
    assert!(!prep2.resume_uuid.is_empty());
    assert!(prep2.resume_offset.is_empty());

    parch_installer_core::sysconfig::configure_mkinitcpio_and_bootloader(
        &req_enc,
        &probe,
        &prep2,
        &cfg,
        &parch_installer_core::sysconfig::NvidiaMeta::default(),
        &ctx2,
    )
    .expect("test operation failed");
    ctx2.cleanup();

    let log_str2 = logs2.lock().expect("test operation failed").join("\n");
    assert!(log_str2.contains("lvcreate -y -L 16384M -n swap vgparch"));
    assert!(log_str2.contains("lvcreate -y -l 100%FREE -n root vgparch"));
    assert!(log_str2.contains("mkswap -L ParchSwap /dev/vgparch/swap"));
    assert!(log_str2.contains("extra_hooks=[\"encrypt\", \"lvm2\", \"resume\"]"));
    let vg_off = log_str2
        .find("vgchange -an vgparch")
        .expect("vgchange -an missing");
    let luks_off = log_str2
        .find("cryptsetup close parch_crypt")
        .expect("cryptsetup close missing");
    assert!(vg_off < luks_off, "LVM must deactivate before LUKS closes");
}

#[test]
fn test_refind_etc_config_and_theme_deploy() {
    let tmp = TempDir::new("refind-etc");
    let etc_conf = tmp.path.join("etc/refind.d/refind.conf");
    fs::create_dir_all(etc_conf.parent().expect("test operation failed"))
        .expect("test operation failed");
    fs::write(
        &etc_conf,
        "timeout 20\nresolution max\ninclude themes/parch-minimal/theme.conf\n",
    )
    .expect("test operation failed");

    let theme_icons = tmp.path.join("usr/share/refind/themes/parch-minimal/icons");
    fs::create_dir_all(&theme_icons).expect("test operation failed");
    fs::write(
        tmp.path
            .join("usr/share/refind/themes/parch-minimal/theme.conf"),
        "icons_dir themes/parch-minimal/icons\n",
    )
    .expect("test operation failed");
    fs::write(theme_icons.join("os_parch.png"), b"PNGDATA").expect("test operation failed");

    let cfg = load_config(None).expect("test operation failed");
    let ctx = MountContext::new(tmp.path.clone(), false, |_| {});
    parch_installer_core::sysconfig::deploy_refind_etc_config_and_themes(&cfg, 5, &ctx)
        .expect("test operation failed");

    let deployed_conf = fs::read_to_string(tmp.path.join("boot/efi/EFI/refind/refind.conf"))
        .expect("test operation failed");
    assert!(deployed_conf.contains("timeout 5"));
    assert!(!deployed_conf.contains("timeout 20"));

    // Verify immediate-boot (-1) timeout rendering for single-OS rEFInd installs.
    parch_installer_core::sysconfig::deploy_refind_etc_config_and_themes(&cfg, -1, &ctx)
        .expect("test operation failed");
    let single_os_conf = fs::read_to_string(tmp.path.join("boot/efi/EFI/refind/refind.conf"))
        .expect("test operation failed");
    assert!(single_os_conf.contains("timeout -1"));
    assert!(deployed_conf.contains("include themes/parch-minimal/theme.conf"));
    assert!(tmp
        .path
        .join("boot/efi/EFI/refind/themes/parch-minimal/theme.conf")
        .is_file());
    assert!(tmp
        .path
        .join("boot/efi/EFI/refind/themes/parch-minimal/icons/os_parch.png")
        .is_file());
}

#[test]
fn test_refresh_migrate_home_to_new_partition_dry_run() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        internet_connected: false,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            size_bytes: 80 * 1024 * 1024 * 1024,
            ..Default::default()
        }],
        ..Default::default()
    };

    // Case 1: Btrfs root where @home is split into a new /dev/vda3 ext4 partition
    let req_btrfs = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Refresh,
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::None,
            refresh_root_partition: "/dev/vda2".into(),
            refresh_efi_partition: "/dev/vda1".into(),
            refresh_home_partition: String::new(),
            refresh_home_migration: Some(RefreshHomeMigration {
                disk_path: "/dev/vda".into(),
                shrink_partition: "/dev/vda2".into(),
                shrink_partition_fs: "btrfs".into(),
                shrink_partition_number: 2,
                shrink_start_mib: 513,
                shrink_original_mib: 60_000,
                shrink_new_mib: 45_000,
                new_home_start_mib: 45_514,
                new_home_size_mib: 14_998,
                new_home_number: 3,
                new_home_partition: "/dev/vda3".into(),
                home_used_bytes: 4 * 1024 * 1024 * 1024,
                min_required_bytes: 6 * 1024 * 1024 * 1024,
            }),
            operations: vec![
                PartitionOperation {
                    kind: PartitionOpKind::Resize,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda2".into(),
                    partition_number: 2,
                    start_mib: 513,
                    new_start_mib: 0,
                    size_mib: 60_000,
                    new_size_mib: 45_000,
                    filesystem: "btrfs".into(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Shrink Root".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/vda".into(),
                    partition_path: "/dev/vda3".into(),
                    partition_number: 3,
                    start_mib: 45_514,
                    new_start_mib: 0,
                    size_mib: 14_998,
                    new_size_mib: 0,
                    filesystem: "ext4".into(),
                    mountpoint: "/home".into(),
                    label: "ParchHome".into(),
                    flags: Vec::new(),
                    table_type: "gpt".into(),
                    part_type: String::new(),
                    summary: "Create /home".into(),
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-refresh-btrfs"), true, move |l| {
        logs_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let prep = prepare_storage(&req_btrfs, &probe, &cfg, &mut ctx).expect("test operation failed");
    let log_str = logs.lock().expect("test operation failed").join("\n");

    let idx_mkfs_home = log_str
        .find("mkfs.ext4 -F -L ParchHome /dev/vda3")
        .expect("test operation failed");
    let idx_rsync = log_str.find("rsync -aHAX --numeric-ids --exclude=/lost+found --exclude=/.* --exclude=/*/.* /tmp/parch-refresh-home-src/@home/ /tmp/parch-refresh-home-dst/").expect("test operation failed");
    let idx_del_at = log_str
        .find("btrfs subvolume delete /tmp/parch-btrfs-refresh/@")
        .expect("test operation failed");
    let idx_del_home = log_str
        .find("btrfs subvolume delete /tmp/parch-btrfs-refresh/@home")
        .expect("test operation failed");
    assert!(
        idx_mkfs_home < idx_rsync,
        "new /home partition must be created before rsync"
    );
    assert!(
        idx_rsync < idx_del_at && idx_rsync < idx_del_home,
        "rsync must complete before deleting old @/@home subvolumes"
    );

    let fstab = render_fstab(&prep, true);
    assert!(fstab.contains("/home ext4"));
    assert!(
        !fstab.contains("subvol=@home"),
        "must not emit duplicate /@home subvol when /home is separate partition"
    );

    // Case 2: Ext4 root without separate /home works when refresh_home_migration is provided, and formats Root only AFTER rsync
    let mut req_ext4 = req_btrfs;
    req_ext4.storage.filesystem = FilesystemType::Ext4;
    let logs2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs2_c = std::sync::Arc::clone(&logs2);
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/dry-refresh-ext4"), true, move |l| {
        logs2_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    prepare_storage(&req_ext4, &probe, &cfg, &mut ctx2).expect("test operation failed");
    let log_str2 = logs2.lock().expect("test operation failed").join("\n");
    let idx_rsync2 = log_str2.find("rsync -aHAX --numeric-ids --exclude=/lost+found --exclude=/.* --exclude=/*/.* /tmp/parch-refresh-home-src/home/ /tmp/parch-refresh-home-dst/").expect("test operation failed");
    let idx_mkfs_root2 = log_str2
        .find("mkfs.ext4 -F -L ParchRoot /dev/vda2")
        .expect("test operation failed");
    assert!(
        idx_rsync2 < idx_mkfs_root2,
        "ext4 root must NOT be formatted until /home rsync completes"
    );
}

#[test]
fn test_erase_separate_home_btrfs_and_luks_lvm() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        internet_connected: false,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: vec![DiskInfo {
            path: "/dev/nvme0n1".into(),
            name: "nvme0n1".into(),
            size_bytes: 120 * 1024 * 1024 * 1024,
            ..Default::default()
        }],
        ..Default::default()
    };

    // Case 1: Unencrypted Erase Disk with Btrfs Root + Separate ext4 /home
    let req_plain = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/nvme0n1".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::None,
            erase_separate_home: true,
            erase_root_size_mib: 30_720,
            encrypt: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let logs1 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs1_c = std::sync::Arc::clone(&logs1);
    let mut ctx1 = MountContext::new(PathBuf::from("/mnt/dry-erase-home-plain"), true, move |l| {
        logs1_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let prep1 =
        prepare_storage(&req_plain, &probe, &cfg, &mut ctx1).expect("test operation failed");
    assert_eq!(prep1.efi_partition, "/dev/nvme0n1p1");
    assert_eq!(prep1.root_partition, "/dev/nvme0n1p2");
    assert_eq!(prep1.home_partition, "/dev/nvme0n1p3");
    let log1 = logs1.lock().expect("test operation failed").join("\n");
    assert!(log1.contains("mkfs.ext4 -F -L ParchHome /dev/nvme0n1p3"));
    let fstab1 = render_fstab(&prep1, true);
    assert!(fstab1.contains("/home ext4"));
    assert!(!fstab1.contains("subvol=@home"));

    // Case 2: Encrypted Erase Disk with LUKS2 + LVM for Root + Separate /home
    let req_enc = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/nvme0n1".into(),
            filesystem: FilesystemType::Ext4,
            swap_mode: SwapMode::None,
            erase_separate_home: true,
            erase_root_size_mib: 30_720,
            encrypt: true,
            luks_passphrase: "supersecret".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let logs2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs2_c = std::sync::Arc::clone(&logs2);
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/dry-erase-home-enc"), true, move |l| {
        logs2_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let prep2 = prepare_storage(&req_enc, &probe, &cfg, &mut ctx2).expect("test operation failed");
    assert_eq!(prep2.lvm_vg_name, "vgparch");
    assert_eq!(prep2.root_partition, "/dev/vgparch/root");
    assert_eq!(prep2.home_partition, "/dev/vgparch/home");
    let log2 = logs2.lock().expect("test operation failed").join("\n");
    assert!(log2.contains("lvcreate -y -L 30720M -n root vgparch"));
    assert!(log2.contains("lvcreate -y -l 100%FREE -n home vgparch"));
    assert!(log2.contains("mkfs.ext4 -F -L ParchHome /dev/vgparch/home"));
}

#[test]
fn manual_left_resize_moves_start_and_resizes_filesystem() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        internet_connected: false,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 45_056 * 1024 * 1024,
            partitions: vec![
                PartitionInfo {
                    path: "/dev/vda1".into(),
                    number: 1,
                    size_bytes: 512 * 1024 * 1024,
                    fs_type: "vfat".into(),
                    ..Default::default()
                },
                PartitionInfo {
                    path: "/dev/vda2".into(),
                    number: 2,
                    size_bytes: 18_680 * 1024 * 1024,
                    fs_type: "btrfs".into(),
                    ..Default::default()
                },
                PartitionInfo {
                    path: "/dev/vda3".into(),
                    number: 3,
                    size_bytes: 24_532 * 1024 * 1024,
                    fs_type: "ext4".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    // Case 1: Dragging left border into preceding free space -> sfdisk --move-data then parted resizepart then resize2fs
    let req_grow_left = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            target_disk: "/dev/vda".into(),
            manual: Some(ManualPartitionConfig {
                efi_partition: "/dev/vda1".into(),
                root_partition: "/dev/vda2".into(),
                home_partition: "/dev/vda3".into(),
                root_filesystem: FilesystemType::Btrfs,
                format_root: true,
                ..Default::default()
            }),
            operations: vec![PartitionOperation {
                kind: PartitionOpKind::Resize,
                disk_path: "/dev/vda".into(),
                partition_path: "/dev/vda3".into(),
                partition_number: 3,
                start_mib: 20_525,
                new_start_mib: 19_193,
                size_mib: 24_531,
                new_size_mib: 25_863,
                filesystem: "ext4".into(),
                mountpoint: String::new(),
                label: String::new(),
                flags: Vec::new(),
                table_type: "gpt".into(),
                part_type: String::new(),
                summary: "Move/Resize vda3 left into free space".into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-left-resize"), true, move |l| {
        logs_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let _prep =
        prepare_storage(&req_grow_left, &probe, &cfg, &mut ctx).expect("test operation failed");
    let log = logs.lock().expect("test operation failed").join("\n");
    let move_pos = log
        .find("sfdisk -N 3 --move-data /dev/vda")
        .expect("sfdisk --move-data must be invoked when new_start_mib != start_mib");
    let parted_pos = log
        .find("parted -s -f /dev/vda resizepart 3")
        .expect("parted resizepart must expand partition after move");
    let resizefs_pos = log
        .find("resize2fs /dev/vda3")
        .expect("resize2fs must grow ext4 after parted resizepart");
    assert!(move_pos < parted_pos && parted_pos < resizefs_pos);

    // Case 2: Shrinking from left edge -> resize2fs shrink then parted resizepart shrink then sfdisk --move-data right
    let req_shrink_left = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            target_disk: "/dev/vda".into(),
            manual: Some(ManualPartitionConfig {
                efi_partition: "/dev/vda1".into(),
                root_partition: "/dev/vda2".into(),
                home_partition: "/dev/vda3".into(),
                root_filesystem: FilesystemType::Btrfs,
                format_root: true,
                ..Default::default()
            }),
            operations: vec![PartitionOperation {
                kind: PartitionOpKind::Resize,
                disk_path: "/dev/vda".into(),
                partition_path: "/dev/vda3".into(),
                partition_number: 3,
                start_mib: 20_525,
                new_start_mib: 22_525,
                size_mib: 24_531,
                new_size_mib: 22_531,
                filesystem: "ext4".into(),
                mountpoint: String::new(),
                label: String::new(),
                flags: Vec::new(),
                table_type: "gpt".into(),
                part_type: String::new(),
                summary: "Shrink vda3 from left edge".into(),
            }],
            ..Default::default()
        },
        ..Default::default()
    };

    let logs2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs2_c = std::sync::Arc::clone(&logs2);
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/dry-left-shrink"), true, move |l| {
        logs2_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let _prep2 =
        prepare_storage(&req_shrink_left, &probe, &cfg, &mut ctx2).expect("test operation failed");
    let log2 = logs2.lock().expect("test operation failed").join("\n");
    let shrink_fs = log2
        .find("resize2fs /dev/vda3 22529M")
        .expect("resize2fs must shrink ext4 first");
    let shrink_part = log2
        .find("parted ---pretend-input-tty /dev/vda resizepart 3 43056MiB")
        .expect("parted resizepart must shrink end before moving start right");
    let move_right = log2
        .find("sfdisk -N 3 --move-data /dev/vda")
        .expect("sfdisk --move-data must shift start right");
    assert!(shrink_fs < shrink_part && shrink_part < move_right);
}

#[test]
fn mbr_extended_and_logical_partition_operations_dry_run() {
    assert!(is_mbr_table("dos"));
    assert!(is_mbr_table("msdos"));
    assert!(is_mbr_table("MBR"));
    assert!(!is_mbr_table("gpt"));
    assert!(is_extended_part_type("0x5"));
    assert!(is_extended_part_type("0xf"));
    assert!(is_extended_part_type("0x85"));
    assert!(!is_extended_part_type("0x83"));

    let cfg: toml::Value = toml::from_str("").expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![DiskInfo {
            path: "/dev/sda".into(),
            name: "sda".into(),
            size_bytes: 256 * 1024 * 1024 * 1024,
            partition_table: "dos".into(),
            partitions: vec![
                PartitionInfo {
                    path: "/dev/sda1".into(),
                    name: "sda1".into(),
                    size_bytes: 102_400 * 1024 * 1024,
                    start_bytes: 1024 * 1024,
                    number: 1,
                    fs_type: "ntfs".into(),
                    part_type: "0x7".into(),
                    ..Default::default()
                },
                PartitionInfo {
                    path: "/dev/sda2".into(),
                    name: "sda2".into(),
                    size_bytes: 50_000 * 1024 * 1024,
                    start_bytes: 102_401 * 1024 * 1024,
                    number: 2,
                    fs_type: "ntfs".into(),
                    part_type: "0x7".into(),
                    ..Default::default()
                },
                PartitionInfo {
                    path: "/dev/sda3".into(),
                    name: "sda3".into(),
                    size_bytes: 50_000 * 1024 * 1024,
                    start_bytes: 152_401 * 1024 * 1024,
                    number: 3,
                    fs_type: "ntfs".into(),
                    part_type: "0x7".into(),
                    ..Default::default()
                },
                PartitionInfo {
                    path: "/dev/sda4".into(),
                    name: "sda4".into(),
                    size_bytes: 50_000 * 1024 * 1024,
                    start_bytes: 202_401 * 1024 * 1024,
                    number: 4,
                    fs_type: "ntfs".into(),
                    part_type: "0x7".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    };

    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            target_disk: "/dev/sda".into(),
            filesystem: FilesystemType::Btrfs,
            manual: Some(ManualPartitionConfig {
                efi_partition: "/dev/sda5".into(),
                root_partition: "/dev/sda6".into(),
                root_filesystem: FilesystemType::Btrfs,
                format_efi: true,
                format_root: true,
                ..Default::default()
            }),
            operations: vec![
                PartitionOperation {
                    kind: PartitionOpKind::Delete,
                    disk_path: "/dev/sda".into(),
                    partition_path: "/dev/sda1".into(),
                    partition_number: 1,
                    start_mib: 0,
                    new_start_mib: 0,
                    size_mib: 102_400,
                    new_size_mib: 0,
                    filesystem: String::new(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: "dos".into(),
                    part_type: "primary".into(),
                    summary: "Delete sda1".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/sda".into(),
                    partition_path: "/dev/sda1".into(),
                    partition_number: 1,
                    start_mib: 1,
                    new_start_mib: 0,
                    size_mib: 102_400,
                    new_size_mib: 0,
                    filesystem: String::new(),
                    mountpoint: String::new(),
                    label: String::new(),
                    flags: Vec::new(),
                    table_type: "dos".into(),
                    part_type: "extended".into(),
                    summary: "Create Extended container sda1".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/sda".into(),
                    partition_path: "/dev/sda5".into(),
                    partition_number: 5,
                    start_mib: 2,
                    new_start_mib: 0,
                    size_mib: 1000,
                    new_size_mib: 0,
                    filesystem: "fat32".into(),
                    mountpoint: "/boot/efi".into(),
                    label: "efi".into(),
                    flags: vec!["esp".into(), "boot".into()],
                    table_type: "dos".into(),
                    part_type: "logical".into(),
                    summary: "Create logical EFI partition sda5".into(),
                },
                PartitionOperation {
                    kind: PartitionOpKind::Create,
                    disk_path: "/dev/sda".into(),
                    partition_path: "/dev/sda6".into(),
                    partition_number: 6,
                    start_mib: 1003,
                    new_start_mib: 0,
                    size_mib: 101_398,
                    new_size_mib: 0,
                    filesystem: "btrfs".into(),
                    mountpoint: "/".into(),
                    label: "ParchLinux".into(),
                    flags: Vec::new(),
                    table_type: "dos".into(),
                    part_type: "logical".into(),
                    summary: "Create logical Root partition sda6".into(),
                },
            ],
            ..Default::default()
        },
        ..Default::default()
    };

    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-mbr-ext"), true, move |l| {
        logs_c
            .lock()
            .expect("test operation failed")
            .push(l.to_string());
    });
    let _prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    let log = logs.lock().expect("test operation failed").join("\n");

    assert!(
        log.contains("parted -s -f /dev/sda rm 1"),
        "expected rm 1: {log}"
    );
    assert!(
        log.contains("parted -s -f -a optimal /dev/sda mkpart extended 1MiB 102401MiB"),
        "expected mkpart extended without fs_hint: {log}"
    );
    assert!(
        !log.contains("mkfs.fat -F32 -n  /dev/sda1")
            && !log.contains("wipefs -af /dev/sda1\n$ mkfs"),
        "extended container /dev/sda1 must not be formatted: {log}"
    );
    assert!(
        log.contains("parted -s -f -a optimal /dev/sda mkpart logical fat32 2MiB 1002MiB"),
        "expected logical sda5 mkpart: {log}"
    );
    assert!(
        log.contains("mkfs.fat -F32 -n efi /dev/sda5"),
        "expected mkfs.fat on /dev/sda5: {log}"
    );
    assert!(
        log.contains("parted -s -f -a optimal /dev/sda mkpart logical btrfs 1003MiB 102401MiB"),
        "expected logical sda6 mkpart: {log}"
    );
    assert!(
        log.contains("mkfs.btrfs -f -L ParchLinux /dev/sda6"),
        "expected mkfs.btrfs on /dev/sda6: {log}"
    );
}

#[test]
fn host_firmware_controls_erase_disk_efi_vs_legacy_layout() {
    let cfg = load_config(None).expect("test operation failed");
    let disk = DiskInfo {
        path: "/dev/vda".into(),
        name: "vda".into(),
        size_bytes: 64 * 1024 * 1024 * 1024,
        ..Default::default()
    };

    // Host UEFI + GRUB => UEFI GPT + EFI partition created even if grub_mode says Bios
    let probe_uefi = SystemProbe {
        is_uefi: true,
        disks: vec![disk.clone()],
        ..Default::default()
    };
    let mut req_uefi = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::None,
            ..Default::default()
        },
        ..Default::default()
    };
    req_uefi.parch.bootloader = BootloaderBackend::Grub;
    req_uefi.parch.grub_mode = GrubMode::Bios;
    let mut ctx_uefi = MountContext::new(PathBuf::from("/mnt/dry-grub-erase-uefi"), true, |_| {});
    let prep_uefi = prepare_storage(&req_uefi, &probe_uefi, &cfg, &mut ctx_uefi)
        .expect("test operation failed");
    assert_eq!(prep_uefi.efi_partition, "/dev/vda1");
    assert_eq!(prep_uefi.root_partition, "/dev/vda2");

    // Host Legacy BIOS + GRUB => Legacy BIOS MBR layout (no EFI partition) even if grub_mode says Uefi
    let probe_bios = SystemProbe {
        is_uefi: false,
        disks: vec![disk],
        ..Default::default()
    };
    let mut req_bios = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::None,
            ..Default::default()
        },
        ..Default::default()
    };
    req_bios.parch.bootloader = BootloaderBackend::Grub;
    req_bios.parch.grub_mode = GrubMode::Uefi;
    let mut ctx_bios = MountContext::new(PathBuf::from("/mnt/dry-grub-erase-bios"), true, |_| {});
    let prep_bios = prepare_storage(&req_bios, &probe_bios, &cfg, &mut ctx_bios)
        .expect("test operation failed");
    assert!(prep_bios.efi_partition.is_empty());
    assert_eq!(prep_bios.root_partition, "/dev/vda1");
}

#[test]
fn effective_target_uefi_follows_host_firmware() {
    let mut settings = ParchSettings {
        bootloader: BootloaderBackend::Refind,
        grub_mode: GrubMode::Uefi,
        ..Default::default()
    };
    let probe_bios = SystemProbe {
        is_uefi: false,
        ..Default::default()
    };
    let probe_uefi = SystemProbe {
        is_uefi: true,
        ..Default::default()
    };
    assert!(!settings.effective_target_uefi(&probe_bios));
    assert!(settings.effective_target_uefi(&probe_uefi));

    settings.bootloader = BootloaderBackend::Grub;
    settings.grub_mode = GrubMode::Bios;
    assert!(settings.effective_target_uefi(&probe_uefi));
    settings.grub_mode = GrubMode::Uefi;
    assert!(!settings.effective_target_uefi(&probe_bios));
}

#[test]
fn encrypted_erase_with_refind_creates_unencrypted_boot_and_safe_luks_invocation() {
    let cfg = load_config(None).expect("test operation failed");
    let disk = DiskInfo {
        path: "/dev/vda".into(),
        name: "vda".into(),
        size_bytes: 80 * 1024 * 1024 * 1024,
        ..Default::default()
    };
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![disk],
        ..Default::default()
    };
    let mut req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Btrfs,
            encrypt: true,
            luks_passphrase: "secret".into(),
            swap_mode: SwapMode::None,
            ..Default::default()
        },
        ..Default::default()
    };
    req.parch.bootloader = BootloaderBackend::Refind;
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-luks-refind"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    let prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    assert_eq!(prep.efi_partition, "/dev/vda1");
    assert_eq!(prep.boot_partition, "/dev/vda2");
    assert_eq!(prep.luks_backing_partition, "/dev/vda3");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(
        joined.contains("luksFormat --type luks2 --pbkdf pbkdf2 --batch-mode --key-file=-"),
        "expected safe luksFormat args: {joined}"
    );
    assert!(
        joined.contains("open --key-file=- /dev/vda3 parch_crypt"),
        "expected cryptsetup open with --key-file=- before positional args: {joined}"
    );
}

#[test]
fn refresh_btrfs_mounts_top_level_subvolid5() {
    let cfg = load_config(None).expect("test operation failed");
    let disk = DiskInfo {
        path: "/dev/vda".into(),
        name: "vda".into(),
        size_bytes: 80 * 1024 * 1024 * 1024,
        partitions: vec![
            PartitionInfo {
                path: "/dev/vda1".into(),
                fs_type: "fat32".into(),
                flags: vec!["esp".into()],
                size_bytes: 512 * 1024 * 1024,
                ..Default::default()
            },
            PartitionInfo {
                path: "/dev/vda2".into(),
                fs_type: "btrfs".into(),
                size_bytes: 60 * 1024 * 1024 * 1024,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![disk],
        ..Default::default()
    };
    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Refresh,
            target_disk: "/dev/vda".into(),
            refresh_root_partition: "/dev/vda2".into(),
            refresh_efi_partition: "/dev/vda1".into(),
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::None,
            ..Default::default()
        },
        ..Default::default()
    };
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-refresh-btrfs"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    let _prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(
        joined.contains("-o subvolid=5 /dev/vda2"),
        "expected subvolid=5 top-level mount during refresh: {joined}"
    );
}

#[test]
fn test_erase_unencrypted_lvm_dry_run() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 80 * 1024 * 1024 * 1024,
            ..Default::default()
        }],
        ..Default::default()
    };
    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            filesystem: FilesystemType::Ext4,
            swap_mode: SwapMode::Partition,
            swap_size_mib: 4096,
            erase_separate_home: true,
            erase_root_size_mib: 25_600,
            erase_use_lvm: true,
            erase_vg_name: "vgtest".into(),
            encrypt: false,
            ..Default::default()
        },
        parch: ParchSettings {
            bootloader: BootloaderBackend::Refind,
            ..Default::default()
        },
        ..Default::default()
    };
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-lvm"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    let prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();

    assert_eq!(prep.lvm_vg_name, "vgtest");
    assert_eq!(prep.root_partition, "/dev/vgtest/root");
    assert_eq!(prep.home_partition, "/dev/vgtest/home");
    assert_eq!(prep.swap_partition, "/dev/vgtest/swap");
    assert!(
        !prep.boot_partition.is_empty(),
        "rEFInd + LVM on UEFI must allocate a separate plain /boot partition"
    );
    assert!(joined.contains("vgcreate -y vgtest /dev/vda3"));
    assert!(joined.contains("lvcreate -y -L 4096M -n swap vgtest"));
    assert!(joined.contains("lvcreate -y -L 25600M -n root vgtest"));
    assert!(joined.contains("lvcreate -y -l 100%FREE -n home vgtest"));
}

#[test]
fn test_erase_raid1_lvm_uefi_and_bios_dry_run() {
    let cfg = load_config(None).expect("test operation failed");
    let disks = vec![
        DiskInfo {
            path: "/dev/sda".into(),
            name: "sda".into(),
            size_bytes: 80 * 1024 * 1024 * 1024,
            ..Default::default()
        },
        DiskInfo {
            path: "/dev/sdb".into(),
            name: "sdb".into(),
            size_bytes: 80 * 1024 * 1024 * 1024,
            ..Default::default()
        },
    ];

    // UEFI + RAID1 + LVM + rEFInd
    let probe_uefi = SystemProbe {
        is_uefi: true,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: disks.clone(),
        ..Default::default()
    };
    let req_uefi = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            filesystem: FilesystemType::Btrfs,
            swap_mode: SwapMode::File,
            erase_use_lvm: true,
            erase_vg_name: "vgraid".into(),
            raid_enabled: true,
            raid_level: parch_installer_core::model::RaidLevel::Raid1,
            raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
            raid_array_name: "parch_root".into(),
            ..Default::default()
        },
        parch: ParchSettings {
            bootloader: BootloaderBackend::Refind,
            ..Default::default()
        },
        ..Default::default()
    };
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-raid-uefi"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    let prep =
        prepare_storage(&req_uefi, &probe_uefi, &cfg, &mut ctx).expect("test operation failed");
    parch_installer_core::disk::write_mdadm_conf(&prep, &ctx).expect("test operation failed");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();

    assert_eq!(prep.raid_devices, vec!["/dev/md/parch_root".to_string()]);
    assert_eq!(prep.secondary_efi_partitions, vec!["/dev/sdb1".to_string()]);
    assert_eq!(
        prep.secondary_boot_partitions,
        vec!["/dev/sdb2".to_string()]
    );
    assert!(!prep.boot_partition.is_empty());
    assert!(joined.contains("mdadm --create --verbose --run --metadata=1.2 --homehost=any --level 1 --raid-devices 2 --name parch_root /dev/md/parch_root /dev/sda3 /dev/sdb3"));
    assert!(joined.contains("vgcreate -y vgraid /dev/md/parch_root"));
    assert!(joined.contains("Would generate /etc/mdadm.conf"));

    // Legacy BIOS + RAID1 + LUKS2 + LVM + GRUB
    let probe_bios = SystemProbe {
        is_uefi: false,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks,
        ..Default::default()
    };
    let req_bios = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            filesystem: FilesystemType::Ext4,
            swap_mode: SwapMode::None,
            erase_use_lvm: true,
            erase_vg_name: "vgraid".into(),
            raid_enabled: true,
            raid_level: parch_installer_core::model::RaidLevel::Raid1,
            raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
            raid_array_name: "parch_root".into(),
            encrypt: true,
            luks_passphrase: "secret".into(),
            ..Default::default()
        },
        parch: ParchSettings {
            bootloader: BootloaderBackend::Grub,
            ..Default::default()
        },
        ..Default::default()
    };
    let logs2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs2_c = std::sync::Arc::clone(&logs2);
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/dry-raid-bios"), true, move |l| {
        if let Ok(mut g) = logs2_c.lock() {
            g.push(l.to_string());
        }
    });
    let prep_bios =
        prepare_storage(&req_bios, &probe_bios, &cfg, &mut ctx2).expect("test operation failed");
    parch_installer_core::sysconfig::configure_mkinitcpio_and_bootloader(
        &req_bios,
        &probe_bios,
        &prep_bios,
        &cfg,
        &Default::default(),
        &ctx2,
    )
    .expect("test operation failed");
    let joined2 = logs2.lock().map(|g| g.join("\n")).unwrap_or_default();

    assert!(joined2.contains("cryptsetup luksFormat --type luks2"));
    assert!(joined2.contains("vgcreate -y vgraid /dev/mapper/parch_crypt"));
    assert!(joined2.contains("grub-install --target=i386-pc --recheck /dev/sda"));
    assert!(joined2.contains("grub-install --target=i386-pc --recheck /dev/sdb"));
    assert!(joined2.contains("mdadm_udev"));
    assert!(joined2.contains("lvm2"));
}

#[test]
fn test_manual_raid_and_lvm_ops_dry_run() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![
            DiskInfo {
                path: "/dev/sda".into(),
                name: "sda".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdb".into(),
                name: "sdb".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            manual_raid_ops: vec![parch_installer_core::model::ManualRaidOp::Create {
                name: "custom_md".into(),
                level: parch_installer_core::model::RaidLevel::Raid1,
                members: vec!["/dev/sda2".into(), "/dev/sdb1".into()],
            }],
            manual_lvm_ops: vec![
                parch_installer_core::model::ManualLvmOp::VgCreate {
                    vg_name: "vgmanual".into(),
                    pvs: vec!["/dev/md/custom_md".into()],
                },
                parch_installer_core::model::ManualLvmOp::LvCreate {
                    vg_name: "vgmanual".into(),
                    lv_name: "root".into(),
                    size_mib: 0,
                    use_all_free: true,
                    filesystem: "ext4".into(),
                    label: "ParchRoot".into(),
                },
            ],
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/vgmanual/root".into(),
                efi_partition: "/dev/sda1".into(),
                root_filesystem: FilesystemType::Ext4,
                format_root: false,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-manual-lvm"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    let prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();

    assert_eq!(prep.raid_devices, vec!["/dev/md/custom_md".to_string()]);
    assert_eq!(prep.lvm_vg_name, "vgmanual");
    assert_eq!(prep.lvm_root_lv, "/dev/vgmanual/root");
    assert!(joined.contains("mdadm --create"));
    assert!(joined.contains("vgcreate -y vgmanual /dev/md/custom_md"));
    assert!(joined.contains("lvcreate -y -l 100%FREE -n root vgmanual"));
    assert!(joined.contains("mkfs.ext4 -F -L ParchRoot /dev/vgmanual/root"));
}

#[test]
fn test_erase_rejects_invalid_vg_name_before_wiping_disk() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![DiskInfo {
            path: "/dev/vda".into(),
            name: "vda".into(),
            size_bytes: 80 * 1024 * 1024 * 1024,
            ..Default::default()
        }],
        ..Default::default()
    };
    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Erase,
            target_disk: "/dev/vda".into(),
            erase_use_lvm: true,
            erase_vg_name: "-invalid/vg".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-bad-vg"), true, move |l| {
        if let Ok(mut g) = logs_c.lock() {
            g.push(l.to_string());
        }
    });
    assert!(prepare_storage(&req, &probe, &cfg, &mut ctx).is_err());
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(
        !joined.contains("wipefs") && !joined.contains("sfdisk"),
        "must reject invalid VG name before any destructive command: {joined}"
    );
}

#[test]
fn test_manual_existing_raid_under_lvm_detects_both_layers() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![
            DiskInfo {
                path: "/dev/sda".into(),
                name: "sda".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdb".into(),
                name: "sdb".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
        ],
        raid_arrays: vec![parch_installer_core::model::RaidArrayInfo {
            path: "/dev/md0".into(),
            name: "md0".into(),
            level: "raid1".into(),
            members: vec!["/dev/sda2".into(), "/dev/sdb2".into()],
            ..Default::default()
        }],
        lvm_vgs: vec![parch_installer_core::model::LvmVgInfo {
            name: "vgexisting".into(),
            pvs: vec!["/dev/md0".into()],
            ..Default::default()
        }],
        lvm_lvs: vec![parch_installer_core::model::LvmLvInfo {
            path: "/dev/vgexisting/root".into(),
            vg_name: "vgexisting".into(),
            name: "root".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/vgexisting/root".into(),
                efi_partition: "/dev/sda1".into(),
                root_filesystem: FilesystemType::Ext4,
                format_root: false,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-existing-raid-lvm"), true, |_| {});
    let prep = prepare_storage(&req, &probe, &cfg, &mut ctx).expect("test operation failed");
    assert_eq!(prep.lvm_vg_name, "vgexisting");
    assert_eq!(prep.raid_devices, vec!["/dev/md0".to_string()]);
    assert_eq!(
        prep.raid_member_disks,
        vec!["/dev/sda".to_string(), "/dev/sdb".to_string()]
    );
}

#[test]
fn test_manual_raid_create_rejects_duplicate_and_odd_raid10() {
    let cfg = load_config(None).expect("test operation failed");
    let probe = SystemProbe {
        is_uefi: true,
        disks: vec![
            DiskInfo {
                path: "/dev/sda".into(),
                name: "sda".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdb".into(),
                name: "sdb".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdc".into(),
                name: "sdc".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let dup_req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            manual_raid_ops: vec![parch_installer_core::model::ManualRaidOp::Create {
                name: "dup".into(),
                level: parch_installer_core::model::RaidLevel::Raid1,
                members: vec!["/dev/sda2".into(), "/dev/sda2".into()],
            }],
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/md/dup".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ctx = MountContext::new(PathBuf::from("/mnt/dry-dup-raid"), true, |_| {});
    assert!(prepare_storage(&dup_req, &probe, &cfg, &mut ctx).is_err());

    let odd_r10_req = InstallRequest {
        storage: StoragePlan {
            mode: PartitionMode::Manual,
            manual_raid_ops: vec![parch_installer_core::model::ManualRaidOp::Create {
                name: "r10".into(),
                level: parch_installer_core::model::RaidLevel::Raid10,
                members: vec![
                    "/dev/sda2".into(),
                    "/dev/sdb2".into(),
                    "/dev/sdc2".into(),
                    "/dev/sdd2".into(),
                    "/dev/sde2".into(),
                ],
            }],
            manual: Some(ManualPartitionConfig {
                root_partition: "/dev/md/r10".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut ctx2 = MountContext::new(PathBuf::from("/mnt/dry-odd-r10"), true, |_| {});
    assert!(prepare_storage(&odd_r10_req, &probe, &cfg, &mut ctx2).is_err());
}
