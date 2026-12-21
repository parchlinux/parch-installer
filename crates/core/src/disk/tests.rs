use super::{
    parent_disk_path, prepare_storage, render_fstab, sanitize_md_name, validate_btrfs_raid_plan,
    validate_lvm_vg_name, validate_raid_plan, MountContext, PreparedTarget,
};
use crate::model::{
    AlongsideConfig, DiskInfo, FilesystemType, InstallRequest, ManualPartitionConfig,
    PartitionInfo, PartitionMode, RaidBackend, RaidLevel, StoragePlan, SwapMode, SystemProbe,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use toml::Value;

#[test]
fn sanitize_md_name_strips_leading_dashes_and_invalid_chars() {
    assert_eq!(sanitize_md_name("--force-evil"), "force-evil");
    assert_eq!(sanitize_md_name("parch raid/01"), "parchraid01");
    assert_eq!(sanitize_md_name("---"), "parch_root");
    assert_eq!(sanitize_md_name("  my_array-1  "), "my_array-1");
}

#[test]
fn parent_disk_path_handles_standard_and_nvme_partitions() {
    assert_eq!(parent_disk_path("/dev/sda1"), "/dev/sda");
    assert_eq!(parent_disk_path("/dev/nvme0n1p2"), "/dev/nvme0n1");
    assert_eq!(parent_disk_path("/dev/mmcblk0p3"), "/dev/mmcblk0");
    assert_eq!(parent_disk_path("/dev/vda10"), "/dev/vda");
}

#[test]
fn raid_level_usable_capacity_matches_standard_formulas() {
    assert_eq!(RaidLevel::Raid0.usable_size_mib(&[100, 120]), 200);
    assert_eq!(RaidLevel::Raid1.usable_size_mib(&[100, 120]), 100);
    assert_eq!(RaidLevel::Raid5.usable_size_mib(&[100, 100, 100]), 200);
    assert_eq!(RaidLevel::Raid6.usable_size_mib(&[100, 100, 100, 100]), 200);
    assert_eq!(
        RaidLevel::Raid10.usable_size_mib(&[100, 100, 100, 100]),
        200
    );
    assert_eq!(
        RaidLevel::Raid10.usable_size_mib(&[100, 100, 100, 100, 100]),
        0
    );
    assert_eq!(RaidLevel::Raid5.usable_size_mib(&[100, 100]), 0);
}

#[test]
fn validate_lvm_vg_name_accepts_safe_names_and_rejects_bad_ones() {
    assert!(validate_lvm_vg_name("vgparch").is_ok());
    assert!(validate_lvm_vg_name("parch_vg-01.main").is_ok());
    assert!(validate_lvm_vg_name("").is_err());
    assert!(validate_lvm_vg_name("-bad").is_err());
    assert!(validate_lvm_vg_name("bad/name").is_err());
    assert!(validate_lvm_vg_name("bad name").is_err());
}

#[test]
fn validate_raid_plan_enforces_disk_count_uniqueness_and_live_guard() {
    let probe = SystemProbe {
        disks: vec![
            DiskInfo {
                path: "/dev/sda".to_string(),
                is_live_media: false,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdb".to_string(),
                is_live_media: false,
                ..Default::default()
            },
            DiskInfo {
                path: "/dev/sdc".to_string(),
                is_live_media: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert!(validate_raid_plan(
        RaidLevel::Raid1,
        &["/dev/sda".into(), "/dev/sdb".into()],
        &probe
    )
    .is_ok());
    assert!(validate_raid_plan(RaidLevel::Raid1, &["/dev/sda".into()], &probe).is_err());
    assert!(validate_raid_plan(
        RaidLevel::Raid1,
        &["/dev/sda".into(), "/dev/sda".into()],
        &probe
    )
    .is_err());
    assert!(validate_raid_plan(
        RaidLevel::Raid1,
        &["/dev/sda".into(), "/dev/sdc".into()],
        &probe
    )
    .is_err());
    assert!(validate_raid_plan(
        RaidLevel::Raid10,
        &["/dev/sda".into(), "/dev/sdb".into(), "/dev/sdd".into()],
        &probe
    )
    .is_err());
    assert!(validate_raid_plan(
        RaidLevel::Raid1,
        &["/dev/sda".into(), "/dev/sdb".into(), "".into()],
        &probe
    )
    .is_err());
    assert!(!crate::plugins::is_valid_plugin_id("../../tmp/evil"));
    assert!(!crate::plugins::is_valid_plugin_id("/tmp/evil"));
    assert!(crate::plugins::is_valid_plugin_id("post_extras"));
}

#[test]
fn btrfs_subvolumes_auto_created_and_mounted_dry_run() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = super::MountContext::new(
        std::path::PathBuf::from("/mnt/test-btrfs"),
        true,
        move |line| {
            if let Ok(mut g) = logs_c.lock() {
                g.push(line.to_string());
            }
        },
    );
    let subvols = super::format_and_mount_root(
        &mut ctx,
        "/dev/sda2",
        crate::model::FilesystemType::Btrfs,
        &cfg,
        crate::model::SwapMode::File,
        true,
        false,
    )
    .expect("format_and_mount_root dry-run");

    let names: Vec<&str> = subvols.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(names, vec!["/@", "/@home", "/@swap", "/@cache", "/@log"]);

    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    for expected in [
        "btrfs subvolume create /tmp/parch-btrfs-top/@",
        "btrfs subvolume create /tmp/parch-btrfs-top/@home",
        "btrfs subvolume create /tmp/parch-btrfs-top/@cache",
        "btrfs subvolume create /tmp/parch-btrfs-top/@log",
        "btrfs subvolume create /tmp/parch-btrfs-top/@swap",
    ] {
        assert!(
            joined.contains(expected),
            "missing '{expected}' in log:\n{joined}"
        );
    }
}

#[test]
fn luks2_format_and_open_dry_run_logs_safe_commands_and_tracks_teardown() {
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = super::MountContext::new(
        std::path::PathBuf::from("/mnt/test-luks2"),
        true,
        move |line| {
            if let Ok(mut g) = logs_c.lock() {
                g.push(line.to_string());
            }
        },
    );
    let mut prepared = super::PreparedTarget::default();
    let mapper = super::luks2::format_and_open(
        &mut ctx,
        &mut prepared,
        "/dev/vda2".to_string(),
        "vgparch",
        "dry-run-secret",
        false,
    )
    .expect("luks2 dry-run");
    assert_eq!(mapper, "/dev/mapper/parch_crypt");
    assert_eq!(prepared.luks_mapper_name, "parch_crypt");
    assert_eq!(prepared.luks_backing_partition, "/dev/vda2");

    ctx.cleanup();
    let lines = logs.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        lines,
        vec![
            "$ cryptsetup luksFormat --type luks2 --pbkdf pbkdf2 --batch-mode --key-file=- /dev/vda2",
            "$ cryptsetup open --key-file=- /dev/vda2 parch_crypt",
            "$ cryptsetup close parch_crypt",
        ]
    );
    assert!(!lines.join("\n").contains("dry-run-secret"));
}

#[test]
fn luks2_tpm2_dry_run_enrolls_tpm2_and_recovery_key() {
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = super::MountContext::new(
        std::path::PathBuf::from("/mnt/test-luks-tpm2"),
        true,
        move |line| {
            if let Ok(mut g) = logs_c.lock() {
                g.push(line.to_string());
            }
        },
    );
    let mut prepared = super::PreparedTarget::default();
    let mapper = super::luks2::format_and_open(
        &mut ctx,
        &mut prepared,
        "/dev/vda2".to_string(),
        "vgparch",
        "",
        true,
    )
    .expect("luks2 tpm2 dry-run");
    assert_eq!(mapper, "/dev/mapper/parch_crypt");
    assert!(prepared.luks_use_tpm2);
    ctx.cleanup();
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    assert!(joined.contains("systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=0+7"));
    assert!(joined.contains("--recovery-key"));
    assert!(joined.contains("luksRemoveKey"));
}

#[test]
fn ext4_root_and_common_swapfile_dry_run_preserve_commands() {
    let cfg = toml::Value::Table(Default::default());
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let logs_c = std::sync::Arc::clone(&logs);
    let mut ctx = super::MountContext::new(
        std::path::PathBuf::from("/mnt/test-ext4"),
        true,
        move |line| {
            if let Ok(mut g) = logs_c.lock() {
                g.push(line.to_string());
            }
        },
    );
    let subvols = super::format_and_mount_root(
        &mut ctx,
        "/dev/vda2",
        FilesystemType::Ext4,
        &cfg,
        SwapMode::File,
        true,
        false,
    )
    .expect("ext4 root dry-run");
    assert!(subvols.is_empty());

    let mut prepared = super::PreparedTarget {
        root_partition: "/dev/vda2".to_string(),
        filesystem: FilesystemType::Ext4,
        ..Default::default()
    };
    super::setup_swapfile(&mut ctx, &mut prepared, SwapMode::File, 1024, 0)
        .expect("swapfile dry-run");
    assert_eq!(prepared.swapfile_path, "/swapfile");

    let lines = logs.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        lines,
        vec![
            "$ mkfs.ext4 -F -L ParchRoot /dev/vda2",
            "$ mount /dev/vda2 /mnt/test-ext4",
            "$ dd if=/dev/zero of=/mnt/test-ext4/swapfile bs=1M count=1024 status=none",
            "$ chmod 600 /mnt/test-ext4/swapfile",
            "$ mkswap /mnt/test-ext4/swapfile",
            "$ swapon /mnt/test-ext4/swapfile",
        ]
    );
}

fn native_btrfs_probe() -> SystemProbe {
    SystemProbe {
        is_uefi: true,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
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
    }
}

fn valid_native_btrfs_plan() -> StoragePlan {
    StoragePlan {
        mode: PartitionMode::Erase,
        filesystem: FilesystemType::Btrfs,
        swap_mode: SwapMode::None,
        raid_enabled: true,
        raid_backend: RaidBackend::Btrfs,
        raid_level: RaidLevel::Raid1,
        raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
        ..Default::default()
    }
}

fn run_native_prepare(
    plan: StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
    target: &str,
) -> (eyre::Result<PreparedTarget>, String) {
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let logs_c = Arc::clone(&logs);
    let mut ctx = MountContext::new(PathBuf::from(target), true, move |line| {
        if let Ok(mut guard) = logs_c.lock() {
            guard.push(line.to_string());
        }
    });
    let req = InstallRequest {
        storage: plan,
        ..Default::default()
    };
    let result = prepare_storage(&req, probe, cfg, &mut ctx);
    let joined = logs
        .lock()
        .map(|guard| guard.join("\n"))
        .unwrap_or_default();
    (result, joined)
}

#[test]
fn validate_btrfs_raid_plan_accepts_valid_and_rejects_unsupported_inputs() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let plan = valid_native_btrfs_plan();
    assert!(validate_btrfs_raid_plan(&plan, &probe, &cfg).is_ok());

    // Native validation is inert unless raid_enabled + Btrfs backend are both selected.
    let mut disabled = plan.clone();
    disabled.raid_enabled = false;
    assert!(validate_btrfs_raid_plan(&disabled, &probe, &cfg).is_ok());
    let mut mdadm = plan.clone();
    mdadm.raid_backend = RaidBackend::Mdadm;
    assert!(validate_btrfs_raid_plan(&mdadm, &probe, &cfg).is_ok());

    let mut denied_cfg = cfg.clone();
    if let Some(partition) = denied_cfg
        .get_mut("partition")
        .and_then(Value::as_table_mut)
    {
        partition.insert("allow_software_raid".into(), Value::Boolean(false));
    }
    assert!(validate_btrfs_raid_plan(&plan, &probe, &denied_cfg).is_err());

    let cases: Vec<(&str, StoragePlan, SystemProbe)> = vec![
        (
            "non-erase mode",
            StoragePlan {
                mode: PartitionMode::Manual,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "BIOS firmware",
            plan.clone(),
            SystemProbe {
                is_uefi: false,
                ..probe.clone()
            },
        ),
        (
            "ext4 filesystem",
            StoragePlan {
                filesystem: FilesystemType::Ext4,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "raid level none",
            StoragePlan {
                raid_level: RaidLevel::None,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "raid level raid0",
            StoragePlan {
                raid_level: RaidLevel::Raid0,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "swap file",
            StoragePlan {
                swap_mode: SwapMode::File,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "hibernate swap",
            StoragePlan {
                swap_mode: SwapMode::PartitionHibernate,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "LVM",
            StoragePlan {
                erase_use_lvm: true,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "encryption",
            StoragePlan {
                encrypt: true,
                luks_passphrase: "secret".into(),
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "separate home",
            StoragePlan {
                erase_separate_home: true,
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "only one disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "three disks",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into(), "/dev/sdd".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "duplicate disks",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sda".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "unsafe path",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/../dev/sdb".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "relative path",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "sdb".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "partition path instead of whole disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb1".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "unknown disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdz".into()],
                ..plan.clone()
            },
            probe.clone(),
        ),
        (
            "live media disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdc".into()],
                ..plan.clone()
            },
            SystemProbe {
                disks: vec![
                    probe.disks[0].clone(),
                    probe.disks[1].clone(),
                    DiskInfo {
                        path: "/dev/sdc".into(),
                        name: "sdc".into(),
                        size_bytes: 80 * 1024 * 1024 * 1024,
                        is_live_media: true,
                        ..Default::default()
                    },
                ],
                ..probe.clone()
            },
        ),
        (
            "mounted member",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..plan.clone()
            },
            SystemProbe {
                disks: vec![
                    probe.disks[0].clone(),
                    DiskInfo {
                        partitions: vec![PartitionInfo {
                            path: "/dev/sdb1".into(),
                            mountpoint: "/mnt/data".into(),
                            ..Default::default()
                        }],
                        ..probe.disks[1].clone()
                    },
                ],
                ..probe.clone()
            },
        ),
        (
            "undersized member",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..plan.clone()
            },
            SystemProbe {
                disks: vec![
                    probe.disks[0].clone(),
                    DiskInfo {
                        size_bytes: 4 * 1024 * 1024 * 1024,
                        ..probe.disks[1].clone()
                    },
                ],
                ..probe.clone()
            },
        ),
        (
            "zero-size unknown member",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..plan.clone()
            },
            SystemProbe {
                disks: vec![
                    probe.disks[0].clone(),
                    DiskInfo {
                        size_bytes: 0,
                        ..probe.disks[1].clone()
                    },
                ],
                ..probe.clone()
            },
        ),
    ];

    for (name, bad_plan, bad_probe) in cases {
        assert!(
            validate_btrfs_raid_plan(&bad_plan, &bad_probe, &cfg).is_err(),
            "expected native Btrfs validation failure for case: {name}"
        );
    }
}

#[test]
fn native_btrfs_raid1_dry_run_full_valid_path() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let plan = valid_native_btrfs_plan();
    let (result, joined) = run_native_prepare(plan, &probe, &cfg, "/mnt/test-native-btrfs");
    let prepared = result.expect("native Btrfs RAID1 dry-run should succeed");

    assert_eq!(
        prepared.btrfs_raid_members,
        vec!["/dev/sda3".to_string(), "/dev/sdb3".to_string()]
    );
    assert_eq!(prepared.root_partition, "/dev/sda3");
    assert_eq!(prepared.efi_partition, "/dev/sda1");
    assert_eq!(prepared.boot_partition, "/dev/sda2");
    assert_eq!(
        prepared.secondary_efi_partitions,
        vec!["/dev/sdb1".to_string()]
    );
    assert_eq!(
        prepared.secondary_boot_partitions,
        vec!["/dev/sdb2".to_string()]
    );
    assert!(prepared.raid_devices.is_empty());
    assert!(prepared.raid_member_disks.is_empty());
    assert!(prepared.swap_partition.is_empty());
    assert!(prepared.swapfile_path.is_empty());
    assert_eq!(prepared.filesystem, FilesystemType::Btrfs);

    let subvol_names: Vec<&str> = prepared
        .btrfs_subvolumes
        .iter()
        .map(|(_, sub)| sub.as_str())
        .collect();
    assert_eq!(subvol_names, vec!["/@", "/@home", "/@cache", "/@log"]);

    for expected in [
        "$ wipefs -af /dev/sda",
        "$ wipefs -af /dev/sdb",
        "$ sfdisk --wipe always /dev/sda",
        "$ sfdisk --wipe always /dev/sdb",
        "$ mkfs.fat -F32 -n EFI /dev/sda1",
        "$ mkfs.fat -F32 -n EFI /dev/sdb1",
        "$ mkfs.ext4 -F -L ParchBoot /dev/sda2",
        "$ mkfs.ext4 -F -L ParchBoot /dev/sdb2",
        "$ mkfs.btrfs -f -L ParchRoot -d raid1 -m raid1 /dev/sda3 /dev/sdb3",
        "$ btrfs device scan /dev/sda3 /dev/sdb3",
    ] {
        assert!(
            joined.contains(expected),
            "missing expected command '{expected}' in log:\n{joined}"
        );
    }
    assert!(
        !joined.contains("mdadm"),
        "native Btrfs RAID1 must not invoke mdadm:\n{joined}"
    );
    assert!(
        !joined.contains("A19D880F"),
        "native Btrfs RAID1 must not use mdadm partition types:\n{joined}"
    );
    assert!(
        !joined.contains("--all-devices"),
        "device scan must be limited to the two member devices:\n{joined}"
    );
    assert!(
        !joined.contains("--device"),
        "device scan must use positional member paths, not an unsupported --device flag:\n{joined}"
    );
    assert!(
        !joined.contains("degraded"),
        "native Btrfs mounts must not force degraded mode:\n{joined}"
    );
    assert!(
        !joined.contains("mkswap")
            && !joined.contains("swapon ")
            && !joined.contains("ParchSwap")
            && !joined.contains("@swap"),
        "native Btrfs RAID1 must not create swap or swap subvolumes:\n{joined}"
    );

    let scan_idx = joined
        .find("$ btrfs device scan /dev/sda3 /dev/sdb3")
        .expect("scan command present");
    let top_mount_idx = joined
        .find("$ mount -o subvolid=5 /dev/sda3 /tmp/parch-btrfs-top")
        .expect("top-level Btrfs mount present");
    let root_mount_idx = joined
        .find("$ mount -o noatime,compress=zstd:3,space_cache=v2,subvol=@ /dev/sda3 /mnt/test-native-btrfs")
        .expect("root Btrfs subvolume mount present");
    assert!(
        scan_idx < top_mount_idx && top_mount_idx < root_mount_idx,
        "member scan must precede top-level and root subvolume mounts:\n{joined}"
    );

    let fstab = render_fstab(&prepared, true);
    assert!(
        fstab.contains("UUID=00000000-0000-0000-0000-000000000000 / btrfs"),
        "fstab must resolve UUID through the existing root member path: {fstab}"
    );
}

#[test]
fn native_btrfs_raid1_rejects_invalid_plans_before_any_write() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let base = valid_native_btrfs_plan();

    let mut mounted_probe = probe.clone();
    if let Some(disk) = mounted_probe.disks.get_mut(1) {
        disk.partitions.push(PartitionInfo {
            path: "/dev/sdb2".into(),
            mountpoint: "/home".into(),
            ..Default::default()
        });
    }
    let mut live_probe = probe.clone();
    if let Some(disk) = live_probe.disks.get_mut(1) {
        disk.is_live_media = true;
    }
    let mut small_probe = probe.clone();
    if let Some(disk) = small_probe.disks.get_mut(1) {
        disk.size_bytes = 4 * 1024 * 1024 * 1024;
    }

    let cases: Vec<(&str, StoragePlan, SystemProbe)> = vec![
        (
            "duplicate disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sda".into()],
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "invalid path",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/../etc/passwd".into()],
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "unknown disk",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdz".into()],
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "live media",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..base.clone()
            },
            live_probe,
        ),
        (
            "mounted member",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..base.clone()
            },
            mounted_probe,
        ),
        (
            "undersized member",
            StoragePlan {
                raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
                ..base.clone()
            },
            small_probe,
        ),
        (
            "swap enabled",
            StoragePlan {
                swap_mode: SwapMode::File,
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "LVM enabled",
            StoragePlan {
                erase_use_lvm: true,
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "encryption enabled",
            StoragePlan {
                encrypt: true,
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "separate home enabled",
            StoragePlan {
                erase_separate_home: true,
                ..base.clone()
            },
            probe.clone(),
        ),
        (
            "BIOS firmware",
            base.clone(),
            SystemProbe {
                is_uefi: false,
                ..probe.clone()
            },
        ),
        (
            "unsupported RAID level",
            StoragePlan {
                raid_level: RaidLevel::Raid0,
                ..base.clone()
            },
            probe.clone(),
        ),
    ];

    for (name, plan, case_probe) in cases {
        let (result, joined) =
            run_native_prepare(plan, &case_probe, &cfg, "/mnt/test-native-btrfs-invalid");
        assert!(result.is_err(), "expected failure for case: {name}");
        for forbidden in ["wipefs", "sfdisk", "mkfs", "mdadm", "btrfs device scan"] {
            assert!(
                !joined.contains(forbidden),
                "case '{name}' must fail before any write/tool '{forbidden}':\n{joined}"
            );
        }
    }
}

#[test]
fn native_btrfs_backend_is_disabled_when_raid_enabled_false() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let plan = StoragePlan {
        mode: PartitionMode::Erase,
        target_disk: "/dev/sda".into(),
        filesystem: FilesystemType::Btrfs,
        swap_mode: SwapMode::None,
        raid_enabled: false,
        raid_backend: RaidBackend::Btrfs,
        raid_level: RaidLevel::Raid1,
        raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
        ..Default::default()
    };
    let (result, joined) = run_native_prepare(plan, &probe, &cfg, "/mnt/test-native-disabled");
    let prepared = result.expect("native Btrfs path must be disabled when raid_enabled is false");
    assert!(prepared.btrfs_raid_members.is_empty());
    assert_eq!(prepared.root_partition, "/dev/sda2");
    assert!(!joined.contains("mdadm"));
    assert!(!joined.contains("-d raid1"));
    assert!(!joined.contains("-m raid1"));
    assert!(!joined.contains("btrfs device scan"));
    assert!(!joined.contains("/dev/sdb"));
}

