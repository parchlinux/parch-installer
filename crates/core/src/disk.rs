use eyre::{bail, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

use crate::config::get_u64;
use crate::model::{
    FilesystemType, InstallRequest, ManualLvmOp, ManualRaidOp, PartitionMode, PartitionOpKind,
    PartitionOperation, RaidLevel, StoragePlan, SwapMode, SystemProbe,
};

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

fn ensure_not_live_media(disk_path: &str, probe: &SystemProbe) -> Result<()> {
    if probe
        .disks
        .iter()
        .any(|d| d.path == disk_path && d.is_live_media)
    {
        bail!("Refusing destructive operation on live boot media disk {disk_path}.");
    }
    Ok(())
}

fn is_ssd(disk_path: &str, probe: &SystemProbe) -> bool {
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

pub fn configured_btrfs_subvolumes(cfg: &Value, swap_mode: SwapMode) -> Vec<(String, String)> {
    let mut subvols = Vec::new();
    if let Some(arr) = cfg
        .get("partition")
        .and_then(|p| p.get("btrfs_subvolumes"))
        .and_then(Value::as_array)
    {
        for pair in arr {
            if let Some(items) = pair.as_array() {
                if items.len() == 2 {
                    if let (Some(mp), Some(sub)) = (items[0].as_str(), items[1].as_str()) {
                        subvols.push((mp.to_string(), sub.to_string()));
                    }
                }
            }
        }
    }
    if subvols.is_empty() {
        subvols = vec![
            ("/".into(), "/@".into()),
            ("/home".into(), "/@home".into()),
            ("/var/cache".into(), "/@cache".into()),
            ("/var/log".into(), "/@log".into()),
        ];
    }

    if matches!(swap_mode, SwapMode::File | SwapMode::FileHibernate) {
        let mut swap_mp = "/swap".to_string();
        let mut swap_sub = "/@swap".to_string();
        if let Some(items) = cfg
            .get("partition")
            .and_then(|p| p.get("btrfs_swap_subvolume"))
            .and_then(Value::as_array)
        {
            if items.len() == 2 {
                if let (Some(a), Some(b)) = (items[0].as_str(), items[1].as_str()) {
                    if a.starts_with("/@") {
                        swap_sub = a.to_string();
                        swap_mp = b.to_string();
                    } else {
                        swap_mp = a.to_string();
                        swap_sub = b.to_string();
                    }
                }
            }
        }
        if !subvols.iter().any(|(_, s)| s == &swap_sub) {
            subvols.push((swap_mp, swap_sub));
        }
    }

    subvols
}

fn block_dev_basename(dev_path: &str) -> &str {
    dev_path.rsplit('/').next().unwrap_or(dev_path)
}

fn probe_disk_size_mib(disk_path: &str, probe: &SystemProbe) -> u64 {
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

fn parted_end_arg(disk_path: &str, end_mib: u64, probe: &SystemProbe) -> String {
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

/// Unmount filesystems, disable swap, deactivate LVM, and close LUKS/dm-crypt holders on `dev_path`.
fn teardown_block_device(ctx: &MountContext, dev_path: &str) {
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

fn list_disk_partitions_live(disk_path: &str) -> Vec<String> {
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

fn blkid_fstype(device: &str, dry_run: bool) -> String {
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

fn ensure_clean_temp_mount(ctx: &MountContext, mountpoint: &Path) -> Result<()> {
    if !ctx.dry_run {
        let mp_s = mountpoint.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&mp_s], None, false);
        fs::create_dir_all(mountpoint)?;
    }
    Ok(())
}

fn delete_btrfs_subvolume_recursive(
    ctx: &MountContext,
    top_mount: &Path,
    sub_rel: &str,
) -> Result<()> {
    let rel_clean = sub_rel.trim_start_matches('/');
    let sub_root = top_mount.join(rel_clean);
    if ctx.dry_run {
        let cs = sub_root.to_string_lossy().to_string();
        ctx.run("btrfs", &["subvolume", "delete", &cs], None, true)?;
        return Ok(());
    }
    if !sub_root.exists() {
        return Ok(());
    }

    // Delete nested child subvolumes (e.g. systemd /var/lib/machines, /var/lib/portables, snapshots)
    // deepest-first before deleting the parent subvolume.
    let top_s = top_mount.to_string_lossy().to_string();
    if let Ok(out) = ctx.run("btrfs", &["subvolume", "list", "-o", &top_s], None, false) {
        let prefix = format!("{rel_clean}/");
        let mut children: Vec<String> = out
            .stdout
            .lines()
            .filter_map(|line| line.split(" path ").nth(1))
            .map(str::trim)
            .filter(|p| p.starts_with(&prefix))
            .map(str::to_string)
            .collect();
        // Sort deepest path first
        children.sort_by_key(|p| std::cmp::Reverse(p.matches('/').count()));
        for child_rel in children {
            let child_path = top_mount.join(&child_rel).to_string_lossy().to_string();
            let _ = ctx.run("btrfs", &["subvolume", "delete", &child_path], None, false);
        }
    }

    let cs = sub_root.to_string_lossy().to_string();
    ctx.run("btrfs", &["subvolume", "delete", &cs], None, true)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn wipe_and_partition_disk(
    ctx: &MountContext,
    disk_path: &str,
    probe: &SystemProbe,
    efi_size_mib: Option<u64>,
    boot_size_mib: Option<u64>,
    swap_part_mib: Option<u64>,
    root_for_sep_home_mib: Option<u64>,
    ssd: bool,
) -> Result<(String, String, String, String, String)> {
    let efi_req = efi_size_mib.unwrap_or(0);
    let boot_req = boot_size_mib.unwrap_or(0);
    let sw_req = swap_part_mib.unwrap_or(0);
    let min_req = match root_for_sep_home_mib {
        Some(r_mib) => efi_req + boot_req + sw_req + r_mib + 4096,
        None if swap_part_mib.is_some() || boot_size_mib.is_some() => {
            efi_req + boot_req + sw_req + 6144
        }
        None => 0,
    };
    if min_req > 0 {
        let disk_mib = probe_disk_size_mib(disk_path, probe);
        if disk_mib > 0 && disk_mib < min_req {
            bail!(
                "Target disk {disk_path} ({disk_mib} MiB) is too small for the selected partition layout (need at least {min_req} MiB)."
            );
        }
    }

    teardown_block_device(ctx, disk_path);
    if !ctx.dry_run {
        for p in list_disk_partitions_live(disk_path) {
            let _ = ctx.run("wipefs", &["-af", &p], None, false);
        }
    }
    ctx.run("wipefs", &["-af", disk_path], None, true)?;
    if ssd && which_exists("blkdiscard") {
        let _ = ctx.run("blkdiscard", &["-f", disk_path], None, false);
    }

    let (script, efi_part, boot_part, swap_part, root_part, home_part) = if let (
        Some(efi_mib),
        Some(boot_mib),
    ) =
        (efi_size_mib, boot_size_mib)
    {
        (
            format!(
                "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={boot_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchBoot\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
            ),
            partition_path(disk_path, 1),
            partition_path(disk_path, 2),
            String::new(),
            partition_path(disk_path, 3),
            String::new(),
        )
    } else {
        let (s, efi, sw, root, home) = match (efi_size_mib, swap_part_mib, root_for_sep_home_mib) {
            (Some(efi_mib), Some(sw_mib), Some(root_mib)) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={sw_mib}MiB, type=0657FD6D-A4AB-43C4-84E5-0933C84B4F4F, name=\"ParchSwap\"\nsize={root_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchHome\"\n"
                ),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
                partition_path(disk_path, 4),
            ),
            (Some(efi_mib), None, Some(root_mib)) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={root_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchHome\"\n"
                ),
                partition_path(disk_path, 1),
                String::new(),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
            ),
            (None, Some(sw_mib), Some(root_mib)) => (
                format!(
                    "label: dos\nsize={sw_mib}MiB, type=82\nsize={root_mib}MiB, type=83, bootable\ntype=83\n"
                ),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
            ),
            (None, None, Some(root_mib)) => (
                format!("label: dos\nsize={root_mib}MiB, type=83, bootable\ntype=83\n"),
                String::new(),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
            ),
            (Some(efi_mib), Some(sw_mib), None) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\nsize={sw_mib}MiB, type=0657FD6D-A4AB-43C4-84E5-0933C84B4F4F, name=\"ParchSwap\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
                ),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                partition_path(disk_path, 3),
                String::new(),
            ),
            (Some(efi_mib), None, None) => (
                format!(
                    "label: gpt\nsize={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\ntype=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchLinux\"\n"
                ),
                partition_path(disk_path, 1),
                String::new(),
                partition_path(disk_path, 2),
                String::new(),
            ),
            (None, Some(sw_mib), None) => (
                format!("label: dos\nsize={sw_mib}MiB, type=82\ntype=83, bootable\n"),
                String::new(),
                partition_path(disk_path, 1),
                partition_path(disk_path, 2),
                String::new(),
            ),
            (None, None, None) => (
                "label: dos\ntype=83, bootable\n".to_string(),
                String::new(),
                String::new(),
                partition_path(disk_path, 1),
                String::new(),
            ),
        };
        (s, efi, String::new(), sw, root, home)
    };

    ctx.run(
        "sfdisk",
        &["--wipe", "always", disk_path],
        Some(&script),
        true,
    )?;
    let _ = ctx.run("partprobe", &[disk_path], None, false);
    let _ = ctx.run("udevadm", &["settle"], None, false);

    if !efi_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &efi_part], None, false);
        }
        ctx.run("mkfs.fat", &["-F32", "-n", "EFI", &efi_part], None, true)?;
    }
    if !boot_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &boot_part], None, false);
        }
        ctx.run(
            "mkfs.ext4",
            &["-F", "-L", "ParchBoot", &boot_part],
            None,
            true,
        )?;
    }
    if !ctx.dry_run && !swap_part.is_empty() {
        let _ = ctx.run("wipefs", &["-af", &swap_part], None, false);
    }
    if !ctx.dry_run && !root_part.is_empty() {
        let _ = ctx.run("wipefs", &["-af", &root_part], None, false);
    }
    if !home_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &home_part], None, false);
        }
        ctx.run(
            "mkfs.ext4",
            &["-F", "-L", "ParchHome", &home_part],
            None,
            true,
        )?;
    }
    Ok((efi_part, boot_part, swap_part, root_part, home_part))
}

