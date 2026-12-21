use eyre::{bail, Result};
use std::collections::BTreeSet;
use std::fs;
use toml::Value;

use super::super::filesystem::btrfs::mount_root;
use super::super::{
    is_ssd, parent_disk_path, which_exists, wipe_and_partition_disk, MountContext, PreparedTarget,
};
use super::{RaidBackendCapabilities, RaidBackendOps};
use crate::config::{get_bool, get_u64};
use crate::model::{
    DiskInfo, FilesystemType, InstallRequest, PartitionMode, RaidBackend, RaidLevel, StoragePlan,
    SwapMode, SystemProbe,
};

const NATIVE_BTRFS_RAID_BOOT_MIB: u64 = 1024;
const NATIVE_BTRFS_RAID_MIN_ROOT_MIB: u64 = 6144;
const NATIVE_BTRFS_RAID_REQUIRED_TOOLS: &[&str] = &[
    "sfdisk",
    "wipefs",
    "partprobe",
    "mkfs.fat",
    "mkfs.ext4",
    "mkfs.btrfs",
    "btrfs",
    "blkid",
    "mount",
    "umount",
];

fn canonical_device_path(path: &str) -> String {
    fs::canonicalize(path)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| path.to_string())
}

fn same_device(a: &str, b: &str) -> bool {
    canonical_device_path(a) == canonical_device_path(b)
}

fn validate_safe_dev_path(path: &str) -> Result<()> {
    if path.is_empty() || path.trim() != path {
        bail!("Native Btrfs RAID1 requires non-empty /dev device paths without surrounding whitespace.");
    }
    if !path.starts_with("/dev/") || path == "/dev/" || path.ends_with('/') {
        bail!("Invalid device path '{path}' for native Btrfs RAID1 (expected a safe /dev/ whole-disk path).");
    }
    if path.contains("//") || path.contains("..") {
        bail!("Unsafe device path '{path}' for native Btrfs RAID1.");
    }
    if !path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | '+' | ':' | '@'))
    {
        bail!("Unsafe characters in device path '{path}' for native Btrfs RAID1.");
    }
    let rest = &path[5..];
    if rest
        .split('/')
        .any(|component| component.is_empty() || component == "." || component == "..")
    {
        bail!("Invalid device path '{path}' for native Btrfs RAID1.");
    }
    Ok(())
}

fn disk_is_live_media(disk: &DiskInfo, probe: &SystemProbe) -> bool {
    if disk.is_live_media {
        return true;
    }
    for live in probe.disks.iter().filter(|d| d.is_live_media) {
        if same_device(&disk.path, &live.path)
            || live
                .partitions
                .iter()
                .any(|part| same_device(&disk.path, &part.path))
        {
            return true;
        }
    }
    false
}

fn disk_is_mounted(disk: &DiskInfo, probe: &SystemProbe) -> bool {
    if disk
        .partitions
        .iter()
        .any(|part| !part.mountpoint.trim().is_empty())
    {
        return true;
    }
    for array in &probe.raid_arrays {
        if array.mountpoint.trim().is_empty() {
            continue;
        }
        if same_device(&array.path, &disk.path)
            || array.members.iter().any(|member| {
                same_device(member, &disk.path)
                    || same_device(&parent_disk_path(member), &disk.path)
            })
        {
            return true;
        }
    }
    for lv in &probe.lvm_lvs {
        if lv.mountpoint.trim().is_empty() {
            continue;
        }
        if let Some(vg) = probe.lvm_vgs.iter().find(|v| v.name == lv.vg_name) {
            if vg.pvs.iter().any(|pv| {
                same_device(pv, &disk.path) || same_device(&parent_disk_path(pv), &disk.path)
            }) {
                return true;
            }
        }
    }
    false
}

