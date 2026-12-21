use eyre::{bail, Result};
use std::collections::BTreeSet;

use super::filesystem::{ext4, format_partition, swap};
use super::manual_storage::ensure_manual_device_not_live;
use super::{blkid_uuid, which_exists, MountContext, PreparedTarget};
use crate::model::{ManualLvmOp, SystemProbe};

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
        swap::format(ctx, &swap_lv, "ParchSwap")?;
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
        ext4::format(ctx, &home_lv, "ParchHome")?;
        prepared.home_partition = home_lv;
    }
    let root_lv = format!("/dev/{vg}/root");
    prepared.lvm_vg_name = vg;
    prepared.lvm_root_lv = root_lv.clone();
    Ok(root_lv)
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

pub(super) fn ensure_manual_lvm_tools(lvm_ops: &[ManualLvmOp], ctx: &MountContext) -> Result<()> {
    if !lvm_ops.is_empty()
        && !ctx.dry_run
        && (!which_exists("pvcreate")
            || !which_exists("vgcreate")
            || !which_exists("lvcreate")
            || !which_exists("vgchange"))
    {
        bail!("LVM2 tools (pvcreate/vgcreate/lvcreate/vgchange) are required to execute manual LVM operations.");
    }
    Ok(())
}

pub(super) fn apply_manual_lvm_ops(
    lvm_ops: &[ManualLvmOp],
    probe: &SystemProbe,
    ctx: &mut MountContext,
) -> Result<BTreeSet<String>> {
    let mut formatted = BTreeSet::new();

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
                    format_partition(ctx, &lv_path, filesystem, label)?;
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