pub fn validate_lvm_vg_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        bail!("LVM Volume Group name cannot be empty.");
    }
    if trimmed.len() > 64 {
        bail!("LVM Volume Group name is too long (max 64 characters).");
    }
    if trimmed.starts_with('-') || trimmed.starts_with('.') {
        bail!("LVM Volume Group name cannot start with '-' or '.'.");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        bail!(
            "LVM Volume Group name '{trimmed}' may only contain ASCII letters, digits, '_', '-', and '.'."
        );
    }
    if matches!(trimmed, "." | "..") {
        bail!("Invalid LVM Volume Group name '{trimmed}'.");
    }
    Ok(trimmed.to_string())
}

pub fn validate_raid_plan(
    raid_level: RaidLevel,
    raid_disks: &[String],
    probe: &SystemProbe,
) -> Result<()> {
    if raid_level == RaidLevel::None {
        bail!("Please select a Software RAID level (RAID 0, 1, 5, 6, or 10).");
    }
    let min_disks = raid_level.min_disks();
    let mut unique = BTreeSet::new();
    for d in raid_disks {
        let trimmed = d.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !unique.insert(trimmed.to_string()) {
            bail!("Duplicate device '{trimmed}' selected in Software RAID array.");
        }
        ensure_manual_device_not_live(trimmed, probe)?;
    }
    if unique.len() < min_disks {
        bail!(
            "{} requires at least {min_disks} disks/devices (selected: {}).",
            raid_level.label(),
            unique.len()
        );
    }
    if raid_level == RaidLevel::Raid10 && unique.len() % 2 != 0 {
        bail!(
            "RAID 10 requires an even number of disks/devices (selected: {}).",
            unique.len()
        );
    }
    Ok(())
}

pub fn sanitize_md_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect::<String>()
        .trim_start_matches('-')
        .to_string();
    if clean.is_empty() {
        "parch_root".to_string()
    } else {
        clean
    }
}

fn wipe_and_partition_raid_disk(
    ctx: &MountContext,
    disk_path: &str,
    efi_size_mib: Option<u64>,
    boot_size_mib: Option<u64>,
    ssd: bool,
) -> Result<(String, String, String)> {
    teardown_block_device(ctx, disk_path);
    if !ctx.dry_run {
        for p in list_disk_partitions_live(disk_path) {
            let _ = ctx.run("mdadm", &["--zero-superblock", "--force", &p], None, false);
            let _ = ctx.run("wipefs", &["-af", &p], None, false);
        }
    }
    ctx.run("wipefs", &["-af", disk_path], None, true)?;
    if ssd && which_exists("blkdiscard") {
        let _ = ctx.run("blkdiscard", &["-f", disk_path], None, false);
    }

    // Linux RAID GPT type GUID: A19D880F-05FC-4D3B-A006-743F0F84911E
    let (script, efi_part, boot_part, raid_part) = match (efi_size_mib, boot_size_mib) {
        (Some(efi_mib), Some(boot_mib)) => (
            format!(
                "label: gpt\n\
                 size={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\n\
                 size={boot_mib}MiB, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=\"ParchBoot\"\n\
                 type=A19D880F-05FC-4D3B-A006-743F0F84911E, name=\"ParchRAID\"\n"
            ),
            partition_path(disk_path, 1),
            partition_path(disk_path, 2),
            partition_path(disk_path, 3),
        ),
        (Some(efi_mib), None) => (
            format!(
                "label: gpt\n\
                 size={efi_mib}MiB, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=\"EFI\"\n\
                 type=A19D880F-05FC-4D3B-A006-743F0F84911E, name=\"ParchRAID\"\n"
            ),
            partition_path(disk_path, 1),
            String::new(),
            partition_path(disk_path, 2),
        ),
        (None, Some(boot_mib)) => (
            format!(
                "label: dos\n\
                 size={boot_mib}MiB, type=83, bootable\n\
                 type=fd\n"
            ),
            String::new(),
            partition_path(disk_path, 1),
            partition_path(disk_path, 2),
        ),
        (None, None) => (
            "label: dos\ntype=fd, bootable\n".to_string(),
            String::new(),
            String::new(),
            partition_path(disk_path, 1),
        ),
    };

    ctx.run(
        "sfdisk",
        &["--wipe", "always", disk_path],
        Some(&script),
        true,
    )?;
    let _ = ctx.run("partprobe", &[disk_path], None, false);
    let _ = ctx.run("udevadm", &["settle"], None, false);

    if !efi_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &efi_part], None, false);
        }
        ctx.run("mkfs.fat", &["-F32", "-n", "EFI", &efi_part], None, true)?;
    }
    if !boot_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &boot_part], None, false);
        }
        ctx.run(
            "mkfs.ext4",
            &["-F", "-L", "ParchBoot", &boot_part],
            None,
            true,
        )?;
    }
    if !ctx.dry_run {
        let _ = ctx.run(
            "mdadm",
            &["--zero-superblock", "--force", &raid_part],
            None,
            false,
        );
        let _ = ctx.run("wipefs", &["-af", &raid_part], None, false);
    }
    Ok((efi_part, boot_part, raid_part))
}

fn create_mdadm_array(
    ctx: &mut MountContext,
    array_name: &str,
    level: RaidLevel,
    members: &[String],
) -> Result<String> {
    let clean_name = sanitize_md_name(array_name);
    let md_path = format!("/dev/md/{clean_name}");
    if !ctx.dry_run && Path::new(&md_path).exists() {
        let _ = ctx.run("mdadm", &["--stop", &md_path], None, false);
    }
    let level_s = level.as_mdadm_level().to_string();
    let count_s = members.len().to_string();
    let mut args = vec![
        "--create",
        "--verbose",
        "--run",
        "--metadata=1.2",
        "--homehost=any",
        "--level",
        &level_s,
        "--raid-devices",
        &count_s,
        "--name",
        &clean_name,
        &md_path,
    ];
    for m in members {
        args.push(m.as_str());
    }
    ctx.run("mdadm", &args, None, true)?;
    if !ctx.dry_run {
        let _ = ctx.run("udevadm", &["settle"], None, false);
    }
    ctx.track_md_array(&md_path);
    Ok(md_path)
}

#[allow(clippy::too_many_arguments)]
fn setup_lvm_layout(
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
    pv_device: &str,
    vg_name: &str,
    want_swap_part: bool,
    swap_part_mib: u64,
    swap_hibernate: bool,
    want_sep_home: bool,
    sep_root_mib: u64,
) -> Result<String> {
    let vg = validate_lvm_vg_name(vg_name)?;
    if !ctx.dry_run {
        let _ = ctx.run("vgchange", &["-an", &vg], None, false);
    }
    ctx.run("pvcreate", &["-ff", "-y", pv_device], None, true)?;
    ctx.run("vgcreate", &["-y", &vg, pv_device], None, true)?;
    ctx.track_lvm_vg(&vg);

    if want_swap_part {
        let lv_sz = format!("{swap_part_mib}M");
        ctx.run(
            "lvcreate",
            &["-y", "-L", &lv_sz, "-n", "swap", &vg],
            None,
            true,
        )?;
    }
    if want_sep_home {
        let root_lv_sz = format!("{sep_root_mib}M");
        ctx.run(
            "lvcreate",
            &["-y", "-L", &root_lv_sz, "-n", "root", &vg],
            None,
            true,
        )?;
        ctx.run(
            "lvcreate",
            &["-y", "-l", "100%FREE", "-n", "home", &vg],
            None,
            true,
        )?;
    } else {
        ctx.run(
            "lvcreate",
            &["-y", "-l", "100%FREE", "-n", "root", &vg],
            None,
            true,
        )?;
    }
    if !ctx.dry_run {
        let _ = ctx.run("udevadm", &["settle"], None, false);
    }
    if want_swap_part {
        let swap_lv = format!("/dev/{vg}/swap");
        ctx.run("mkswap", &["-L", "ParchSwap", &swap_lv], None, true)?;
        let _ = ctx.run("swapon", &[&swap_lv], None, false);
        ctx.track_swap(&swap_lv);
        prepared.swap_partition = swap_lv.clone();
        prepared.lvm_swap_lv = swap_lv.clone();
        if swap_hibernate {
            prepared.resume_uuid = blkid_uuid(&swap_lv, ctx.dry_run);
        }
    }
    if want_sep_home {
        let home_lv = format!("/dev/{vg}/home");
        ctx.run(
            "mkfs.ext4",
            &["-F", "-L", "ParchHome", &home_lv],
            None,
            true,
        )?;
        prepared.home_partition = home_lv;
    }
    let root_lv = format!("/dev/{vg}/root");
    prepared.lvm_vg_name = vg;
    prepared.lvm_root_lv = root_lv.clone();
    Ok(root_lv)
}