#[test]
fn native_btrfs_backend_rejected_in_non_erase_modes_before_any_storage_behavior() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let base = valid_native_btrfs_plan();

    let manual_plan = StoragePlan {
        mode: PartitionMode::Manual,
        manual: Some(ManualPartitionConfig {
            root_partition: "/dev/sda2".into(),
            efi_partition: "/dev/sda1".into(),
            root_filesystem: FilesystemType::Btrfs,
            format_root: true,
            format_efi: true,
            ..Default::default()
        }),
        ..base.clone()
    };
    let refresh_plan = StoragePlan {
        mode: PartitionMode::Refresh,
        refresh_root_partition: "/dev/sda2".into(),
        refresh_efi_partition: "/dev/sda1".into(),
        ..base.clone()
    };
    let alongside_plan = StoragePlan {
        mode: PartitionMode::Alongside,
        alongside: Some(AlongsideConfig {
            disk_path: "/dev/sda".into(),
            new_root_number: 3,
            efi_partition: "/dev/sda1".into(),
            filesystem: FilesystemType::Btrfs,
            ..Default::default()
        }),
        ..base
    };

    for (name, plan) in [
        ("Manual", manual_plan),
        ("Refresh", refresh_plan),
        ("Alongside", alongside_plan),
    ] {
        let (result, joined) =
            run_native_prepare(plan, &probe, &cfg, "/mnt/test-native-btrfs-wrong-mode");
        let err = result
            .expect_err(&format!("case '{name}' must be rejected"))
            .to_string();
        assert!(
            err.contains("only supported in Erase Disk mode"),
            "case '{name}' failed with unexpected error: {err}"
        );
        assert!(
            joined.is_empty(),
            "case '{name}' must fail before any storage behavior:\n{joined}"
        );
    }
}

