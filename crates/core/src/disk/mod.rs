mod btrfs;
mod fstab;
mod lvm_raid;
mod operations;
mod prepare;
#[cfg(test)]
mod tests;

use btrfs::{
    delete_btrfs_subvolume_recursive, ensure_clean_temp_mount, format_and_mount_root,
    setup_swapfile,
};
pub use fstab::{configured_btrfs_subvolumes, render_fstab, write_fstab};
pub use lvm_raid::{
    apply_manual_raid_and_lvm_ops, sanitize_md_name, validate_lvm_vg_name, validate_raid_plan,
    write_mdadm_conf,
};
use lvm_raid::{
    create_mdadm_array, ensure_manual_device_not_live, infer_lvm_vg_from_path, setup_lvm_layout,
    wipe_and_partition_raid_disk,
};
pub use operations::apply_partition_operations;
use operations::{mkfs_partition, wipe_and_partition_disk};
pub use prepare::prepare_storage;

use eyre::{bail, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::model::{FilesystemType, SwapMode, SystemProbe};

pub fn partition_path(disk_path: &str, number: u32) -> String {
    let last_digit = disk_path.chars().last().is_some_and(|c| c.is_ascii_digit());
    if last_digit {
        format!("{disk_path}p{number}")
    } else {
        format!("{disk_path}{number}")
    }
}

fn resolve_dm_backing_partition(dm_path: &str) -> String {
    let mut current = PathBuf::from(dm_path);
    for _ in 0..8 {
        let Some(name) = current.file_name().and_then(|n| n.to_str()) else {
            break;
        };
        if !name.starts_with("dm-") {
            return current.to_string_lossy().to_string();
        }
        let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
        let next = fs::read_dir(&slaves_dir)
            .ok()
            .and_then(|mut rd| rd.find_map(|e| e.ok()))
            .map(|e| PathBuf::from("/dev").join(e.file_name()));
        match next {
            Some(p) => current = p,
            None => break,
        }
    }
    dm_path.to_string()
}

fn is_whole_block_device(dev_path: &str) -> bool {
    let base = block_dev_basename(dev_path);
    if base.is_empty() {
        return false;
    }
    let sys_entry = Path::new("/sys/class/block").join(base);
    sys_entry.is_dir() && !sys_entry.join("partition").exists()
}

pub(super) fn collect_leaf_block_devices(dev_path: &str) -> Vec<String> {
    let mut leaves = Vec::new();
    let mut visited = BTreeSet::new();
    let mut stack = vec![dev_path.to_string()];

    while let Some(cur) = stack.pop() {
        let can = fs::canonicalize(&cur)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or(cur);
        if !visited.insert(can.clone()) {
            continue;
        }
        let name = block_dev_basename(&can);
        if name.starts_with("dm-") || name.starts_with("md") {
            let slaves_dir = Path::new("/sys/class/block").join(name).join("slaves");
            let mut found_slave = false;
            if let Ok(entries) = fs::read_dir(slaves_dir) {
                for entry in entries.flatten() {
                    let sname = entry.file_name().to_string_lossy().to_string();
                    if !sname.is_empty() {
                        found_slave = true;
                        stack.push(format!("/dev/{sname}"));
                    }
                }
            }
            if found_slave {
                continue;
            }
        }
        leaves.push(can);
    }
    leaves
}

pub fn parent_disk_path(part_path: &str) -> String {
    let resolved = if part_path.starts_with("/dev/") {
        let can = fs::canonicalize(part_path)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| part_path.to_string());
        if can.starts_with("/dev/dm-") {
            resolve_dm_backing_partition(&can)
        } else {
            can
        }
    } else {
        part_path.to_string()
    };

    // Never strip digits from a whole disk node like /dev/nvme0n1, /dev/mmcblk0, /dev/loop0, /dev/md127.
    if resolved.starts_with("/dev/") && is_whole_block_device(&resolved) {
        return resolved;
    }

    let without_digits = resolved.trim_end_matches(|c: char| c.is_ascii_digit());
    if let Some(stripped_p) = without_digits.strip_suffix('p') {
        if stripped_p
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit())
        {
            return stripped_p.to_string();
        }
    }
    without_digits.to_string()
}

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

#[derive(Debug, Clone, Default)]
pub struct PreparedTarget {
    pub target_root: PathBuf,
    pub root_partition: String,
    pub boot_partition: String,
    pub efi_partition: String,
    pub home_partition: String,
    pub swap_partition: String,
    pub filesystem: FilesystemType,
    pub btrfs_subvolumes: Vec<(String, String)>,
    pub swapfile_path: String,
    pub resume_uuid: String,
    pub resume_offset: String,
    pub luks_mapper_name: String,
    pub luks_backing_partition: String,
    pub lvm_vg_name: String,
    pub lvm_root_lv: String,
    pub lvm_swap_lv: String,
    pub raid_devices: Vec<String>,
    pub raid_member_disks: Vec<String>,
    pub secondary_efi_partitions: Vec<String>,
    pub secondary_boot_partitions: Vec<String>,
}

pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Manages mounts, swap, LVM, LUKS, and mdadm RAID teardown deterministically even on early error via Drop.
pub struct MountContext {
    pub target_root: PathBuf,
    pub dry_run: bool,
    log: Box<dyn Fn(&str) + Send + Sync>,
    mounts: Vec<PathBuf>,
    swaps: Vec<String>,
    lvm_vgs: Vec<String>,
    luks: Vec<String>,
    md_arrays: Vec<String>,
}

impl MountContext {
    pub fn new<F>(target_root: PathBuf, dry_run: bool, log: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        Self {
            target_root,
            dry_run,
            log: Box::new(log),
            mounts: Vec::new(),
            swaps: Vec::new(),
            lvm_vgs: Vec::new(),
            luks: Vec::new(),
            md_arrays: Vec::new(),
        }
    }

    pub fn log(&self, line: &str) {
        (self.log)(line);
    }

    pub fn run(
        &self,
        program: &str,
        args: &[&str],
        stdin_text: Option<&str>,
        check: bool,
    ) -> Result<CmdOutput> {
        tracing::debug!(program, args = ?args, dry_run = self.dry_run, "running system command");
        self.log(&format!("$ {program} {}", args.join(" ")));
        if self.dry_run {
            return Ok(CmdOutput {
                code: 0,
                stdout: String::new(),
                stderr: String::new(),
            });
        }

        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        if stdin_text.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn {program}"))?;

        if let (Some(text), Some(mut stdin)) = (stdin_text, child.stdin.take()) {
            let _ = stdin.write_all(text.as_bytes());
        }

        let output = child.wait_with_output()?;
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

        for l in stdout.lines() {
            self.log(l);
        }
        for l in stderr.lines() {
            self.log(l);
        }

        if check && code != 0 {
            bail!(
                "Command failed ({code}): {program} {}\n{stderr}",
                args.join(" ")
            );
        }
        Ok(CmdOutput {
            code,
            stdout,
            stderr,
        })
    }

    pub fn mount(&mut self, source: &str, mountpoint: &Path, options: Option<&str>) -> Result<()> {
        if !self.dry_run {
            fs::create_dir_all(mountpoint)?;
        }
        let mp_str = mountpoint.to_string_lossy().to_string();
        if let Some(opts) = options.filter(|s| !s.is_empty()) {
            self.run("mount", &["-o", opts, source, &mp_str], None, true)?;
        } else {
            self.run("mount", &[source, &mp_str], None, true)?;
        }
        self.mounts.push(mountpoint.to_path_buf());
        Ok(())
    }

    pub fn mount_api_filesystems(&mut self) -> Result<()> {
        let specs: Vec<(&str, PathBuf, Vec<&str>)> = vec![
            ("proc", self.target_root.join("proc"), vec!["-t", "proc"]),
            ("sysfs", self.target_root.join("sys"), vec!["-t", "sysfs"]),
            ("/dev", self.target_root.join("dev"), vec!["--bind"]),
            ("/dev/pts", self.target_root.join("dev/pts"), vec!["--bind"]),
            ("tmpfs", self.target_root.join("run"), vec!["-t", "tmpfs"]),
        ];
        for (src, dst, mut flags) in specs {
            if !self.dry_run {
                fs::create_dir_all(&dst)?;
            }
            let dst_str = dst.to_string_lossy().to_string();
            flags.push(src);
            flags.push(&dst_str);
            self.run("mount", &flags, None, true)?;
            self.mounts.push(dst);
        }
        let efivars = Path::new("/sys/firmware/efi/efivars");
        if efivars.is_dir() {
            let dst = self.target_root.join("sys/firmware/efi/efivars");
            if !self.dry_run {
                fs::create_dir_all(&dst)?;
            }
            let dst_str = dst.to_string_lossy().to_string();
            self.run(
                "mount",
                &["--bind", "/sys/firmware/efi/efivars", &dst_str],
                None,
                true,
            )?;
            self.mounts.push(dst);
        }
        Ok(())
    }

    pub fn track_swap(&mut self, path: &str) {
        self.swaps.push(path.to_string());
    }

    pub fn track_lvm_vg(&mut self, vg: &str) {
        self.lvm_vgs.push(vg.to_string());
    }

    pub fn track_luks(&mut self, mapper: &str) {
        self.luks.push(mapper.to_string());
    }

    pub fn track_md_array(&mut self, md_dev: &str) {
        self.md_arrays.push(md_dev.to_string());
    }