/// Validates a native Btrfs RAID1 plan without touching any device and resolves
/// each requested member to its probe-known whole-disk path.
///
/// Returns `Ok(None)` when native Btrfs RAID is not selected (`raid_enabled` is
/// false or `raid_backend` is `Mdadm`), leaving mdadm validation to `validate_raid_plan`.
fn validate_and_resolve_btrfs_raid_plan(
    plan: &StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
) -> Result<Option<Vec<String>>> {
    if !plan.raid_enabled || plan.raid_backend != RaidBackend::Btrfs {
        return Ok(None);
    }
    if !get_bool(cfg, "partition", "allow_software_raid", true) {
        bail!(
            "Software RAID is disabled by configuration (partition.allow_software_raid = false)."
        );
    }
    if plan.mode != PartitionMode::Erase {
        bail!("Native Btrfs RAID1 is only supported in Erase Disk mode.");
    }
    if !probe.is_uefi {
        bail!("Native Btrfs RAID1 requires UEFI firmware boot.");
    }
    if plan.filesystem != FilesystemType::Btrfs {
        bail!("Native Btrfs RAID1 requires the Btrfs filesystem.");
    }
    if plan.raid_level != RaidLevel::Raid1 {
        bail!("Native Btrfs RAID only supports RAID 1 (mirroring).");
    }
    if plan.swap_mode != SwapMode::None {
        bail!("Native Btrfs RAID1 does not support swap or hibernation.");
    }
    if plan.erase_use_lvm {
        bail!("Native Btrfs RAID1 does not support LVM.");
    }
    if plan.encrypt {
        bail!("Native Btrfs RAID1 does not support encryption.");
    }
    if plan.erase_separate_home {
        bail!("Native Btrfs RAID1 does not support a separate /home partition.");
    }
    if plan.raid_disks.len() != 2 {
        bail!(
            "Native Btrfs RAID1 requires exactly two whole disks (selected: {}).",
            plan.raid_disks.len()
        );
    }
    let efi_size_mib = get_u64(cfg, "partition", "efi_size_mib", 512);
    if efi_size_mib == 0 {
        bail!("Native Btrfs RAID1 requires a positive partition.efi_size_mib.");
    }
    let min_disk_mib = efi_size_mib
        .saturating_add(NATIVE_BTRFS_RAID_BOOT_MIB)
        .saturating_add(NATIVE_BTRFS_RAID_MIN_ROOT_MIB);

    let mut seen_canonical = BTreeSet::new();
    let mut members = Vec::with_capacity(plan.raid_disks.len());
    for raw in &plan.raid_disks {
        validate_safe_dev_path(raw)?;
        let canonical = canonical_device_path(raw);
        if !seen_canonical.insert(canonical) {
            bail!("Duplicate device '{raw}' selected for native Btrfs RAID1.");
        }
        let disk = probe
            .disks
            .iter()
            .find(|disk| {
                same_device(&disk.path, raw)
                    && !disk.path.trim().is_empty()
                    && validate_safe_dev_path(disk.path.trim()).is_ok()
            })
            .ok_or_else(|| {
                eyre::eyre!("Device '{raw}' is not a known whole disk from the current probe.")
            })?;
        if disk_is_live_media(disk, probe) {
            bail!("Refusing native Btrfs RAID1 on live boot media device '{raw}'.");
        }
        if disk_is_mounted(disk, probe) {
            bail!("Refusing native Btrfs RAID1 on mounted device '{raw}'. Unmount it before continuing.");
        }
        if disk.size_bytes == 0 {
            bail!("Cannot determine size of native Btrfs RAID1 member '{raw}'.");
        }
        let size_mib = disk.size_bytes / (1024 * 1024);
        if size_mib < min_disk_mib {
            bail!(
                "Native Btrfs RAID1 member '{raw}' is too small ({size_mib} MiB); each disk needs at least {min_disk_mib} MiB ({efi_size_mib} MiB EFI + {NATIVE_BTRFS_RAID_BOOT_MIB} MiB /boot + {NATIVE_BTRFS_RAID_MIN_ROOT_MIB} MiB root)."
            );
        }
        members.push(disk.path.clone());
    }
    Ok(Some(members))
}

/// Validates a native Btrfs RAID1 plan without touching any device.
///
/// Returns `Ok(())` when native Btrfs RAID is not selected (`raid_enabled` is false
/// or `raid_backend` is `Mdadm`), leaving mdadm validation to `validate_raid_plan`.
pub fn validate_btrfs_raid_plan(
    plan: &StoragePlan,
    probe: &SystemProbe,
    cfg: &Value,
) -> Result<()> {
    BACKEND.validate_plan(plan, probe, cfg)
}