pub fn write_mdadm_conf(prepared: &PreparedTarget, ctx: &MountContext) -> Result<()> {
    if prepared.raid_devices.is_empty() {
        return Ok(());
    }
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would generate /etc/mdadm.conf for arrays: {}",
            prepared.raid_devices.join(", ")
        ));
        return Ok(());
    }
    let mut lines = vec![
        "# Generated by parch-installer.".to_string(),
        "DEVICE partitions".to_string(),
    ];
    for md in &prepared.raid_devices {
        let out = ctx.run("mdadm", &["--detail", "--scan", md], None, false)?;
        let mut found_any = false;
        for line in out.stdout.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("ARRAY ") {
                lines.push(trimmed.to_string());
                found_any = true;
            }
        }
        if !found_any {
            ctx.log(&format!(
                "Warning: mdadm --detail --scan returned no ARRAY entry for target device {md}; skipping global scan to avoid leaking host arrays."
            ));
        }
    }
    if lines.len() <= 2 {
        bail!(
            "Failed to generate /etc/mdadm.conf: no ARRAY definitions found for target RAID devices ({}).",
            prepared.raid_devices.join(", ")
        );
    }
    lines.push(String::new());
    let etc_dir = prepared.target_root.join("etc");
    fs::create_dir_all(&etc_dir)?;
    fs::write(etc_dir.join("mdadm.conf"), lines.join("\n"))?;
    Ok(())
}

fn format_and_mount_root(
    ctx: &mut MountContext,
    root_dev: &str,
    fs_type: FilesystemType,
    cfg: &Value,
    swap_mode: SwapMode,
    format_root: bool,
    has_separate_home: bool,
) -> Result<Vec<(String, String)>> {
    if fs_type == FilesystemType::Ext4 {
        if format_root {
            ctx.run(
                "mkfs.ext4",
                &["-F", "-L", "ParchRoot", root_dev],
                None,
                true,
            )?;
        }
        let mp = ctx.target_root.clone();
        ctx.mount(root_dev, &mp, None)?;
        return Ok(Vec::new());
    }

    if format_root {
        ctx.run(
            "mkfs.btrfs",
            &["-f", "-L", "ParchRoot", root_dev],
            None,
            true,
        )?;
    }

    let mut subvols = configured_btrfs_subvolumes(cfg, swap_mode);
    if has_separate_home {
        subvols.retain(|(mp, _)| mp != "/home");
    }
    let top_mount = Path::new("/run/parch-btrfs-top");
    ensure_clean_temp_mount(ctx, top_mount)?;
    let top_str = top_mount.to_string_lossy().to_string();
    ctx.run(
        "mount",
        &["-o", "subvolid=5", root_dev, &top_str],
        None,
        true,
    )?;
    for (_, sub) in &subvols {
        let sub_dir = top_mount.join(sub.trim_start_matches('/'));
        if ctx.dry_run || !sub_dir.exists() {
            let sub_str = sub_dir.to_string_lossy().to_string();
            if let Err(e) = ctx.run("btrfs", &["subvolume", "create", &sub_str], None, true) {
                let _ = ctx.run("umount", &[&top_str], None, false);
                return Err(e);
            }
        }
    }
    let _ = ctx.run("umount", &[&top_str], None, false);

    let root_sub = subvols
        .iter()
        .find(|(mp, _)| mp == "/")
        .map(|(_, s)| s.as_str())
        .unwrap_or("/@");
    let opts_base = "noatime,compress=zstd:3,space_cache=v2";
    let root_opts = format!("{opts_base},subvol={}", root_sub.trim_start_matches('/'));
    let tr = ctx.target_root.clone();
    ctx.mount(root_dev, &tr, Some(&root_opts))?;

    for (mp, sub) in &subvols {
        if mp == "/" {
            continue;
        }
        let base = if mp == "/swap" {
            "nodatacow,noatime"
        } else {
            opts_base
        };
        let opts = format!("{base},subvol={}", sub.trim_start_matches('/'));
        let dst = ctx.target_root.join(mp.trim_start_matches('/'));
        ctx.mount(root_dev, &dst, Some(&opts))?;
    }

    Ok(subvols)
}

fn setup_swapfile(
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
    swap_mode: SwapMode,
    swap_size_mib: u64,
    total_ram_bytes: u64,
) -> Result<()> {
    if swap_mode == SwapMode::None {
        return Ok(());
    }

    let ram_mib = (total_ram_bytes / (1024 * 1024)).max(2048);
    let effective_mib = if swap_mode.is_hibernate() {
        swap_size_mib.max(ram_mib)
    } else {
        swap_size_mib
    };

    let (swapfile, target_rel) = if prepared.filesystem == FilesystemType::Btrfs {
        let dir = ctx.target_root.join("swap");
        if !ctx.dry_run {
            fs::create_dir_all(&dir)?;
        }
        (dir.join("swapfile"), "/swap/swapfile".to_string())
    } else {
        (ctx.target_root.join("swapfile"), "/swapfile".to_string())
    };
    let sf_str = swapfile.to_string_lossy().to_string();
    let sz_m = format!("{effective_mib}m");

    if prepared.filesystem == FilesystemType::Btrfs && which_exists("btrfs") {
        ctx.run(
            "btrfs",
            &[
                "filesystem",
                "mkswapfile",
                "--size",
                &sz_m,
                "--uuid",
                "clear",
                &sf_str,
            ],
            None,
            true,
        )?;
    } else {
        let of_arg = format!("of={sf_str}");
        let count_arg = format!("count={effective_mib}");
        ctx.run(
            "dd",
            &["if=/dev/zero", &of_arg, "bs=1M", &count_arg, "status=none"],
            None,
            true,
        )?;
        ctx.run("chmod", &["600", &sf_str], None, true)?;
        ctx.run("mkswap", &[&sf_str], None, true)?;
    }

    let _ = ctx.run("swapon", &[&sf_str], None, false);
    ctx.track_swap(&sf_str);
    prepared.swapfile_path = target_rel;

    if swap_mode.is_hibernate() {
        prepared.resume_uuid = blkid_uuid(&prepared.root_partition, ctx.dry_run);
        if ctx.dry_run {
            prepared.resume_offset = "0".to_string();
        } else if prepared.filesystem == FilesystemType::Btrfs {
            let out = ctx.run(
                "btrfs",
                &["inspect-internal", "map-swapfile", "-r", &sf_str],
                None,
                false,
            )?;
            if out.code == 0 && out.stdout.trim().chars().all(|c| c.is_ascii_digit()) {
                prepared.resume_offset = out.stdout.trim().to_string();
            }
        } else {
            let out = ctx.run("filefrag", &["-v", &sf_str], None, false)?;
            for line in out.stdout.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 && cols[0].starts_with("0:") {
                    let off = cols[3].trim_end_matches('.');
                    if off.chars().all(|c| c.is_ascii_digit()) {
                        prepared.resume_offset = off.to_string();
                    }
                    break;
                }
            }
        }
    }

    Ok(())
}

fn extract_part_number(op: &PartitionOperation) -> Result<u32> {
    if op.partition_number > 0 {
        return Ok(op.partition_number);
    }
    let digits: String = op
        .partition_path
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse::<u32>().with_context(|| {
        format!(
            "Could not determine partition number for {}",
            op.partition_path
        )
    })
}

fn mkfs_partition(ctx: &MountContext, part_path: &str, fs: &str, label: &str) -> Result<()> {
    match fs.to_lowercase().trim() {
        "fat32" | "vfat" => {
            let mut args = vec!["-F32"];
            let lbl = label.chars().take(11).collect::<String>();
            if !lbl.is_empty() {
                args.push("-n");
                args.push(&lbl);
            }
            args.push(part_path);
            ctx.run("mkfs.fat", &args, None, true)?;
        }
        "ext4" => {
            let mut args = vec!["-F"];
            let lbl = label.chars().take(16).collect::<String>();
            if !lbl.is_empty() {
                args.push("-L");
                args.push(&lbl);
            }
            args.push(part_path);
            ctx.run("mkfs.ext4", &args, None, true)?;
        }
        "btrfs" => {
            let mut args = vec!["-f"];
            let lbl = label.chars().take(255).collect::<String>();
            if !lbl.is_empty() {
                args.push("-L");
                args.push(&lbl);
            }
            args.push(part_path);
            ctx.run("mkfs.btrfs", &args, None, true)?;
        }
        "xfs" => {
            let mut args = vec!["-f"];
            let lbl = label.chars().take(12).collect::<String>();
            if !lbl.is_empty() {
                args.push("-L");
                args.push(&lbl);
            }
            args.push(part_path);
            ctx.run("mkfs.xfs", &args, None, true)?;
        }
        "swap" | "linux-swap" => {
            let mut args = Vec::new();
            let lbl = label.chars().take(15).collect::<String>();
            if !lbl.is_empty() {
                args.push("-L");
                args.push(&lbl);
            }
            args.push(part_path);
            ctx.run("mkswap", &args, None, true)?;
        }
        _ => {}
    }
    Ok(())
}

