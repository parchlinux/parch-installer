use eyre::{bail, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::{
    blkid_uuid, ensure_not_live_media, list_disk_partitions_live, mkfs_partition, parent_disk_path,
    partition_path, teardown_block_device, which_exists, MountContext, PreparedTarget,
};
use crate::model::{ManualLvmOp, ManualRaidOp, RaidLevel, SystemProbe};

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

pub(super) fn wipe_and_partition_raid_disk(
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

pub(super) fn create_mdadm_array(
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
pub(super) fn setup_lvm_layout(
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

fn split_dm_mapper_vg_lv(rest: &str) -> Option<(String, String)> {
    // LVM escapes literal '-' as '--' in /dev/mapper/<vg>-<lv>; split on a single '-' only.
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'-' {
                i += 2;
                continue;
            }
            let vg = rest[..i].replace("--", "-");
            let lv = rest[i + 1..].replace("--", "-");
            if !vg.is_empty() && !lv.is_empty() {
                return Some((vg, lv));
            }
            return None;
        }
        i += 1;
    }
    None
}

pub(super) fn infer_lvm_vg_from_path(dev_path: &str, probe: &SystemProbe) -> Option<String> {
    if let Some(lv) = probe.lvm_lvs.iter().find(|l| l.path == dev_path) {
        return Some(lv.vg_name.clone());
    }
    if let Some(rest) = dev_path.strip_prefix("/dev/mapper/") {
        if let Some((vg, _lv)) = split_dm_mapper_vg_lv(rest) {
            if probe.lvm_vgs.is_empty() || probe.lvm_vgs.iter().any(|v| v.name == vg) {
                return Some(vg);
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

pub(super) fn ensure_manual_device_not_live(dev_path: &str, probe: &SystemProbe) -> Result<()> {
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
                super::unmount_and_teardown_holders(ctx, array_path);
                ctx.run("mdadm", &["--stop", array_path], None, true)?;
                prepared.raid_devices.retain(|r| r != array_path);
            }
        }
    }

    for op in lvm_ops {
        match op {
            ManualLvmOp::PvCreate { device } => {
                ensure_manual_device_not_live(device, probe)?;
                super::unmount_and_teardown_holders(ctx, device);
                ctx.run("pvcreate", &["-ff", "-y", device], None, true)?;
            }
            ManualLvmOp::VgCreate { vg_name, pvs } => {
                let vg = validate_lvm_vg_name(vg_name)?;
                if pvs.is_empty() {
                    bail!("VG '{vg}' requires at least one physical volume.");
                }
                for pv in pvs {
                    ensure_manual_device_not_live(pv, probe)?;
                    super::unmount_and_teardown_holders(ctx, pv);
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
                super::unmount_and_teardown_holders(ctx, pv);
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
                if let Some(vg_info) = probe.lvm_vgs.iter().find(|v| v.name == vg) {
                    for pv in &vg_info.pvs {
                        ensure_manual_device_not_live(pv, probe)?;
                    }
                }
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
                super::unmount_and_teardown_holders(ctx, &lv_path);
                ctx.run("lvremove", &["-f", &lv_path], None, true)?;
            }
        }
    }

    Ok(formatted)
}
