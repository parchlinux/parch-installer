
use super::*;

#[test]
fn test_recommended_home_partition_bytes_has_headroom_and_floor() {
    let gib = 1024 * 1024 * 1024;
    // Empty or small /home still recommends at least 2 GiB
    assert_eq!(recommended_home_partition_bytes(0), 2 * gib);
    assert_eq!(recommended_home_partition_bytes(500 * 1024 * 1024), 2 * gib);
    // 10 GiB /home -> 10 * 1.25 + 1 GiB = 13.5 GiB
    assert_eq!(
        recommended_home_partition_bytes(10 * gib),
        13 * gib + gib / 2
    );
}

#[test]
fn test_detect_refresh_home_subpath_btrfs_and_ext4() {
    let tmp = std::env::temp_dir().join(format!("parch_home_sub_{}", std::process::id()));
    fs::create_dir_all(tmp.join("@home/alireza")).expect("test operation failed");
    fs::create_dir_all(tmp.join("home")).expect("test operation failed");

    let found_btrfs = detect_refresh_home_subpath(&tmp, "btrfs").expect("test operation failed");
    assert_eq!(found_btrfs.0, "@home");

    let _ = fs::remove_dir_all(&tmp);

    let tmp2 = std::env::temp_dir().join(format!("parch_home_ext4_{}", std::process::id()));
    fs::create_dir_all(tmp2.join("home/user1")).expect("test operation failed");
    let found_ext4 = detect_refresh_home_subpath(&tmp2, "ext4").expect("test operation failed");
    assert_eq!(found_ext4.0, "home");

    let _ = fs::remove_dir_all(&tmp2);
}

#[test]
fn test_measure_refresh_home_data_bytes_skips_caches_configs_and_local() {
    let tmp = std::env::temp_dir().join(format!("parch_home_measure_{}", std::process::id()));
    fs::create_dir_all(tmp.join("alireza/Documents")).expect("test operation failed");
    fs::create_dir_all(tmp.join("alireza/.cache")).expect("test operation failed");
    fs::create_dir_all(tmp.join("alireza/.config")).expect("test operation failed");
    fs::create_dir_all(tmp.join("alireza/.local/share")).expect("test operation failed");
    fs::create_dir_all(tmp.join("lost+found")).expect("test operation failed");

    fs::write(tmp.join("alireza/Documents/notes.bin"), vec![b'a'; 8192])
        .expect("test operation failed");
    fs::write(tmp.join("alireza/.cache/big.bin"), vec![b'b'; 200_000])
        .expect("test operation failed");
    fs::write(tmp.join("alireza/.config/cfg.bin"), vec![b'c'; 50_000])
        .expect("test operation failed");
    fs::write(tmp.join("alireza/.local/share/db.bin"), vec![b'd'; 100_000])
        .expect("test operation failed");
    fs::write(tmp.join("lost+found/orphans"), vec![b'e'; 90_000]).expect("test operation failed");

    let measured = measure_refresh_home_data_bytes(&tmp);
    assert!(
        (8192..32768).contains(&measured),
        "expected only Documents/notes.bin (~8-12 KiB), got {measured} bytes"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_is_pci_display_class() {
    assert!(is_pci_display_class("0x030000")); // VGA compatible
    assert!(is_pci_display_class("0x030200")); // 3D controller (NVIDIA Optimus)
    assert!(is_pci_display_class("0x038000")); // Display controller
    assert!(!is_pci_display_class("0x020000")); // Ethernet controller
    assert!(!is_pci_display_class(""));
}
