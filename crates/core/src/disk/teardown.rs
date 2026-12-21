use eyre::{bail, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use super::device::{block_dev_basename, collect_leaf_block_devices, parent_disk_path};
use super::{luks2, MountContext};
use crate::model::SystemProbe;

pub(super) fn ensure_not_live_media(disk_path: &str, probe: &SystemProbe) -> Result<()> {
    let trimmed = disk_path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let leaves = collect_leaf_block_devices(trimmed);
    for leaf in leaves {
        let leaf_disk = parent_disk_path(&leaf);
        let leaf_can = fs::canonicalize(&leaf_disk)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| leaf_disk.clone());
        for d in probe.disks.iter().filter(|d| d.is_live_media) {
            let d_can = fs::canonicalize(&d.path)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| d.path.clone());
            if d.path == trimmed
                || d.path == leaf
                || d.path == leaf_disk
                || d_can == leaf_can
                || d.partitions
                    .iter()
                    .any(|p| p.path == trimmed || p.path == leaf)
            {
                bail!("Refusing destructive operation on live boot media device {trimmed}.");
            }
        }
    }
    Ok(())
}

fn read_active_swaps() -> BTreeSet<String> {
    let mut swaps = BTreeSet::new();
    if let Ok(txt) = fs::read_to_string("/proc/swaps") {
        for line in txt.lines().skip(1) {
            if let Some(dev) = line.split_whitespace().next() {
                swaps.insert(dev.to_string());
            }
        }
    }
    swaps
}

fn unmount_device_targets(ctx: &MountContext, dev_path: &str) {
    if dev_path.is_empty() {
        return;
    }
    if let Ok(out) = Command::new("findmnt")
        .args(["-nr", "-o", "TARGET", dev_path])
        .output()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for target in stdout.lines().rev() {
            let t = target.trim();
            if t.is_empty() {
                continue;
            }
            let res = ctx.run("umount", &[t], None, false);
            if res.map(|o| o.code != 0).unwrap_or(true) {
                let _ = ctx.run("umount", &["-l", t], None, false);
            }
        }
    }
}

fn teardown_lsblk_node(
    ctx: &MountContext,
    node: &serde_json::Value,
    active_swaps: &BTreeSet<String>,
) {
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            teardown_lsblk_node(ctx, child, active_swaps);
        }
    }

    let name = node
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let dev_path = node
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if name.is_empty() {
                String::new()
            } else {
                format!("/dev/{name}")
            }
        });
    if dev_path.is_empty() {
        return;
    }
    let dev_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let mountpoint = node
        .get("mountpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    if active_swaps.contains(&dev_path) || mountpoint == "[SWAP]" {
        let _ = ctx.run("swapoff", &[&dev_path], None, false);
    }
    unmount_device_targets(ctx, &dev_path);

    if dev_type == "lvm" {
        if let Ok(out) = Command::new("lvs")
            .args(["--noheadings", "-o", "vg_name", &dev_path])
            .output()
        {
            let vg = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !vg.is_empty() {
                let _ = ctx.run("vgchange", &["-an", &vg], None, false);
            }
        }
        if Path::new(&dev_path).exists() {
            let _ = ctx.run("dmsetup", &["remove", "-f", &dev_path], None, false);
        }
    } else if dev_type == "crypt" {
        let target = if name.is_empty() { &dev_path } else { &name };
        luks2::close(ctx, target);
        if Path::new(&dev_path).exists() {
            let _ = ctx.run("dmsetup", &["remove", "-f", target], None, false);
        }
    } else if dev_type.starts_with("raid") || name.starts_with("md") {
        let _ = ctx.run("mdadm", &["--stop", &dev_path], None, false);
    }
}

fn teardown_sys_holders(
    ctx: &MountContext,
    dev_name: &str,
    active_swaps: &BTreeSet<String>,
    depth: u8,
) {
    if dev_name.is_empty() || depth > 4 {
        return;
    }
    let holders_dir = Path::new("/sys/class/block").join(dev_name).join("holders");
    let Ok(entries) = fs::read_dir(holders_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let holder_name = entry.file_name().to_string_lossy().to_string();
        if holder_name.is_empty() {
            continue;
        }
        teardown_sys_holders(ctx, &holder_name, active_swaps, depth + 1);

        let dm_name_path = Path::new("/sys/class/block")
            .join(&holder_name)
            .join("dm/name");
        let dm_name = fs::read_to_string(dm_name_path)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let holder_dev = if let Some(ref dm) = dm_name {
            format!("/dev/mapper/{dm}")
        } else {
            format!("/dev/{holder_name}")
        };
        if active_swaps.contains(&holder_dev)
            || active_swaps.contains(&format!("/dev/{holder_name}"))
        {
            let _ = ctx.run("swapoff", &[&holder_dev], None, false);
        }
        unmount_device_targets(ctx, &holder_dev);
        unmount_device_targets(ctx, &format!("/dev/{holder_name}"));

        if let Some(dm) = dm_name {
            luks2::close(ctx, &dm);
            if Path::new(&format!("/dev/mapper/{dm}")).exists() {
                let _ = ctx.run("dmsetup", &["remove", "-f", &dm], None, false);
            }
        }
    }
}

/// Unmount filesystems, disable swap, and tear down child holders WITHOUT stopping/deactivating
/// `dev_path` itself (safe to call on LVM LVs, LUKS mappers, and mdadm arrays before mkfs/mount/pvcreate).
pub(super) fn unmount_and_teardown_holders(ctx: &MountContext, dev_path: &str) {
    if dev_path.is_empty() {
        return;
    }
    if ctx.dry_run {
        let _ = ctx.run("swapoff", &[dev_path], None, false);
        let _ = ctx.run("umount", &[dev_path], None, false);
        return;
    }
    let active_swaps = read_active_swaps();
    let base = block_dev_basename(dev_path);
    teardown_sys_holders(ctx, base, &active_swaps, 0);
    if active_swaps.contains(dev_path) {
        let _ = ctx.run("swapoff", &[dev_path], None, false);
    }
    unmount_device_targets(ctx, dev_path);
    let _ = ctx.run("udevadm", &["settle"], None, false);
}

/// Unmount filesystems, disable swap, deactivate LVM, and close LUKS/dm-crypt holders on `dev_path`.
pub(super) fn teardown_block_device(ctx: &MountContext, dev_path: &str) {
    if dev_path.is_empty() {
        return;
    }
    if ctx.dry_run {
        let _ = ctx.run("swapoff", &[dev_path], None, false);
        let _ = ctx.run("umount", &[dev_path], None, false);
        return;
    }

    let active_swaps = read_active_swaps();
    if let Ok(out) = Command::new("lsblk")
        .args(["-J", "-o", "NAME,PATH,TYPE,MOUNTPOINT", dev_path])
        .output()
    {
        if out.status.success() {
            if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                if let Some(devs) = parsed.get("blockdevices").and_then(|v| v.as_array()) {
                    for node in devs {
                        teardown_lsblk_node(ctx, node, &active_swaps);
                    }
                }
            }
        }
    }

    // Fallback: close any remaining kernel block holders (e.g. dm-crypt/dm-linear not shown cleanly)
    let base = block_dev_basename(dev_path);
    teardown_sys_holders(ctx, base, &active_swaps, 0);

    // Ensure target itself is unmounted/swapped off if it wasn't inside lsblk children
    let active_swaps_now = read_active_swaps();
    if active_swaps_now.contains(dev_path) {
        let _ = ctx.run("swapoff", &[dev_path], None, false);
    }
    unmount_device_targets(ctx, dev_path);
    let _ = ctx.run("udevadm", &["settle"], None, false);
}