#[test]
fn native_btrfs_raid_normalizes_canonical_alias_members_and_keeps_duplicate_detection() {
    let cfg = crate::config::load_config(None).expect("load default config");
    let dir = std::path::PathBuf::from(format!(
        "/dev/shm/parch-native-btrfs-alias-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test alias directory");
    let disk_a = dir.join("disk-a");
    let disk_b = dir.join("disk-b");
    let alias_a = dir.join("alias-a");
    std::fs::write(&disk_a, b"").expect("create disk-a");
    std::fs::write(&disk_b, b"").expect("create disk-b");
    std::os::unix::fs::symlink(&disk_a, &alias_a).expect("create alias-a");

    let disk_a_s = disk_a.to_string_lossy().to_string();
    let disk_b_s = disk_b.to_string_lossy().to_string();
    let alias_a_s = alias_a.to_string_lossy().to_string();
    let probe = SystemProbe {
        is_uefi: true,
        total_ram_bytes: 8 * 1024 * 1024 * 1024,
        disks: vec![
            DiskInfo {
                path: disk_a_s.clone(),
                name: "disk-a".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
            DiskInfo {
                path: disk_b_s.clone(),
                name: "disk-b".into(),
                size_bytes: 80 * 1024 * 1024 * 1024,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let plan = StoragePlan {
        raid_disks: vec![alias_a_s.clone(), disk_b_s.clone()],
        ..valid_native_btrfs_plan()
    };
    let (result, joined) = run_native_prepare(plan, &probe, &cfg, "/mnt/test-native-btrfs-alias");
    let prepared = result.expect("canonical alias should normalize to the probe-known whole disk");
    assert_eq!(
        prepared.btrfs_raid_members,
        vec![format!("{disk_a_s}3"), format!("{disk_b_s}3")]
    );
    assert_eq!(prepared.root_partition, format!("{disk_a_s}3"));
    assert!(joined
        .lines()
        .any(|line| line == format!("$ wipefs -af {disk_a_s}")));
    assert!(joined.contains(&format!("$ btrfs device scan {disk_a_s}3 {disk_b_s}3")));
    assert!(
        !joined.contains(&alias_a_s),
        "canonical alias must not be used for partition derivation or commands:\n{joined}"
    );

    let duplicate_plan = StoragePlan {
        raid_disks: vec![alias_a_s, disk_a_s],
        ..valid_native_btrfs_plan()
    };
    let (dup_result, dup_joined) = run_native_prepare(
        duplicate_plan,
        &probe,
        &cfg,
        "/mnt/test-native-btrfs-duplicate-alias",
    );
    assert!(
        dup_result.is_err(),
        "canonical alias duplicate must be rejected"
    );
    assert!(
        dup_joined.is_empty(),
        "duplicate must fail before any command:\n{dup_joined}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn raid_backend_ops_selects_serialized_backend_and_reports_capabilities() {
    let mdadm = super::raid_backend_ops(RaidBackend::Mdadm);
    assert_eq!(mdadm.backend(), RaidBackend::Mdadm);
    let mdadm_caps = mdadm.capabilities();
    assert!(!mdadm_caps.requires_uefi);
    assert!(mdadm_caps.supports_lvm);
    assert!(mdadm_caps.supports_encryption);
    assert!(mdadm_caps.supports_swap);
    assert!(mdadm_caps.supports_separate_home);
    assert_eq!(mdadm_caps.exact_member_count, None);
    assert!(!mdadm_caps.supports_level(RaidLevel::None));
    for level in RaidLevel::SELECTABLE {
        assert!(
            mdadm_caps.supports_level(level),
            "mdadm must advertise selectable level {level:?}"
        );
    }

    let btrfs = super::raid_backend_ops(RaidBackend::Btrfs);
    assert_eq!(btrfs.backend(), RaidBackend::Btrfs);
    let btrfs_caps = btrfs.capabilities();
    assert!(btrfs_caps.requires_uefi);
    assert!(!btrfs_caps.supports_lvm);
    assert!(!btrfs_caps.supports_encryption);
    assert!(!btrfs_caps.supports_swap);
    assert!(!btrfs_caps.supports_separate_home);
    assert_eq!(btrfs_caps.exact_member_count, Some(2));
    assert!(btrfs_caps.supports_level(RaidLevel::Raid1));
    for level in [
        RaidLevel::None,
        RaidLevel::Raid0,
        RaidLevel::Raid5,
        RaidLevel::Raid6,
        RaidLevel::Raid10,
    ] {
        assert!(
            !btrfs_caps.supports_level(level),
            "native Btrfs must not advertise unsupported level {level:?}"
        );
    }

    let cfg = crate::config::load_config(None).expect("load default config");
    let probe = native_btrfs_probe();
    let plan = valid_native_btrfs_plan();
    assert!(btrfs.validate_plan(&plan, &probe, &cfg).is_ok());
    let mdadm_plan = StoragePlan {
        mode: PartitionMode::Erase,
        target_disk: "/dev/sda".into(),
        raid_enabled: true,
        raid_backend: RaidBackend::Mdadm,
        raid_level: RaidLevel::Raid1,
        raid_disks: vec!["/dev/sda".into(), "/dev/sdb".into()],
        ..Default::default()
    };
    assert!(mdadm.validate_plan(&mdadm_plan, &probe, &cfg).is_ok());
    assert!(mdadm
        .validate_plan(
            &StoragePlan {
                raid_level: RaidLevel::None,
                ..mdadm_plan
            },
            &probe,
            &cfg
        )
        .is_err());
}

#[test]
fn filesystem_backend_capabilities_cover_all_supported_filesystems() {
    let expected = [
        ("btrfs", true, true, true),
        ("ext4", true, true, true),
        ("fat32", true, true, true),
        ("xfs", true, true, false),
        ("ntfs", false, true, true),
        ("swap", true, false, false),
    ];
    for (id, format, grow, shrink) in expected {
        let backend = super::filesystem_backend(id).expect("filesystem backend must exist");
        assert_eq!(backend.id(), id);
        let caps = backend.capabilities();
        assert_eq!(caps.format, format, "{id} format capability");
        assert_eq!(caps.resize_grow, grow, "{id} grow capability");
        assert_eq!(caps.resize_shrink, shrink, "{id} shrink capability");
    }

    assert_eq!(
        super::filesystem_backend("vfat").map(|b| b.id()),
        Some("fat32")
    );
    assert_eq!(
        super::filesystem_backend("ntfs3").map(|b| b.id()),
        Some("ntfs")
    );
    assert_eq!(
        super::filesystem_backend("linux-swap").map(|b| b.id()),
        Some("swap")
    );
    assert_eq!(
        super::filesystem_backend("ext3").map(|b| b.id()),
        Some("ext4")
    );
    assert!(super::filesystem_backend("zfs").is_none());
}

#[test]
fn filesystem_format_and_resize_dispatch_preserves_dry_run_behavior() {
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let logs_c = Arc::clone(&logs);
    let ctx = MountContext::new(PathBuf::from("/mnt/dry-fs"), true, move |line| {
        if let Ok(mut guard) = logs_c.lock() {
            guard.push(line.to_string());
        }
    });

    for (fs, label, expected) in [
        (
            "btrfs",
            "ParchRoot",
            "$ mkfs.btrfs -f -L ParchRoot /dev/vda1",
        ),
        ("ext4", "ParchRoot", "$ mkfs.ext4 -F -L ParchRoot /dev/vda1"),
        ("vfat", "EFI", "$ mkfs.fat -F32 -n EFI /dev/vda1"),
        ("xfs", "ParchData", "$ mkfs.xfs -f -L ParchData /dev/vda1"),
        ("linux-swap", "Swap", "$ mkswap -L Swap /dev/vda1"),
    ] {
        super::filesystem::format_partition(&ctx, "/dev/vda1", fs, label)
            .unwrap_or_else(|e| panic!("format {fs} failed: {e}"));
        let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
        assert!(
            joined.lines().any(|line| line == expected),
            "missing '{expected}' after formatting {fs}:\n{joined}"
        );
    }

    let before = logs.lock().map(|g| g.len()).unwrap_or_default();
    super::filesystem::format_partition(&ctx, "/dev/vda1", "ntfs", "NTFS")
        .expect("ntfs format remains a no-op");
    super::filesystem::format_partition(&ctx, "/dev/vda1", "unknown", "X")
        .expect("unknown format remains a no-op");
    assert_eq!(
        logs.lock().map(|g| g.len()).unwrap_or_default(),
        before,
        "unsupported formatters must not emit commands"
    );

    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "ext4", 4096, true)
        .expect("ext4 grow dry-run");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "ext3", 1000, false)
        .expect("ext3 shrink dry-run");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "btrfs", 2048, true)
        .expect("btrfs grow dry-run");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "ntfs", 1000, false)
        .expect("ntfs shrink dry-run");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "fat32", 1024, false)
        .expect("fat32 resize dry-run");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "xfs", 4096, true)
        .expect("xfs grow dry-run");
    let joined = logs.lock().map(|g| g.join("\n")).unwrap_or_default();
    for expected in [
        "$ resize2fs /dev/vda1",
        "$ resize2fs /dev/vda1 998M",
        "$ btrfs filesystem resize max /tmp/parch-btrfs-resize",
        "$ ntfsresize -f -s 1046478848 /dev/vda1",
    ] {
        assert!(
            joined.lines().any(|line| line == expected),
            "missing resize command '{expected}':\n{joined}"
        );
    }

    let before = logs.lock().map(|g| g.len()).unwrap_or_default();
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "swap", 1024, true)
        .expect("swap grow fallback remains a no-op");
    super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "linux-swap", 1024, true)
        .expect("linux-swap grow fallback remains a no-op");
    assert_eq!(logs.lock().map(|g| g.len()).unwrap_or_default(), before);
    let err = super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "linux-swap", 1024, false)
        .expect_err("swap shrink must remain unsupported")
        .to_string();
    assert!(
        err.contains("Shrinking 'linux-swap' filesystem is not supported"),
        "unexpected swap shrink error: {err}"
    );
    let err = super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "xfs", 1024, false)
        .expect_err("xfs shrink must remain unsupported")
        .to_string();
    assert!(
        err.contains("Shrinking XFS filesystems is not supported"),
        "unexpected xfs shrink error: {err}"
    );
    let err = super::filesystem::resize_filesystem(&ctx, "/dev/vda1", "zfs", 1024, false)
        .expect_err("unknown shrink must remain unsupported")
        .to_string();
    assert!(
        err.contains("Shrinking 'zfs' filesystem is not supported"),
        "unexpected unknown shrink error: {err}"
    );
}
