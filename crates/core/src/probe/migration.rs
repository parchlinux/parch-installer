use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::run_cmd_stdout;
use crate::model::{DiskInfo, MigrationCandidate, MigrationItem, RefreshHomeProbe};

pub fn migration_folder_names(item: MigrationItem) -> &'static [&'static str] {
    match item {
        MigrationItem::Documents => &["Documents", "My Documents", "OneDrive/Documents"],
        MigrationItem::Downloads => &["Downloads"],
        MigrationItem::Pictures => &["Pictures", "My Pictures", "OneDrive/Pictures"],
        MigrationItem::Music => &["Music", "My Music"],
        MigrationItem::Videos => &["Videos", "My Videos"],
        MigrationItem::Desktop => &["Desktop", "OneDrive/Desktop"],
        MigrationItem::Bookmarks => &[],
    }
}

fn dir_size_fast(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let mut files_seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let p = entry.path();
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total = total.saturating_add(meta.len());
                    files_seen += 1;
                    if files_seen >= 2500 {
                        return total;
                    }
                }
            }
        }
    }
    total
}

fn inspect_user_home(
    home_dir: &Path,
    os_name: &str,
    username: &str,
    partition: &str,
) -> Option<MigrationCandidate> {
    let mut items = Vec::new();
    let mut total_bytes = 0u64;

    for item in MigrationItem::ALL {
        if item == MigrationItem::Bookmarks {
            continue;
        }
        for name in migration_folder_names(item) {
            let cand = home_dir.join(name);
            if cand.is_dir() && fs::read_dir(&cand).is_ok() {
                items.push(item);
                total_bytes = total_bytes.saturating_add(dir_size_fast(&cand));
                break;
            }
        }
    }

    let bookmark_paths = [
        ".config/google-chrome/Default/Bookmarks",
        ".config/chromium/Default/Bookmarks",
        ".mozilla/firefox",
        "AppData/Local/Google/Chrome/User Data/Default/Bookmarks",
        "AppData/Local/Microsoft/Edge/User Data/Default/Bookmarks",
        "AppData/Local/BraveSoftware/Brave-Browser/User Data/Default/Bookmarks",
        "AppData/Roaming/Mozilla/Firefox/Profiles",
    ];
    if bookmark_paths.iter().any(|rel| home_dir.join(rel).exists()) {
        items.push(MigrationItem::Bookmarks);
    }

    if items.is_empty() {
        return None;
    }

    Some(MigrationCandidate {
        id: format!("{partition}:{username}"),
        os_name: os_name.to_string(),
        username: username.to_string(),
        partition: partition.to_string(),
        available_items: items,
        total_bytes,
    })
}

pub fn scan_migration_candidates(disks: &[DiskInfo]) -> Vec<MigrationCandidate> {
    scan_migration_candidates_with_mode(disks, false)
}

/// Read-only variant used by dry-run paths: inspects only already-mounted
/// partitions and never creates temp directories or mounts/unmounts devices.
pub fn scan_migration_candidates_read_only(disks: &[DiskInfo]) -> Vec<MigrationCandidate> {
    scan_migration_candidates_with_mode(disks, true)
}