fn format_native_raid(ctx: &MountContext, members: &[String], label: &str) -> Result<()> {
    let lbl = label.chars().take(255).collect::<String>();
    let mut args = vec!["-f"];
    if !lbl.is_empty() {
        args.push("-L");
        args.push(&lbl);
    }
    args.extend(["-d", "raid1", "-m", "raid1"]);
    for member in members {
        args.push(member.as_str());
    }
    ctx.run("mkfs.btrfs", &args, None, true)?;
    Ok(())
}

fn scan_native_raid_devices(ctx: &MountContext, members: &[String]) -> Result<()> {
    let mut args = vec!["device", "scan"];
    for member in members {
        args.push(member.as_str());
    }
    ctx.run("btrfs", &args, None, true)?;
    Ok(())
}

fn prepare_native_raid(
    ctx: &mut MountContext,
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    prepared: &mut PreparedTarget,
    efi_size_mib: u64,
) -> Result<()> {
    let plan = &request.storage;
    let members = validate_and_resolve_btrfs_raid_plan(plan, probe, cfg)?
        .ok_or_else(|| eyre::eyre!("Native Btrfs RAID1 is not enabled."))?;
    if !ctx.dry_run {
        for tool in NATIVE_BTRFS_RAID_REQUIRED_TOOLS {
            if !which_exists(tool) {
                bail!("Required tool '{tool}' is missing for native Btrfs RAID1 installation.");
            }
        }
    }

    let mut root_members = Vec::with_capacity(members.len());
    let mut secondary_efis = Vec::new();
    let mut secondary_boots = Vec::new();
    for (idx, disk_path) in members.iter().enumerate() {
        let ssd = is_ssd(disk_path, probe);
        let (efi_part, boot_part, _swap_part, root_part, _home_part) = wipe_and_partition_disk(
            ctx,
            disk_path,
            probe,
            Some(efi_size_mib),
            Some(NATIVE_BTRFS_RAID_BOOT_MIB),
            None,
            None,
            ssd,
        )?;
        if idx == 0 {
            prepared.efi_partition = efi_part;
            prepared.boot_partition = boot_part;
        } else {
            if !efi_part.is_empty() {
                secondary_efis.push(efi_part);
            }
            if !boot_part.is_empty() {
                secondary_boots.push(boot_part);
            }
        }
        root_members.push(root_part);
    }

    prepared.secondary_efi_partitions = secondary_efis;
    prepared.secondary_boot_partitions = secondary_boots;
    prepared.filesystem = FilesystemType::Btrfs;

    format_native_raid(ctx, &root_members, "ParchRoot")?;
    scan_native_raid_devices(ctx, &root_members)?;

    let root_dev = root_members
        .first()
        .cloned()
        .ok_or_else(|| eyre::eyre!("Native Btrfs RAID1 requires two root member partitions."))?;
    prepared.btrfs_raid_members = root_members;
    prepared.root_partition = root_dev.clone();
    prepared.btrfs_subvolumes = mount_root(ctx, &root_dev, cfg, plan.swap_mode, false)?;
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl RaidBackendOps for Backend {
    fn backend(&self) -> RaidBackend {
        RaidBackend::Btrfs
    }

    fn capabilities(&self) -> RaidBackendCapabilities {
        RaidBackendCapabilities {
            levels: &[RaidLevel::Raid1],
            requires_uefi: true,
            supports_lvm: false,
            supports_encryption: false,
            supports_swap: false,
            supports_separate_home: false,
            exact_member_count: Some(2),
        }
    }

    fn validate_plan(&self, plan: &StoragePlan, probe: &SystemProbe, cfg: &Value) -> Result<()> {
        validate_and_resolve_btrfs_raid_plan(plan, probe, cfg).map(|_| ())
    }

    fn prepare(
        &self,
        ctx: &mut MountContext,
        request: &InstallRequest,
        probe: &SystemProbe,
        cfg: &Value,
        prepared: &mut PreparedTarget,
        efi_size_mib: u64,
    ) -> Result<()> {
        prepare_native_raid(ctx, request, probe, cfg, prepared, efi_size_mib)
    }
}
