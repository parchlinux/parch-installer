use super::{parent_disk_path, sanitize_md_name, validate_lvm_vg_name, validate_raid_plan};
use crate::model::{DiskInfo, RaidLevel, SystemProbe};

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