fn scan_migration_candidates_with_mode(
    disks: &[DiskInfo],
    read_only: bool,
) -> Vec<MigrationCandidate> {
    if !nix::unistd::geteuid().is_root() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    let temp_root = Path::new("/tmp/parch-installer-scan");
    if !read_only {
        let _ = fs::create_dir_all(temp_root);
    }

    for disk in disks {
        if disk.is_live_media {
            continue;
        }
        for part in &disk.partitions {
            let fs_l = part.fs_type.to_lowercase();
            if !matches!(fs_l.as_str(), "ext4" | "btrfs" | "xfs" | "ntfs" | "ntfs3") {
                continue;
            }

            let mut mounted_here = false;
            let mount_path = if !part.mountpoint.is_empty() {
                PathBuf::from(&part.mountpoint)
            } else if read_only {
                // Skip unmounted partitions instead of creating temp mountpoints or mounting them.
                continue;
            } else {
                let p = temp_root.join(&part.name);
                let _ = fs::create_dir_all(&p);
                let p_s = p.to_string_lossy().to_string();
                let mut ok = Command::new("mount")
                    .args(["-o", "ro", &part.path, &p_s])
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
                if !ok && matches!(fs_l.as_str(), "ntfs" | "ntfs3") {
                    ok = Command::new("mount")
                        .args(["-t", "ntfs-3g", "-o", "ro", &part.path, &p_s])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false);
                }
                if !ok {
                    continue;
                }
                mounted_here = true;
                p
            };

            let mut found_linux_home = false;
            for home_root in [mount_path.join("home"), mount_path.join("@home")] {
                if let Ok(rd) = fs::read_dir(&home_root) {
                    found_linux_home = true;
                    for entry in rd.flatten() {
                        let upath = entry.path();
                        let uname = entry.file_name().to_string_lossy().to_string();
                        if !upath.is_dir() || matches!(uname.as_str(), "lost+found" | "liveuser") {
                            continue;
                        }
                        if let Some(c) = inspect_user_home(&upath, "Linux", &uname, &part.path) {
                            candidates.push(c);
                        }
                    }
                }
            }

            // Support separate /home partitions where user directories sit directly at partition root
            if !found_linux_home
                && matches!(fs_l.as_str(), "ext4" | "btrfs" | "xfs")
                && !mount_path.join("etc").is_dir()
                && !mount_path.join("usr").is_dir()
                && !mount_path.join("@").is_dir()
            {
                if let Ok(rd) = fs::read_dir(&mount_path) {
                    for entry in rd.flatten() {
                        let upath = entry.path();
                        let uname = entry.file_name().to_string_lossy().to_string();
                        if !upath.is_dir()
                            || uname.starts_with('.')
                            || uname.starts_with('@')
                            || matches!(uname.as_str(), "lost+found" | "liveuser")
                        {
                            continue;
                        }
                        if let Some(c) = inspect_user_home(&upath, "Linux", &uname, &part.path) {
                            candidates.push(c);
                        }
                    }
                }
            }

            let win_users = mount_path.join("Users");
            if let Ok(rd) = fs::read_dir(&win_users) {
                for entry in rd.flatten() {
                    let upath = entry.path();
                    let uname = entry.file_name().to_string_lossy().to_string();
                    if !upath.is_dir()
                        || matches!(
                            uname.as_str(),
                            "Public" | "Default" | "Default User" | "All Users" | "defaultuser0"
                        )
                    {
                        continue;
                    }
                    if let Some(c) = inspect_user_home(&upath, "Windows", &uname, &part.path) {
                        candidates.push(c);
                    }
                }
            }

            if mounted_here {
                let _ = Command::new("umount").arg(&mount_path).output();
            }
        }
    }

    candidates
}

pub const MIN_SPLIT_REFRESH_ROOT_MIB: u64 = 12_288;

/// Computes minimum target size for a new `/home` partition (25% headroom + 1 GiB buffer, floor 2 GiB)
/// so ext4 reserved blocks, journal overhead, and Btrfs->ext4 decompression fit without running out of space.
pub fn recommended_home_partition_bytes(home_used_bytes: u64) -> u64 {
    home_used_bytes
        .saturating_mul(125)
        .checked_div(100)
        .unwrap_or(home_used_bytes)
        .saturating_add(1024 * 1024 * 1024)
        .max(2 * 1024 * 1024 * 1024)
}