fn resize_filesystem(
    ctx: &MountContext,
    part_path: &str,
    fs: &str,
    new_size_mib: u64,
    grow: bool,
) -> Result<()> {
    let fs_l = fs.to_lowercase();
    match fs_l.trim() {
        "ext4" | "ext3" | "ext2" => {
            let _ = ctx.run("e2fsck", &["-fy", part_path], None, false);
            if grow {
                ctx.run("resize2fs", &[part_path], None, true)?;
            } else {
                let target_mib = new_size_mib.saturating_sub(2).max(1);
                let sz = format!("{target_mib}M");
                ctx.run("resize2fs", &[part_path, &sz], None, true)?;
            }
        }
        "btrfs" => {
            let mnt = Path::new("/run/parch-btrfs-resize");
            ensure_clean_temp_mount(ctx, mnt)?;
            let mnt_s = mnt.to_string_lossy().to_string();
            ctx.run(
                "mount",
                &["-o", "subvolid=5", part_path, &mnt_s],
                None,
                true,
            )?;
            let target_sz = if grow {
                "max".to_string()
            } else {
                let target_mib = new_size_mib.saturating_sub(2).max(1);
                format!("{target_mib}m")
            };
            let res = ctx.run(
                "btrfs",
                &["filesystem", "resize", &target_sz, &mnt_s],
                None,
                true,
            );
            let _ = ctx.run("umount", &[&mnt_s], None, false);
            res?;
        }
        "ntfs" | "ntfs3" => {
            if grow {
                ctx.run("ntfsresize", &["-f", part_path], None, true)?;
            } else {
                // ntfsresize treats bare integers as exact bytes (matching parted MiB, unlike -s NM decimal MB)
                let bytes = new_size_mib.saturating_sub(2).max(1) * 1024 * 1024;
                let sz = bytes.to_string();
                ctx.run("ntfsresize", &["-f", "-s", &sz, part_path], None, true)?;
            }
        }
        "fat32" | "vfat" => {
            if which_exists("fatresize") {
                let sz = format!("{new_size_mib}MiB");
                ctx.run("fatresize", &["-s", &sz, part_path], None, true)?;
            } else if !ctx.dry_run {
                bail!(
                    "Cannot resize FAT32 partition {part_path}: 'fatresize' tool is not installed."
                );
            } else {
                ctx.log(&format!(
                    "[dry-run] Would run fatresize on {part_path} ({new_size_mib}MiB)"
                ));
            }
        }
        "xfs" if !grow => {
            bail!("Shrinking XFS filesystems is not supported ({part_path}).");
        }
        _ => {}
    }
    Ok(())
}

fn ensure_unmounted_for_op(ctx: &MountContext, part_path: &str) {
    teardown_block_device(ctx, part_path);
}

fn ensure_gpt_backup_synced(ctx: &MountContext, disk_path: &str) {
    if ctx.dry_run || disk_path.is_empty() {
        return;
    }
    let is_gpt = Command::new("lsblk")
        .args(["-no", "PTTYPE", disk_path])
        .output()
        .ok()
        .is_some_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .eq_ignore_ascii_case("gpt")
        });
    if is_gpt {
        if which_exists("sgdisk") {
            let _ = ctx.run("sgdisk", &["-e", disk_path], None, false);
        }
        // Also clear any pending parted GPT backup-header prompt before resizepart/mkpart
        let _ = ctx.run("parted", &["-s", "-f", disk_path, "print"], None, false);
    }
}

