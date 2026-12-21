use eyre::{bail, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use toml::Value;

use super::super::filesystem::{ext4, fat32, format_and_mount_root};
use super::super::manual_storage::ensure_manual_device_not_live;
use super::super::{
    effective_swap_mib, list_disk_partitions_live, luks2, parent_disk_path, partition_path,
    probe_disk_size_mib, setup_lvm_layout, teardown_block_device, unmount_and_teardown_holders,
    which_exists, MountContext, PreparedTarget,
};
use super::{RaidBackendCapabilities, RaidBackendOps};
use crate::model::{
    BootloaderBackend, InstallRequest, ManualRaidOp, RaidBackend, RaidLevel, StoragePlan,
    SystemProbe,
};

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
            bail!("Empty device path selected in Software RAID array.");
        }
        let canon = fs::canonicalize(trimmed)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| trimmed.to_string());
        if !unique.insert(canon) {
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
    let mut clean: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        .collect::<String>()
        .trim_start_matches('-')
        .to_string();
    clean.truncate(32);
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
        fat32::format(ctx, &efi_part, "EFI")?;
    }
    if !boot_part.is_empty() {
        if !ctx.dry_run {
            let _ = ctx.run("wipefs", &["-af", &boot_part], None, false);
        }
        ext4::format(ctx, &boot_part, "ParchBoot")?;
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

pub(in crate::disk) fn ensure_manual_raid_tools(
    raid_ops: &[ManualRaidOp],
    ctx: &MountContext,
) -> Result<()> {
    if !raid_ops.is_empty() && !ctx.dry_run && !which_exists("mdadm") {
        bail!("mdadm is required to execute manual Software RAID operations.");
    }
    Ok(())
}

pub(in crate::disk) fn apply_manual_raid_ops(
    raid_ops: &[ManualRaidOp],
    probe: &SystemProbe,
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
) -> Result<()> {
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
                unmount_and_teardown_holders(ctx, array_path);
                ctx.run("mdadm", &["--stop", array_path], None, true)?;
                prepared.raid_devices.retain(|r| r != array_path);
            }
        }
    }
    Ok(())
}

pub(super) struct Backend;

pub(super) static BACKEND: Backend = Backend;

impl RaidBackendOps for Backend {
    fn backend(&self) -> RaidBackend {
        RaidBackend::Mdadm
    }

    fn capabilities(&self) -> RaidBackendCapabilities {
        RaidBackendCapabilities {
            levels: &RaidLevel::SELECTABLE,
            requires_uefi: false,
            supports_lvm: true,
            supports_encryption: true,
            supports_swap: true,
            supports_separate_home: true,
            exact_member_count: None,
        }
    }

    fn validate_plan(&self, plan: &StoragePlan, probe: &SystemProbe, _cfg: &Value) -> Result<()> {
        if plan.raid_enabled && plan.raid_backend == RaidBackend::Mdadm {
            validate_raid_plan(plan.raid_level, &plan.raid_disks, probe)?;
        }
        Ok(())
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
        let plan = &request.storage;
        self.validate_plan(plan, probe, cfg)?;
        if !ctx.dry_run && !which_exists("mdadm") {
            bail!("mdadm is required for Software RAID installations.");
        }

        let target_uefi = request.parch.effective_target_uefi(probe);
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
        let need_unencrypted_boot = request.parch.bootloader == BootloaderBackend::Refind
            && target_uefi
            && (plan.encrypt || need_lvm || use_raid);
        let boot_size_mib = need_unencrypted_boot.then_some(1024);

        let efi_req = if target_uefi { efi_size_mib } else { 0 };
        let boot_req = boot_size_mib.unwrap_or(0);
        let per_member_sizes_mib: Vec<u64> = plan
            .raid_disks
            .iter()
            .map(|d| probe_disk_size_mib(d, probe).saturating_sub(efi_req + boot_req))
            .collect();
        let usable_mib = plan.raid_level.usable_size_mib(&per_member_sizes_mib);
        let sw_req = if want_swap_part { swap_part_mib } else { 0 };
        let min_usable_req = sw_req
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
            let ssd = super::super::is_ssd(disk_path, probe);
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
            let crypt_dev = luks2::format_and_open(
                ctx,
                prepared,
                root_dev,
                &plan.erase_vg_name,
                &plan.luks_passphrase,
                plan.luks_use_tpm2,
            )?;
            root_dev = crypt_dev;
        }

        if need_lvm {
            root_dev = setup_lvm_layout(
                ctx,
                prepared,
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
        Ok(())
    }
}