pub fn detect_refresh_home_subpath(mount_root: &Path, fs_type: &str) -> Option<(String, PathBuf)> {
    let candidates: &[&str] = if fs_type.eq_ignore_ascii_case("btrfs") {
        &["@home", "@/home", "home"]
    } else {
        &["home"]
    };

    let mut first_existing: Option<(String, PathBuf)> = None;
    for rel in candidates {
        let p = mount_root.join(rel);
        if p.is_dir() {
            if first_existing.is_none() {
                first_existing = Some(((*rel).to_string(), p.clone()));
            }
            let has_entries = fs::read_dir(&p)
                .ok()
                .map(|mut rd| {
                    rd.any(|e| {
                        e.ok()
                            .map(|en| {
                                let name = en.file_name().to_string_lossy().to_string();
                                !matches!(name.as_str(), "lost+found" | "liveuser")
                            })
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if has_entries {
                return Some(((*rel).to_string(), p));
            }
        }
    }
    first_existing
}

fn measure_dir_bytes(path: &Path) -> Option<u64> {
    let p_str = path.to_string_lossy().to_string();
    let parse_du = |args: &[&str]| -> Option<u64> {
        let out = run_cmd_stdout("du", args);
        out.split_whitespace().next()?.parse::<u64>().ok()
    };
    let allocated = parse_du(&["-s", "-B1", "--", &p_str]);
    let apparent = parse_du(&["-sb", "--", &p_str]);
    match (allocated, apparent) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// Measures user data inside `home_root` matching `rsync --exclude=/lost+found --exclude=/.* --exclude=/*/.*`:
/// per-user `.cache`, `.config`, `.local` and other hidden dotfiles/dotdirs are excluded.
pub fn measure_refresh_home_data_bytes(home_root: &Path) -> u64 {
    let mut total: u64 = 0;
    let Ok(rd1) = fs::read_dir(home_root) else {
        return 0;
    };
    for entry in rd1.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "lost+found" {
            continue;
        }
        let path1 = entry.path();
        if path1.is_dir() && !entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
            if let Ok(rd2) = fs::read_dir(&path1) {
                for sub in rd2.flatten() {
                    let sname = sub.file_name().to_string_lossy().to_string();
                    if sname.starts_with('.') {
                        continue;
                    }
                    total = total.saturating_add(measure_dir_bytes(&sub.path()).unwrap_or(0));
                }
            }
        } else {
            total = total.saturating_add(measure_dir_bytes(&path1).unwrap_or(0));
        }
    }
    total
}

pub fn probe_refresh_home(root_partition: &str) -> RefreshHomeProbe {
    probe_refresh_home_with_mode(root_partition, false)
}

/// Read-only variant used by dry-run paths: never creates temporary mountpoints,
/// mounts, or unmounts filesystems. It can only inspect an already-mounted
/// non-Btrfs partition.
pub fn probe_refresh_home_read_only(root_partition: &str) -> RefreshHomeProbe {
    probe_refresh_home_with_mode(root_partition, true)
}

fn probe_refresh_home_with_mode(root_partition: &str, read_only: bool) -> RefreshHomeProbe {
    let mut res = RefreshHomeProbe {
        root_partition: root_partition.to_string(),
        ..Default::default()
    };
    if root_partition.trim().is_empty() {
        res.error = "No root partition specified.".to_string();
        return res;
    }

    let lsblk_fs = run_cmd_stdout("lsblk", &["-d", "-no", "FSTYPE", root_partition]);
    let fs_type = if !lsblk_fs.trim().is_empty() {
        lsblk_fs.trim().to_lowercase()
    } else {
        let mut args = vec!["-o", "value", "-s", "TYPE"];
        if read_only {
            args.extend(["-c", "/dev/null"]);
        }
        args.push(root_partition);
        run_cmd_stdout("blkid", &args).trim().to_lowercase()
    };
    res.root_fs = fs_type.clone();
    res.root_total_bytes = run_cmd_stdout("lsblk", &["-d", "-b", "-no", "SIZE", root_partition])
        .trim()
        .parse::<u64>()
        .unwrap_or(0);

    if fs_type == "crypto_luks" {
        res.error = format!(
            "Partition {root_partition} is encrypted (crypto_LUKS) and cannot be refreshed in-place."
        );
        return res;
    }
    if !matches!(fs_type.as_str(), "btrfs" | "ext4" | "ext3" | "xfs") {
        res.error = format!(
            "Partition {root_partition} uses unsupported filesystem '{}'. Choose an ext4 or btrfs Root partition.",
            if fs_type.is_empty() { "unknown" } else { &fs_type }
        );
        return res;
    }

    if !nix::unistd::geteuid().is_root() {
        res.error = "Root privileges required to inspect /home usage inside unmounted partition."
            .to_string();
        return res;
    }

    let existing_mnt = run_cmd_stdout(
        "findmnt",
        &["-n", "--first-only", "-o", "TARGET", root_partition],
    )
    .lines()
    .next()
    .map(str::trim)
    .unwrap_or("")
    .to_string();
    // For Btrfs we want the top-level subvolume (`subvolid=5`) so `@home` is always visible.
    let need_temp_mount = existing_mnt.is_empty() || fs_type == "btrfs";
    let tmp_mnt = PathBuf::from(format!(
        "/tmp/parch-probe-refresh-home-{}",
        std::process::id()
    ));
    let (mount_root, mounted_here) = if !need_temp_mount {
        (PathBuf::from(existing_mnt), false)
    } else if read_only {
        res.error = format!(
            "Read-only probe: {root_partition} requires a temporary mount to inspect its top-level filesystem; skipping mount."
        );
        return res;
    } else {
        if fs::create_dir_all(&tmp_mnt).is_err() {
            res.error = format!("Could not prepare temporary mountpoint for {root_partition}.");
            return res;
        }
        let _ = Command::new("umount").arg(&tmp_mnt).output();
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let primary_opts = if fs_type == "btrfs" {
            "ro,subvolid=5"
        } else {
            "ro"
        };
        let mut ok = Command::new("mount")
            .args(["-o", primary_opts, root_partition, &tmp_s])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok && fs_type == "btrfs" && !existing_mnt.is_empty() {
            // If another Btrfs subvolume is already mounted read-write, match RW options for subvolid=5.
            ok = Command::new("mount")
                .args(["-o", "subvolid=5", root_partition, &tmp_s])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        }
        if !ok {
            res.error = format!("Could not mount {root_partition} read-only to inspect /home.");
            return res;
        }
        (tmp_mnt, true)
    };

    if fs_type == "btrfs" {
        let m_s = mount_root.to_string_lossy().to_string();
        let out = run_cmd_stdout("btrfs", &["filesystem", "usage", "-b", &m_s]);
        for line in out.lines() {
            if let Some(rest) = line.trim().strip_prefix("Used:") {
                if let Some(bytes) = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    res.root_used_bytes = bytes;
                    break;
                }
            }
        }
    } else {
        let m_s = mount_root.to_string_lossy().to_string();
        let df_out = run_cmd_stdout("df", &["-B1", "--output=used", &m_s]);
        if let Some(bytes) = df_out
            .lines()
            .nth(1)
            .and_then(|l| l.trim().parse::<u64>().ok())
        {
            res.root_used_bytes = bytes;
        }
    }

    if let Some((subpath, full_home)) = detect_refresh_home_subpath(&mount_root, &fs_type) {
        res.has_home_dir = true;
        res.home_source_subpath = subpath;
        let used = measure_refresh_home_data_bytes(&full_home);
        res.home_used_bytes = used;
        res.min_recommended_home_bytes = recommended_home_partition_bytes(used);
    } else {
        res.has_home_dir = false;
        res.error = format!("No /home or @home directory found inside {root_partition} to move.");
    }

    if mounted_here {
        let _ = Command::new("umount").arg(&mount_root).output();
    }

    res
}