pub fn apply_partition_operations(
    operations: &[PartitionOperation],
    probe: &SystemProbe,
    ctx: &MountContext,
) -> Result<()> {
    if operations.is_empty() {
        return Ok(());
    }
    let mut touched_disks = Vec::new();

    for op in operations {
        ensure_not_live_media(&op.disk_path, probe)?;
        if !op.disk_path.is_empty() && !touched_disks.contains(&op.disk_path) {
            touched_disks.push(op.disk_path.clone());
        }

        match op.kind {
            PartitionOpKind::NewTable => {
                let tbl = if op.table_type == "msdos" || op.table_type == "mbr" {
                    "msdos"
                } else {
                    "gpt"
                };
                teardown_block_device(ctx, &op.disk_path);
                if !ctx.dry_run {
                    for p in list_disk_partitions_live(&op.disk_path) {
                        let _ = ctx.run("wipefs", &["-af", &p], None, false);
                    }
                }
                ctx.run("wipefs", &["-af", &op.disk_path], None, true)?;
                ctx.run("parted", &["-s", &op.disk_path, "mklabel", tbl], None, true)?;
                let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                let _ = ctx.run("udevadm", &["settle"], None, false);
            }
            PartitionOpKind::Delete => {
                let num = extract_part_number(op)?;
                ensure_unmounted_for_op(ctx, &op.partition_path);
                if !ctx.dry_run && !op.partition_path.is_empty() {
                    let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                }
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let num_s = num.to_string();
                ctx.run(
                    "parted",
                    &["-s", "-f", &op.disk_path, "rm", &num_s],
                    None,
                    true,
                )?;
                let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                let _ = ctx.run("udevadm", &["settle"], None, false);
            }
            PartitionOpKind::Resize => {
                let num = extract_part_number(op)?;
                ensure_unmounted_for_op(ctx, &op.partition_path);
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let target_start = if op.new_start_mib > 0 {
                    op.new_start_mib.max(1)
                } else {
                    op.start_mib
                };
                let target_size = op.new_size_mib;
                let num_s = num.to_string();

                // Shrink filesystem & end before moving start or when shrinking from the right.
                if target_size < op.size_mib {
                    if !op.filesystem.is_empty() {
                        resize_filesystem(
                            ctx,
                            &op.partition_path,
                            &op.filesystem,
                            target_size,
                            false,
                        )?;
                    }
                    let shrink_end = format!("{}MiB", op.start_mib + target_size);
                    ctx.run(
                        "parted",
                        &[
                            "---pretend-input-tty",
                            &op.disk_path,
                            "resizepart",
                            &num_s,
                            &shrink_end,
                        ],
                        Some("Yes\n"),
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    if matches!(op.filesystem.to_lowercase().trim(), "linux-swap" | "swap") {
                        ctx.run("mkswap", &[&op.partition_path], None, true)?;
                    }
                }

                // Relocate partition start + data safely with sfdisk --move-data when start changed.
                if target_start != op.start_mib {
                    let sfdisk_in = format!("start={target_start}MiB\n");
                    ctx.run(
                        "sfdisk",
                        &["-N", &num_s, "--move-data", &op.disk_path],
                        Some(&sfdisk_in),
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                }

                // Expand partition end + filesystem when growing.
                if target_size > op.size_mib {
                    let end_mib = target_start + target_size;
                    let end_s = parted_end_arg(&op.disk_path, end_mib, probe);
                    ctx.run(
                        "parted",
                        &["-s", "-f", &op.disk_path, "resizepart", &num_s, &end_s],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    if matches!(op.filesystem.to_lowercase().trim(), "linux-swap" | "swap") {
                        ctx.run("mkswap", &[&op.partition_path], None, true)?;
                    } else if !op.filesystem.is_empty() {
                        resize_filesystem(
                            ctx,
                            &op.partition_path,
                            &op.filesystem,
                            target_size,
                            true,
                        )?;
                    }
                }
            }
            PartitionOpKind::Create => {
                ensure_gpt_backup_synced(ctx, &op.disk_path);
                let start_mib = op.start_mib.max(1);
                let end_mib = start_mib + op.size_mib;
                let part_kind = match op.part_type.to_lowercase().as_str() {
                    "extended" => "extended",
                    "logical" => "logical",
                    _ => "primary",
                };
                let start_s = format!("{start_mib}MiB");
                let end_s = parted_end_arg(&op.disk_path, end_mib, probe);
                if part_kind == "extended" {
                    ctx.run(
                        "parted",
                        &[
                            "-s",
                            "-f",
                            "-a",
                            "optimal",
                            &op.disk_path,
                            "mkpart",
                            "extended",
                            &start_s,
                            &end_s,
                        ],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                } else {
                    let fs_hint = match op.filesystem.to_lowercase().as_str() {
                        "btrfs" => "btrfs",
                        "ext4" => "ext4",
                        "xfs" => "xfs",
                        "fat32" | "vfat" => "fat32",
                        "linux-swap" | "swap" => "linux-swap",
                        _ => "ext4",
                    };
                    ctx.run(
                        "parted",
                        &[
                            "-s",
                            "-f",
                            "-a",
                            "optimal",
                            &op.disk_path,
                            "mkpart",
                            part_kind,
                            fs_hint,
                            &start_s,
                            &end_s,
                        ],
                        None,
                        true,
                    )?;
                    let _ = ctx.run("partprobe", &[&op.disk_path], None, false);
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                    let num = extract_part_number(op)?;
                    let num_s = num.to_string();
                    for flag in &op.flags {
                        let _ = ctx.run(
                            "parted",
                            &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                            None,
                            false,
                        );
                    }
                    if !op.filesystem.is_empty() && op.filesystem != "unformatted" {
                        if !ctx.dry_run {
                            teardown_block_device(ctx, &op.partition_path);
                            let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                        }
                        mkfs_partition(ctx, &op.partition_path, &op.filesystem, &op.label)?;
                    }
                }
            }
            PartitionOpKind::Format => {
                ensure_unmounted_for_op(ctx, &op.partition_path);
                if !ctx.dry_run && !op.partition_path.is_empty() {
                    let _ = ctx.run("wipefs", &["-af", &op.partition_path], None, false);
                }
                if !op.filesystem.is_empty() && op.filesystem != "unformatted" {
                    mkfs_partition(ctx, &op.partition_path, &op.filesystem, &op.label)?;
                }
                if !op.flags.is_empty() {
                    let num = extract_part_number(op)?;
                    let num_s = num.to_string();
                    for flag in &op.flags {
                        let _ = ctx.run(
                            "parted",
                            &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                            None,
                            false,
                        );
                    }
                }
            }
            PartitionOpKind::EditFlags => {
                let num = extract_part_number(op)?;
                let num_s = num.to_string();
                for flag in &op.flags {
                    let _ = ctx.run(
                        "parted",
                        &["-s", &op.disk_path, "set", &num_s, flag, "on"],
                        None,
                        false,
                    );
                }
            }
        }
    }

    for disk in &touched_disks {
        let _ = ctx.run("partprobe", &[disk], None, false);
    }
    let _ = ctx.run("udevadm", &["settle"], None, false);
    Ok(())
}

fn infer_lvm_vg_from_path(dev_path: &str, probe: &SystemProbe) -> Option<String> {
    if let Some(lv) = probe.lvm_lvs.iter().find(|l| l.path == dev_path) {
        return Some(lv.vg_name.clone());
    }
    if let Some(rest) = dev_path.strip_prefix("/dev/mapper/") {
        if let Some((vg_raw, _lv_raw)) = rest.split_once('-') {
            if !vg_raw.is_empty() {
                return Some(vg_raw.replace("--", "-"));
            }
        }
    }
    if let Some(rest) = dev_path.strip_prefix("/dev/") {
        if let Some((vg, lv)) = rest.split_once('/') {
            if !vg.is_empty()
                && !lv.is_empty()
                && !matches!(vg, "md" | "mapper" | "disk" | "by-uuid")
            {
                return Some(vg.to_string());
            }
        }
    }
    None
}

fn ensure_manual_device_not_live(dev_path: &str, probe: &SystemProbe) -> Result<()> {
    let p_disk = parent_disk_path(dev_path);
    ensure_not_live_media(&p_disk, probe)?;
    if let Some(arr) = probe.raid_arrays.iter().find(|a| a.path == dev_path) {
        for member in &arr.members {
            ensure_not_live_media(&parent_disk_path(member), probe)?;
        }
    }
    if let Some(vg_name) = infer_lvm_vg_from_path(dev_path, probe) {
        if let Some(vg) = probe.lvm_vgs.iter().find(|v| v.name == vg_name) {
            for pv in &vg.pvs {
                ensure_not_live_media(&parent_disk_path(pv), probe)?;
            }
        }
    }
    Ok(())
}

pub fn apply_manual_raid_and_lvm_ops(
    raid_ops: &[ManualRaidOp],
    lvm_ops: &[ManualLvmOp],
    probe: &SystemProbe,
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
) -> Result<BTreeSet<String>> {
    let mut formatted = BTreeSet::new();

    if !raid_ops.is_empty() && !ctx.dry_run && !which_exists("mdadm") {
        bail!("mdadm is required to execute manual Software RAID operations.");
    }
    if !lvm_ops.is_empty()
        && !ctx.dry_run
        && (!which_exists("pvcreate")
            || !which_exists("vgcreate")
            || !which_exists("lvcreate")
            || !which_exists("vgchange"))
    {
        bail!("LVM2 tools (pvcreate/vgcreate/lvcreate/vgchange) are required to execute manual LVM operations.");
    }

    for op in raid_ops {
        match op {
            ManualRaidOp::Create {
                name,
                level,
                members,
            } => {
                validate_raid_plan(*level, members, probe)?;
                for m in members {
                    ensure_manual_device_not_live(m, probe)?;
                    teardown_block_device(ctx, m);
                    if !ctx.dry_run {
                        let _ = ctx.run("mdadm", &["--zero-superblock", "--force", m], None, false);
                        let _ = ctx.run("wipefs", &["-af", m], None, false);
                    }
                }
                let md_dev = create_mdadm_array(ctx, name, *level, members)?;
                if !prepared.raid_devices.contains(&md_dev) {
                    prepared.raid_devices.push(md_dev);
                }
                for m in members {
                    let pd = parent_disk_path(m);
                    if !pd.is_empty() && !prepared.raid_member_disks.contains(&pd) {
                        prepared.raid_member_disks.push(pd);
                    }
                }
            }
            ManualRaidOp::Stop { array_path } => {
                ensure_manual_device_not_live(array_path, probe)?;
                teardown_block_device(ctx, array_path);
                ctx.run("mdadm", &["--stop", array_path], None, true)?;
            }
        }
    }

    for op in lvm_ops {
        match op {
            ManualLvmOp::PvCreate { device } => {
                ensure_manual_device_not_live(device, probe)?;
                teardown_block_device(ctx, device);
                ctx.run("pvcreate", &["-ff", "-y", device], None, true)?;
            }
            ManualLvmOp::VgCreate { vg_name, pvs } => {
                let vg = validate_lvm_vg_name(vg_name)?;
                if pvs.is_empty() {
                    bail!("VG '{vg}' requires at least one physical volume.");
                }
                for pv in pvs {
                    ensure_manual_device_not_live(pv, probe)?;
                    teardown_block_device(ctx, pv);
                    ctx.run("pvcreate", &["-ff", "-y", pv], None, true)?;
                }
                let mut args = vec!["-y", vg.as_str()];
                for pv in pvs {
                    args.push(pv.as_str());
                }
                ctx.run("vgcreate", &args, None, true)?;
                ctx.track_lvm_vg(&vg);
            }
            ManualLvmOp::VgExtend { vg_name, pv } => {
                let vg = validate_lvm_vg_name(vg_name)?;
                ensure_manual_device_not_live(pv, probe)?;
                teardown_block_device(ctx, pv);
                ctx.run("pvcreate", &["-ff", "-y", pv], None, true)?;
                ctx.run("vgextend", &["-y", &vg, pv], None, true)?;
            }
            ManualLvmOp::LvCreate {
                vg_name,
                lv_name,
                size_mib,
                use_all_free,
                filesystem,
                label,
            } => {
                let vg = validate_lvm_vg_name(vg_name)?;
                let lv = validate_lvm_vg_name(lv_name)?;
                let sz_flag;
                let mut args = vec!["-y"];
                if *use_all_free || *size_mib == 0 {
                    args.push("-l");
                    args.push("100%FREE");
                } else {
                    sz_flag = format!("{size_mib}M");
                    args.push("-L");
                    args.push(&sz_flag);
                }
                args.push("-n");
                args.push(&lv);
                args.push(&vg);
                ctx.run("lvcreate", &args, None, true)?;
                if !ctx.dry_run {
                    let _ = ctx.run("udevadm", &["settle"], None, false);
                }
                let lv_path = format!("/dev/{vg}/{lv}");
                if !filesystem.is_empty() && filesystem != "unformatted" {
                    mkfs_partition(ctx, &lv_path, filesystem, label)?;
                    formatted.insert(lv_path);
                }
            }
            ManualLvmOp::LvRemove { vg_name, lv_name } => {
                let vg = validate_lvm_vg_name(vg_name)?;
                let lv = validate_lvm_vg_name(lv_name)?;
                let lv_path = format!("/dev/{vg}/{lv}");
                ensure_manual_device_not_live(&lv_path, probe)?;
                teardown_block_device(ctx, &lv_path);
                ctx.run("lvremove", &["-f", &lv_path], None, true)?;
            }
        }
    }

    Ok(formatted)
}

pub fn prepare_storage(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    ctx: &mut MountContext,
) -> Result<PreparedTarget> {
    let plan: &StoragePlan = &request.storage;
    let efi_size_mib = get_u64(cfg, "partition", "efi_size_mib", 512);
    let target_uefi = request.parch.effective_target_uefi(probe);

    let mut prepared = PreparedTarget {
        target_root: ctx.target_root.clone(),
        filesystem: plan.filesystem,
        ..Default::default()
    };

    match plan.mode {
        PartitionMode::Erase => {
            let want_swap_part = plan.swap_mode.is_partition();
            let swap_part_mib =
                effective_swap_mib(plan.swap_mode, plan.swap_size_mib, probe.total_ram_bytes);
            let want_sep_home = plan.erase_separate_home;
            let sep_root_mib = plan.erase_root_size_mib.max(12_288);
            let use_raid = plan.raid_enabled && plan.raid_level != RaidLevel::None;

            // rEFInd on UEFI cannot natively decrypt LUKS2 or read LVM/mdadm 1.2 at boot time.
            // Reserve an unencrypted, plain /boot partition whenever rEFInd is selected with any of them.
            let need_lvm = plan.erase_use_lvm
                || (plan.encrypt && (want_swap_part || want_sep_home))
                || (use_raid && (want_swap_part || want_sep_home));
            let need_unencrypted_boot = request.parch.bootloader
                == crate::model::BootloaderBackend::Refind
                && target_uefi
                && (plan.encrypt || need_lvm || use_raid);
            let boot_size_mib = need_unencrypted_boot.then_some(1024);

            if need_lvm {
                validate_lvm_vg_name(&plan.erase_vg_name)?;
            }
            if plan.encrypt && plan.luks_passphrase.is_empty() {
                bail!("LUKS passphrase cannot be empty when encryption is enabled.");
            }
            if need_lvm
                && !ctx.dry_run
                && (!which_exists("pvcreate")
                    || !which_exists("vgcreate")
                    || !which_exists("lvcreate")
                    || !which_exists("vgchange"))
            {
                bail!("LVM2 tools (pvcreate/vgcreate/lvcreate/vgchange) are required for LVM partitions.");
            }

            if use_raid {
                validate_raid_plan(plan.raid_level, &plan.raid_disks, probe)?;
                if !ctx.dry_run && !which_exists("mdadm") {
                    bail!("mdadm is required for Software RAID installations.");
                }
                let member_sizes_mib: Vec<u64> = plan
                    .raid_disks
                    .iter()
                    .map(|d| probe_disk_size_mib(d, probe))
                    .collect();
                let usable_mib = plan.raid_level.usable_size_mib(&member_sizes_mib);
                let efi_req = if target_uefi { efi_size_mib } else { 0 };
                let boot_req = boot_size_mib.unwrap_or(0);
                let sw_req = if want_swap_part { swap_part_mib } else { 0 };
                let min_usable_req = efi_req
                    + boot_req
                    + sw_req
                    + if want_sep_home {
                        sep_root_mib + 4096
                    } else {
                        6144
                    };
                if usable_mib > 0 && usable_mib < min_usable_req {
                    bail!(
                        "Selected {} disks provide ~{usable_mib} MiB usable capacity, which is too small (need at least {min_usable_req} MiB).",
                        plan.raid_level.label()
                    );
                }

                let mut raid_members = Vec::new();
                let mut primary_efi = String::new();
                let mut primary_boot = String::new();
                let mut secondary_efis = Vec::new();
                let mut secondary_boots = Vec::new();

                for (idx, disk_path) in plan.raid_disks.iter().enumerate() {
                    let ssd = is_ssd(disk_path, probe);
                    let disk_efi = target_uefi.then_some(efi_size_mib);
                    // Mirror /boot size on every RAID member disk so all member partitions stay
                    // identically sized and secondary disks have a bootable /boot backup for rEFInd.
                    let disk_boot = boot_size_mib;
                    let (efi_p, boot_p, raid_p) =
                        wipe_and_partition_raid_disk(ctx, disk_path, disk_efi, disk_boot, ssd)?;
                    if idx == 0 {
                        primary_efi = efi_p;
                        primary_boot = boot_p;
                    } else {
                        if !efi_p.is_empty() {
                            secondary_efis.push(efi_p);
                        }
                        if !boot_p.is_empty() {
                            secondary_boots.push(boot_p);
                        }
                    }
                    raid_members.push(raid_p);
                }

                let md_dev =
                    create_mdadm_array(ctx, &plan.raid_array_name, plan.raid_level, &raid_members)?;
                prepared.raid_devices.push(md_dev.clone());
                prepared.raid_member_disks = plan.raid_disks.clone();
                prepared.secondary_efi_partitions = secondary_efis;
                prepared.secondary_boot_partitions = secondary_boots;
                if !primary_boot.is_empty() {
                    prepared.boot_partition = primary_boot;
                }
                prepared.efi_partition = primary_efi;

                let mut root_dev = md_dev;
                if plan.encrypt {
                    if plan.luks_passphrase.is_empty() {
                        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
                    }
                    let mapper = "parch_crypt";
                    if !ctx.dry_run {
                        let _ = ctx.run("vgchange", &["-an", &plan.erase_vg_name], None, false);
                        if Path::new("/dev/mapper/parch_crypt").exists() {
                            let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
                        }
                    }
                    ctx.run(
                        "cryptsetup",
                        &[
                            "luksFormat",
                            "--type",
                            "luks2",
                            "--pbkdf",
                            "pbkdf2",
                            "--batch-mode",
                            "--key-file=-",
                            &root_dev,
                        ],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.run(
                        "cryptsetup",
                        &["open", "--key-file=-", &root_dev, mapper],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.track_luks(mapper);
                    prepared.luks_mapper_name = mapper.to_string();
                    prepared.luks_backing_partition = root_dev;
                    root_dev = format!("/dev/mapper/{mapper}");
                }

                if need_lvm {
                    root_dev = setup_lvm_layout(
                        ctx,
                        &mut prepared,
                        &root_dev,
                        &plan.erase_vg_name,
                        want_swap_part,
                        swap_part_mib,
                        plan.swap_mode.is_hibernate(),
                        want_sep_home,
                        sep_root_mib,
                    )?;
                }

                prepared.root_partition = root_dev.clone();
                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &root_dev,
                    plan.filesystem,
                    cfg,
                    plan.swap_mode,
                    true,
                    !prepared.home_partition.is_empty(),
                )?;
            } else {
                if plan.target_disk.is_empty() {
                    bail!("No target disk selected for Erase Disk installation.");
                }
                ensure_not_live_media(&plan.target_disk, probe)?;
                let ssd = is_ssd(&plan.target_disk, probe);
                let physical_swap_mib = if want_swap_part && !plan.encrypt && !need_lvm {
                    Some(swap_part_mib)
                } else {
                    None
                };
                let physical_root_for_home = if want_sep_home && !plan.encrypt && !need_lvm {
                    Some(sep_root_mib)
                } else {
                    None
                };
                if need_lvm {
                    let disk_mib = probe_disk_size_mib(&plan.target_disk, probe);
                    let sw_req = if want_swap_part { swap_part_mib } else { 0 };
                    let boot_req = boot_size_mib.unwrap_or(0);
                    let min_req = (if target_uefi { efi_size_mib } else { 0 })
                        + boot_req
                        + sw_req
                        + if want_sep_home {
                            sep_root_mib + 4096
                        } else {
                            6144
                        };
                    if disk_mib > 0 && disk_mib < min_req {
                        bail!(
                            "Target disk {} ({disk_mib} MiB) is too small for the selected LVM/encrypted layout (need at least {min_req} MiB).",
                            plan.target_disk
                        );
                    }
                }

                let (efi_part, boot_part, swap_part, raw_root, phys_home_part) =
                    wipe_and_partition_disk(
                        ctx,
                        &plan.target_disk,
                        probe,
                        target_uefi.then_some(efi_size_mib),
                        boot_size_mib,
                        physical_swap_mib,
                        physical_root_for_home,
                        ssd,
                    )?;

                let mut root_dev = raw_root.clone();
                if !boot_part.is_empty() {
                    prepared.boot_partition = boot_part;
                }
                if !phys_home_part.is_empty() {
                    prepared.home_partition = phys_home_part;
                }
                if plan.encrypt {
                    if plan.luks_passphrase.is_empty() {
                        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
                    }
                    let mapper = "parch_crypt";
                    if !ctx.dry_run {
                        let _ = ctx.run("vgchange", &["-an", &plan.erase_vg_name], None, false);
                        if Path::new("/dev/mapper/parch_crypt").exists() {
                            let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
                        }
                    }
                    ctx.run(
                        "cryptsetup",
                        &[
                            "luksFormat",
                            "--type",
                            "luks2",
                            "--pbkdf",
                            "pbkdf2",
                            "--batch-mode",
                            "--key-file=-",
                            &raw_root,
                        ],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.run(
                        "cryptsetup",
                        &["open", "--key-file=-", &raw_root, mapper],
                        Some(&plan.luks_passphrase),
                        true,
                    )?;
                    ctx.track_luks(mapper);
                    let crypt_dev = format!("/dev/mapper/{mapper}");
                    prepared.luks_mapper_name = mapper.to_string();
                    prepared.luks_backing_partition = raw_root;
                    root_dev = crypt_dev;
                }

                if need_lvm {
                    root_dev = setup_lvm_layout(
                        ctx,
                        &mut prepared,
                        &root_dev,
                        &plan.erase_vg_name,
                        want_swap_part,
                        swap_part_mib,
                        plan.swap_mode.is_hibernate(),
                        want_sep_home,
                        sep_root_mib,
                    )?;
                } else if !swap_part.is_empty() {
                    ctx.run("mkswap", &["-L", "ParchSwap", &swap_part], None, true)?;
                    let _ = ctx.run("swapon", &[&swap_part], None, false);
                    ctx.track_swap(&swap_part);
                    prepared.swap_partition = swap_part.clone();
                    if plan.swap_mode.is_hibernate() {
                        prepared.resume_uuid = blkid_uuid(&swap_part, ctx.dry_run);
                    }
                }

                prepared.root_partition = root_dev.clone();
                prepared.efi_partition = efi_part;
                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &root_dev,
                    plan.filesystem,
                    cfg,
                    plan.swap_mode,
                    true,
                    !prepared.home_partition.is_empty(),
                )?;
            }
        }
        PartitionMode::Alongside => {
            let Some(alongside) = &plan.alongside else {
                bail!("Dual-Boot (Alongside) configuration is missing.");
            };
            ensure_not_live_media(&alongside.disk_path, probe)?;
            apply_partition_operations(&plan.operations, probe, ctx)?;

            let new_root = partition_path(&alongside.disk_path, alongside.new_root_number);
            prepared.root_partition = new_root.clone();
            prepared.efi_partition = alongside.efi_partition.clone();
            prepared.filesystem = alongside.filesystem;

            let already_formatted = plan.operations.iter().any(|op| {
                op.partition_path == new_root
                    && matches!(op.kind, PartitionOpKind::Create | PartitionOpKind::Format)
            });
            prepared.btrfs_subvolumes = format_and_mount_root(
                ctx,
                &new_root,
                alongside.filesystem,
                cfg,
                plan.swap_mode,
                !already_formatted,
                false,
            )?;
        }
        PartitionMode::Refresh => {
            if plan.refresh_root_partition.is_empty() {
                bail!("No existing root partition selected for Refresh mode.");
            }
            let p_disk = parent_disk_path(&plan.refresh_root_partition);
            ensure_not_live_media(&p_disk, probe)?;

            let effective_fs = if !ctx.dry_run {
                let fs_actual = blkid_fstype(&plan.refresh_root_partition, ctx.dry_run);
                if fs_actual.eq_ignore_ascii_case("crypto_LUKS") {
                    bail!(
                        "Partition {} is LUKS-encrypted (crypto_LUKS) and cannot be refreshed directly. Choose Erase Disk or format/recreate it in Manual mode.",
                        plan.refresh_root_partition
                    );
                }
                if fs_actual.eq_ignore_ascii_case("btrfs") {
                    FilesystemType::Btrfs
                } else {
                    FilesystemType::Ext4
                }
            } else {
                plan.filesystem
            };

            prepared.root_partition = plan.refresh_root_partition.clone();
            prepared.efi_partition = plan.refresh_efi_partition.clone();
            prepared.home_partition = plan.refresh_home_partition.clone();
            prepared.filesystem = effective_fs;

            if let Some(ref hm) = plan.refresh_home_migration {
                if !plan.refresh_home_partition.is_empty() {
                    bail!("Cannot both reuse an existing /home partition and migrate /home to a new one.");
                }
                if hm.new_home_partition.is_empty() || hm.new_home_size_mib < 1024 {
                    bail!("Invalid new /home partition target size.");
                }
                ensure_not_live_media(&hm.disk_path, probe)?;

                if !ctx.dry_run {
                    let home_probe = crate::probe::probe_refresh_home(&plan.refresh_root_partition);
                    if !home_probe.error.is_empty() {
                        bail!("{}", home_probe.error);
                    }
                    if !home_probe.has_home_dir {
                        bail!(
                            "No /home directory found inside {} to copy onto a separate /home partition.",
                            plan.refresh_root_partition
                        );
                    }
                    let new_home_bytes = hm.new_home_size_mib.saturating_mul(1024 * 1024);
                    if new_home_bytes < home_probe.min_recommended_home_bytes {
                        let used_gib =
                            home_probe.home_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        let req_gib = home_probe.min_recommended_home_bytes as f64
                            / (1024.0 * 1024.0 * 1024.0);
                        let avail_gib = new_home_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                        bail!(
                            "Insufficient space for separate /home partition: existing /home uses {used_gib:.1} GiB and needs at least {req_gib:.1} GiB with headroom, but only {avail_gib:.1} GiB was allocated."
                        );
                    }
                    if hm.shrink_partition == plan.refresh_root_partition && hm.shrink_new_mib > 0 {
                        if hm.shrink_new_mib < crate::probe::MIN_SPLIT_REFRESH_ROOT_MIB {
                            bail!(
                                "Shrinking {} to {} MiB would leave less than {:.1} GiB for the refreshed Root system.",
                                plan.refresh_root_partition,
                                hm.shrink_new_mib,
                                crate::probe::MIN_SPLIT_REFRESH_ROOT_MIB as f64 / 1024.0
                            );
                        }
                        let reserve_buf = if effective_fs == FilesystemType::Btrfs {
                            1024 * 1024 * 1024
                        } else {
                            512 * 1024 * 1024
                        };
                        if hm.shrink_new_mib.saturating_mul(1024 * 1024)
                            < home_probe.root_used_bytes.saturating_add(reserve_buf)
                        {
                            bail!(
                                "Cannot safely shrink {} to {} MiB before moving /home because current used data plus filesystem overhead exceeds that size.",
                                plan.refresh_root_partition,
                                hm.shrink_new_mib
                            );
                        }
                    }
                }

                ctx.log(&format!(
                    "Creating new /home partition {} ({} MiB) before copying user data...",
                    hm.new_home_partition, hm.new_home_size_mib
                ));
                apply_partition_operations(&plan.operations, probe, ctx)?;

                // Step 2: Copy /home safely onto the new partition BEFORE wiping Root OS files.
                teardown_block_device(ctx, &plan.refresh_root_partition);
                teardown_block_device(ctx, &hm.new_home_partition);

                let src_mnt = Path::new("/run/parch-refresh-home-src");
                let dst_mnt = Path::new("/run/parch-refresh-home-dst");
                ensure_clean_temp_mount(ctx, src_mnt)?;
                ensure_clean_temp_mount(ctx, dst_mnt)?;
                let src_mnt_s = src_mnt.to_string_lossy().to_string();
                let dst_mnt_s = dst_mnt.to_string_lossy().to_string();
                let src_opts = if effective_fs == FilesystemType::Btrfs {
                    "ro,subvolid=5"
                } else {
                    "ro"
                };
                ctx.run(
                    "mount",
                    &["-o", src_opts, &plan.refresh_root_partition, &src_mnt_s],
                    None,
                    true,
                )?;
                if let Err(e) = ctx.run("mount", &[&hm.new_home_partition, &dst_mnt_s], None, true)
                {
                    let _ = ctx.run("umount", &[&src_mnt_s], None, false);
                    return Err(e);
                }

                let src_dir = if ctx.dry_run {
                    if effective_fs == FilesystemType::Btrfs {
                        src_mnt.join("@home")
                    } else {
                        src_mnt.join("home")
                    }
                } else {
                    match crate::probe::detect_refresh_home_subpath(src_mnt, effective_fs.as_str())
                    {
                        Some((_, p)) => p,
                        None => {
                            let _ = ctx.run("umount", &[&dst_mnt_s], None, false);
                            let _ = ctx.run("umount", &[&src_mnt_s], None, false);
                            bail!(
                                "Could not locate /home inside {} after mounting.",
                                plan.refresh_root_partition
                            );
                        }
                    }
                };
                let src_arg = format!("{}/", src_dir.display());
                let dst_arg = format!("{}/", dst_mnt.display());
                ctx.log(&format!(
                    "Migrating user /home data (excluding .cache, .config, .local, dotfiles) from {} ({}) -> {}...",
                    plan.refresh_root_partition,
                    src_dir.display(),
                    hm.new_home_partition
                ));
                let copy_res = ctx.run(
                    "rsync",
                    &[
                        "-aHAX",
                        "--numeric-ids",
                        "--exclude=/lost+found",
                        "--exclude=/.*",
                        "--exclude=/*/.*",
                        &src_arg,
                        &dst_arg,
                    ],
                    None,
                    true,
                );
                let _ = ctx.run("sync", &[], None, false);
                let _ = ctx.run("umount", &[&dst_mnt_s], None, false);
                let _ = ctx.run("umount", &[&src_mnt_s], None, false);
                copy_res?;

                prepared.home_partition = hm.new_home_partition.clone();
            }

            teardown_block_device(ctx, &plan.refresh_root_partition);
            let has_sep_home = !prepared.home_partition.is_empty();
            if effective_fs == FilesystemType::Btrfs {
                let top = Path::new("/run/parch-btrfs-refresh");
                ensure_clean_temp_mount(ctx, top)?;
                let top_s = top.to_string_lossy().to_string();
                ctx.run(
                    "mount",
                    &["-o", "subvolid=5", &plan.refresh_root_partition, &top_s],
                    None,
                    true,
                )?;
                let mut to_delete = vec!["/@", "/@cache", "/@log", "/@swap"];
                if plan.refresh_home_migration.is_some() {
                    // Safe to reclaim old @home on Btrfs only after rsync to the new /home partition succeeded.
                    to_delete.push("/@home");
                }
                let refresh_prep: Result<()> = (|| {
                    for sub_del in to_delete {
                        delete_btrfs_subvolume_recursive(ctx, top, sub_del)?;
                    }
                    let mut subvols = configured_btrfs_subvolumes(cfg, plan.swap_mode);
                    if has_sep_home {
                        subvols.retain(|(mp, _)| mp != "/home");
                    }
                    for (_, sub) in &subvols {
                        let tgt = top.join(sub.trim_start_matches('/'));
                        if ctx.dry_run || !tgt.exists() {
                            let ts = tgt.to_string_lossy().to_string();
                            ctx.run("btrfs", &["subvolume", "create", &ts], None, true)?;
                        }
                    }
                    Ok(())
                })();
                let _ = ctx.run("umount", &[&top_s], None, false);
                refresh_prep?;

                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &plan.refresh_root_partition,
                    FilesystemType::Btrfs,
                    cfg,
                    plan.swap_mode,
                    false,
                    has_sep_home,
                )?;
            } else {
                if !has_sep_home {
                    bail!(
                        "Refresh mode on ext4 requires selecting an existing separate /home partition or enabling 'Move /home to a New Separate Partition'."
                    );
                }
                prepared.btrfs_subvolumes = format_and_mount_root(
                    ctx,
                    &plan.refresh_root_partition,
                    FilesystemType::Ext4,
                    cfg,
                    plan.swap_mode,
                    true,
                    true,
                )?;
            }
        }
        PartitionMode::Manual => {
            apply_partition_operations(&plan.operations, probe, ctx)?;
            let lvm_raid_formatted = apply_manual_raid_and_lvm_ops(
                &plan.manual_raid_ops,
                &plan.manual_lvm_ops,
                probe,
                ctx,
                &mut prepared,
            )?;
            let Some(manual) = &plan.manual else {
                bail!("Manual mode requires a root partition assignment.");
            };
            if manual.root_partition.is_empty() {
                bail!("Manual mode requires a root partition assignment.");
            }
            ensure_manual_device_not_live(&manual.root_partition, probe)?;

            prepared.root_partition = manual.root_partition.clone();
            prepared.boot_partition = manual.boot_partition.clone();
            prepared.efi_partition = manual.efi_partition.clone();
            prepared.home_partition = manual.home_partition.clone();
            prepared.swap_partition = manual.swap_partition.clone();
            prepared.filesystem = manual.root_filesystem;

            let manual_targets = [
                manual.root_partition.as_str(),
                manual.home_partition.as_str(),
                manual.swap_partition.as_str(),
                manual.boot_partition.as_str(),
            ];
            let mut visited_devs = BTreeSet::new();
            let mut queue: Vec<String> = manual_targets
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| (*s).to_string())
                .collect();
            while let Some(dev) = queue.pop() {
                if !visited_devs.insert(dev.clone()) {
                    continue;
                }
                if let Some(vg) = infer_lvm_vg_from_path(&dev, probe) {
                    if prepared.lvm_vg_name.is_empty() {
                        prepared.lvm_vg_name = vg.clone();
                    }
                    if dev == manual.root_partition {
                        prepared.lvm_root_lv = dev.clone();
                    }
                    if dev == manual.swap_partition {
                        prepared.lvm_swap_lv = dev.clone();
                    }
                    if let Some(vg_info) = probe.lvm_vgs.iter().find(|v| v.name == vg) {
                        for pv in &vg_info.pvs {
                            queue.push(pv.clone());
                        }
                    }
                    for op in &plan.manual_lvm_ops {
                        match op {
                            ManualLvmOp::VgCreate { vg_name, pvs } if vg_name == &vg => {
                                for pv in pvs {
                                    queue.push(pv.clone());
                                }
                            }
                            ManualLvmOp::VgExtend { vg_name, pv } if vg_name == &vg => {
                                queue.push(pv.clone());
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(arr) = probe.raid_arrays.iter().find(|a| a.path == dev) {
                    if !prepared.raid_devices.contains(&arr.path) {
                        prepared.raid_devices.push(arr.path.clone());
                    }
                    for m in &arr.members {
                        let pd = parent_disk_path(m);
                        if !pd.is_empty() && !prepared.raid_member_disks.contains(&pd) {
                            prepared.raid_member_disks.push(pd);
                        }
                    }
                } else if dev.starts_with("/dev/md") && !prepared.raid_devices.contains(&dev) {
                    prepared.raid_devices.push(dev.clone());
                }
            }

            let mut formatted: BTreeSet<String> = plan
                .operations
                .iter()
                .filter(|op| {
                    !op.partition_path.is_empty()
                        && matches!(op.kind, PartitionOpKind::Create | PartitionOpKind::Format)
                })
                .map(|op| op.partition_path.clone())
                .collect();
            formatted.extend(lvm_raid_formatted);

            if !manual.boot_partition.is_empty()
                && manual.format_boot
                && !formatted.contains(&manual.boot_partition)
            {
                teardown_block_device(ctx, &manual.boot_partition);
                let _ = ctx.run("wipefs", &["-af", &manual.boot_partition], None, false);
                ctx.run(
                    "mkfs.ext4",
                    &["-F", "-L", "ParchBoot", &manual.boot_partition],
                    None,
                    true,
                )?;
            }

            if !manual.efi_partition.is_empty()
                && manual.format_efi
                && !formatted.contains(&manual.efi_partition)
            {
                teardown_block_device(ctx, &manual.efi_partition);
                let _ = ctx.run("wipefs", &["-af", &manual.efi_partition], None, false);
                ctx.run(
                    "mkfs.fat",
                    &["-F32", "-n", "EFI", &manual.efi_partition],
                    None,
                    true,
                )?;
            }

            let fmt_root = manual.format_root && !formatted.contains(&manual.root_partition);
            if fmt_root {
                teardown_block_device(ctx, &manual.root_partition);
                if !ctx.dry_run {
                    let _ = ctx.run("wipefs", &["-af", &manual.root_partition], None, false);
                }
            } else if !formatted.contains(&manual.root_partition) && !ctx.dry_run {
                let fs_actual = blkid_fstype(&manual.root_partition, ctx.dry_run);
                if fs_actual.eq_ignore_ascii_case("crypto_LUKS") {
                    bail!(
                        "Root partition {} is LUKS-encrypted (crypto_LUKS) and cannot be mounted directly without formatting. Enable 'Format Partition' in Edit, or delete and recreate it.",
                        manual.root_partition
                    );
                }
            }
            prepared.btrfs_subvolumes = format_and_mount_root(
                ctx,
                &manual.root_partition,
                manual.root_filesystem,
                cfg,
                plan.swap_mode,
                fmt_root,
                !manual.home_partition.is_empty(),
            )?;

            if !manual.home_partition.is_empty()
                && manual.format_home
                && !formatted.contains(&manual.home_partition)
            {
                teardown_block_device(ctx, &manual.home_partition);
                if !ctx.dry_run {
                    let _ = ctx.run("wipefs", &["-af", &manual.home_partition], None, false);
                }
                ctx.run(
                    "mkfs.ext4",
                    &["-F", "-L", "ParchHome", &manual.home_partition],
                    None,
                    true,
                )?;
            }

            if !manual.swap_partition.is_empty() {
                teardown_block_device(ctx, &manual.swap_partition);
                let already_swap = !ctx.dry_run
                    && ctx
                        .run(
                            "blkid",
                            &["-o", "value", "-s", "TYPE", &manual.swap_partition],
                            None,
                            false,
                        )
                        .is_ok_and(|o| o.stdout.trim() == "swap");
                if !formatted.contains(&manual.swap_partition) && !already_swap {
                    if !ctx.dry_run {
                        let _ = ctx.run("wipefs", &["-af", &manual.swap_partition], None, false);
                    }
                    ctx.run("mkswap", &[&manual.swap_partition], None, true)?;
                }
                let _ = ctx.run("swapon", &[&manual.swap_partition], None, false);
                ctx.track_swap(&manual.swap_partition);
                if plan.swap_mode.is_hibernate() {
                    prepared.resume_uuid = blkid_uuid(&manual.swap_partition, ctx.dry_run);
                }
            }
        }
    }

    if !prepared.home_partition.is_empty() {
        let home_dst = ctx.target_root.join("home");
        let hp = prepared.home_partition.clone();
        ctx.mount(&hp, &home_dst, None)?;
    }

    if !prepared.boot_partition.is_empty() {
        let boot_dst = ctx.target_root.join("boot");
        let bp = prepared.boot_partition.clone();
        ctx.mount(&bp, &boot_dst, None)?;
    }

    if !prepared.efi_partition.is_empty() {
        let efi_dst = ctx.target_root.join("boot/efi");
        let ep = prepared.efi_partition.clone();
        ctx.mount(&ep, &efi_dst, None)?;
    }

    if prepared.swap_partition.is_empty() {
        setup_swapfile(
            ctx,
            &mut prepared,
            plan.swap_mode,
            plan.swap_size_mib,
            probe.total_ram_bytes,
        )?;
    }

    Ok(prepared)
}

pub fn render_fstab(prepared: &PreparedTarget, dry_run: bool) -> String {
    let mut lines = vec![
        "# /etc/fstab: static file system information.".to_string(),
        "# Generated by parch-installer.".to_string(),
        String::new(),
    ];

    let root_uuid = blkid_uuid(&prepared.root_partition, dry_run);
    if prepared.filesystem == FilesystemType::Btrfs && !prepared.btrfs_subvolumes.is_empty() {
        for (mp, sub) in &prepared.btrfs_subvolumes {
            let opts = if mp == "/swap" {
                "nodatacow,noatime"
            } else {
                "noatime,compress=zstd:3,space_cache=v2"
            };
            lines.push(format!(
                "UUID={root_uuid} {mp} btrfs {opts},subvol={} 0 0",
                sub.trim_start_matches('/')
            ));
        }
    } else {
        lines.push(format!("UUID={root_uuid} / ext4 defaults,noatime 0 1"));
    }

    if !prepared.home_partition.is_empty() {
        let u = blkid_uuid(&prepared.home_partition, dry_run);
        let hfs = {
            let detected = blkid_fstype(&prepared.home_partition, dry_run);
            if matches!(detected.as_str(), "btrfs" | "xfs") {
                detected
            } else {
                "ext4".to_string()
            }
        };
        lines.push(format!("UUID={u} /home {hfs} defaults,noatime 0 2"));
    }
    if !prepared.boot_partition.is_empty() {
        let u = blkid_uuid(&prepared.boot_partition, dry_run);
        let bfs = {
            let detected = blkid_fstype(&prepared.boot_partition, dry_run);
            if matches!(detected.as_str(), "btrfs" | "xfs" | "vfat") {
                detected
            } else {
                "ext4".to_string()
            }
        };
        lines.push(format!("UUID={u} /boot {bfs} defaults,noatime 0 2"));
    }
    if !prepared.efi_partition.is_empty() {
        let u = blkid_uuid(&prepared.efi_partition, dry_run);
        lines.push(format!("UUID={u} /boot/efi vfat umask=0077 0 2"));
    }
    if !prepared.swap_partition.is_empty() {
        let u = blkid_uuid(&prepared.swap_partition, dry_run);
        lines.push(format!("UUID={u} none swap defaults 0 0"));
    } else if !prepared.swapfile_path.is_empty() {
        lines.push(format!("{} none swap defaults 0 0", prepared.swapfile_path));
    }

    lines.push(String::new());
    lines.join("\n")
}

pub fn write_fstab(prepared: &PreparedTarget, ctx: &MountContext) -> Result<()> {
    let content = render_fstab(prepared, ctx.dry_run);
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would write /etc/fstab ({} lines)",
            content.lines().count()
        ));
        return Ok(());
    }
    let etc_dir = prepared.target_root.join("etc");
    fs::create_dir_all(&etc_dir)?;
    fs::write(etc_dir.join("fstab"), content)?;
    Ok(())
}

#[cfg(test)]
mod tests {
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
    }
}