    pub fn cleanup(&mut self) {
        let swaps: Vec<String> = self.swaps.drain(..).rev().collect();
        for sw in swaps {
            let _ = self.run("swapoff", &[&sw], None, false);
        }
        if !self.dry_run
            && (!self.mounts.is_empty()
                || !self.lvm_vgs.is_empty()
                || !self.luks.is_empty()
                || !self.md_arrays.is_empty())
        {
            let _ = self.run("sync", &[], None, false);
        }
        let mounts: Vec<PathBuf> = self.mounts.drain(..).rev().collect();
        for mp in mounts {
            let mp_str = mp.to_string_lossy().to_string();
            let res = self.run("umount", &[&mp_str], None, false);
            if res.map(|o| o.code != 0).unwrap_or(true) {
                let _ = self.run("umount", &["-l", &mp_str], None, false);
            }
        }
        let lvm_vgs: Vec<String> = self.lvm_vgs.drain(..).rev().collect();
        let luks: Vec<String> = self.luks.drain(..).rev().collect();
        let md_arrays: Vec<String> = self.md_arrays.drain(..).rev().collect();
        if (!lvm_vgs.is_empty() || !luks.is_empty() || !md_arrays.is_empty()) && !self.dry_run {
            let _ = self.run("udevadm", &["settle"], None, false);
        }
        for vg in lvm_vgs {
            let _ = self.run("vgchange", &["-an", &vg], None, false);
        }
        for mapper in luks {
            let _ = self.run("cryptsetup", &["close", &mapper], None, false);
        }
        for md in md_arrays {
            let _ = self.run("mdadm", &["--stop", &md], None, false);
        }
    }
}

impl Drop for MountContext {
    fn drop(&mut self) {
        self.cleanup();
    }
}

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

pub(super) fn is_ssd(disk_path: &str, probe: &SystemProbe) -> bool {
    probe
        .disks
        .iter()
        .find(|d| d.path == disk_path)
        .map(|d| !d.is_rotational)
        .unwrap_or(false)
}

pub fn blkid_uuid(device: &str, dry_run: bool) -> String {
    if dry_run || device.is_empty() {
        return "00000000-0000-0000-0000-000000000000".to_string();
    }
    Command::new("blkid")
        .args(["-s", "UUID", "-o", "value", device])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn block_dev_basename(dev_path: &str) -> &str {
    dev_path.rsplit('/').next().unwrap_or(dev_path)
}

pub(super) fn probe_disk_size_mib(disk_path: &str, probe: &SystemProbe) -> u64 {
    if let Some(d) = probe.disks.iter().find(|d| d.path == disk_path) {
        if d.size_bytes > 0 {
            return d.size_bytes / (1024 * 1024);
        }
    }
    let name = block_dev_basename(disk_path);
    if !name.is_empty() {
        let sys_size = Path::new("/sys/class/block").join(name).join("size");
        if let Ok(txt) = fs::read_to_string(sys_size) {
            if let Ok(sectors) = txt.trim().parse::<u64>() {
                return (sectors * 512) / (1024 * 1024);
            }
        }
    }
    0
}

pub(super) fn parted_end_arg(disk_path: &str, end_mib: u64, probe: &SystemProbe) -> String {
    let disk_mib = probe_disk_size_mib(disk_path, probe);
    // GPT reserves the trailing backup header sectors, so requesting exact disk_mib (e.g. 30720MiB) fails
    if disk_mib > 0 && end_mib >= disk_mib.saturating_sub(1) {
        "100%".to_string()
    } else {
        format!("{end_mib}MiB")
    }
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
        let _ = ctx.run("cryptsetup", &["close", target], None, false);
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
            let _ = ctx.run("cryptsetup", &["close", &dm], None, false);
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

pub(super) fn list_disk_partitions_live(disk_path: &str) -> Vec<String> {
    let mut parts = Vec::new();
    if let Ok(out) = Command::new("lsblk")
        .args(["-nr", "-o", "PATH,TYPE", disk_path])
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut cols = line.split_whitespace();
                if let (Some(p), Some(t)) = (cols.next(), cols.next()) {
                    if t == "part" && !p.is_empty() {
                        parts.push(p.to_string());
                    }
                }
            }
        }
    }
    parts
}

pub(super) fn blkid_fstype(device: &str, dry_run: bool) -> String {
    if dry_run || device.is_empty() {
        return String::new();
    }
    Command::new("blkid")
        .args(["-s", "TYPE", "-o", "value", device])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn effective_swap_mib(swap_mode: SwapMode, swap_size_mib: u64, total_ram_bytes: u64) -> u64 {
    match swap_mode {
        SwapMode::None => 0,
        SwapMode::File => swap_size_mib,
        SwapMode::Partition => swap_size_mib.max(512),
        SwapMode::FileHibernate | SwapMode::PartitionHibernate => {
            let ram_mib = (total_ram_bytes / (1024 * 1024)).max(2048);
            swap_size_mib.max(ram_mib)
        }
    }
}
