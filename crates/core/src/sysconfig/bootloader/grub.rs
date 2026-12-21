use eyre::Result;
use std::fs;
use toml::Value;

use super::super::{chroot_run, write_target_file};
use super::detect::resolve_grub_timeout;
use super::shared::{ensure_online_bootloader_packages, remove_target_packages_if_installed};
use super::sync::{sync_secondary_boot_partitions, sync_secondary_efi_partitions};
use crate::disk::{parent_disk_path, MountContext, PreparedTarget};
use crate::model::{InstallRequest, SystemProbe};

const PARCH_BTRFS_GRUB_PROBER_SCRIPT: &str = r#"#!/bin/sh
# Detect other Linux installations on Btrfs @ subvolumes missed by stock os-prober.

[ "${GRUB_DISABLE_OS_PROBER:-false}" = "true" ] && exit 0
command -v blkid >/dev/null 2>&1 || exit 0
command -v findmnt >/dev/null 2>&1 || exit 0

cur_src=$(findmnt -no SOURCE / 2>/dev/null || true)
cur_dev=${cur_src%%\[*}
[ -n "$cur_dev" ] && cur_dev=$(readlink -f "$cur_dev" 2>/dev/null || printf '%s' "$cur_dev")

probed_devs=""
if command -v os-prober >/dev/null 2>&1; then
    probed_devs=$(os-prober 2>/dev/null | cut -d: -f1 | cut -d@ -f1 || true)
fi

mnt_dir="/tmp/parch-btrfs-prober.$$"
mkdir -p "$mnt_dir" 2>/dev/null || mnt_dir="/tmp/parch-btrfs-prober.$$"
mkdir -p "$mnt_dir" 2>/dev/null || exit 0
cleanup() {
    umount "$mnt_dir" 2>/dev/null || true
    rmdir "$mnt_dir" 2>/dev/null || true
}
trap cleanup EXIT

for dev in $(blkid -t TYPE=btrfs -o device 2>/dev/null); do
    case "$dev" in
        /dev/sr*|/dev/loop*|/dev/zram*|/dev/fd*) continue ;;
    esac
    can_dev=$(readlink -f "$dev" 2>/dev/null || printf '%s' "$dev")
    [ "$can_dev" = "$cur_dev" ] && continue

    already_probed=0
    for pdev in $probed_devs; do
        can_p=$(readlink -f "$pdev" 2>/dev/null || printf '%s' "$pdev")
        if [ "$can_p" = "$can_dev" ]; then
            already_probed=1
            break
        fi
    done
    [ "$already_probed" = "1" ] && continue

    if ! mount -o ro,subvol=@ "$can_dev" "$mnt_dir" 2>/dev/null; then
        mount -o subvol=@ "$can_dev" "$mnt_dir" 2>/dev/null || continue
    fi

    os_rel=""
    if [ -f "$mnt_dir/etc/os-release" ]; then
        os_rel="$mnt_dir/etc/os-release"
    elif [ -f "$mnt_dir/usr/lib/os-release" ]; then
        os_rel="$mnt_dir/usr/lib/os-release"
    fi

    if [ -n "$os_rel" ]; then
        pretty=$(grep -E '^PRETTY_NAME=' "$os_rel" | head -n1 | sed 's/^PRETTY_NAME=//; s/^"//; s/"$//')
        [ -n "$pretty" ] || pretty="Linux"
        uuid=$(blkid -s UUID -o value "$can_dev" 2>/dev/null || true)
        if [ -n "$uuid" ]; then
            ucodes=""
            for uc in intel-ucode.img amd-ucode.img; do
                [ -f "$mnt_dir/boot/$uc" ] && ucodes="$ucodes /@/boot/$uc"
            done
            emitted=0
            for kpath in "$mnt_dir"/boot/vmlinuz-linux "$mnt_dir"/boot/vmlinuz-linux-* "$mnt_dir"/boot/vmlinuz-*; do
                [ -f "$kpath" ] || continue
                kfile=$(basename "$kpath")
                ksuf=${kfile#vmlinuz-}
                initrd_file="initramfs-${ksuf}.img"
                [ -f "$mnt_dir/boot/$initrd_file" ] || continue
                safe_title=$(printf '%s' "$pretty ($ksuf on $dev)" | sed "s/'/'\\\\''/g")
                cat <<EOF
menuentry '${safe_title}' --class arch --class gnu-linux --class gnu --class os {
	insmod gzio
	insmod part_gpt
	insmod part_msdos
	insmod btrfs
	search --no-floppy --fs-uuid --set=root ${uuid}
	linux /@/boot/${kfile} root=UUID=${uuid} rw rootflags=subvol=@ quiet splash
	initrd${ucodes} /@/boot/${initrd_file}
}
EOF
                emitted=1
                break
            done
            if [ "$emitted" = "0" ] && [ -f "$mnt_dir/boot/grub/grub.cfg" ]; then
                safe_title=$(printf '%s' "$pretty (on $dev)" | sed "s/'/'\\\\''/g")
                cat <<EOF
menuentry '${safe_title}' --class arch --class gnu-linux --class gnu --class os {
	insmod gzio
	insmod part_gpt
	insmod part_msdos
	insmod btrfs
	search --no-floppy --fs-uuid --set=root ${uuid}
	configfile /@/boot/grub/grub.cfg
}
EOF
            fi
        fi
    fi

    umount "$mnt_dir" 2>/dev/null || true
done

exit 0
"#;

pub(in crate::sysconfig) fn render_grub_default_config(
    existing: &str,
    cmdline_str: &str,
    timeout_s: u64,
    need_cryptodisk: bool,
    preload_modules: &[&str],
) -> String {
    let timeout_style = if timeout_s == 0 { "hidden" } else { "menu" };
    let mut updated = Vec::new();
    let (
        mut seen_cmd,
        mut seen_to,
        mut seen_style,
        mut seen_prober,
        mut seen_crypto,
        mut seen_preload,
    ) = (false, false, false, false, false, false);
    for line in existing.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("GRUB_CMDLINE_LINUX_DEFAULT=") {
            updated.push(format!("GRUB_CMDLINE_LINUX_DEFAULT=\"{cmdline_str}\""));
            seen_cmd = true;
        } else if trimmed.starts_with("GRUB_TIMEOUT=") {
            updated.push(format!("GRUB_TIMEOUT={timeout_s}"));
            seen_to = true;
        } else if trimmed.starts_with("GRUB_TIMEOUT_STYLE=")
            || trimmed.starts_with("#GRUB_TIMEOUT_STYLE=")
        {
            updated.push(format!("GRUB_TIMEOUT_STYLE={timeout_style}"));
            seen_style = true;
        } else if trimmed.starts_with("GRUB_DISABLE_OS_PROBER=")
            || trimmed.starts_with("#GRUB_DISABLE_OS_PROBER=")
        {
            updated.push("GRUB_DISABLE_OS_PROBER=false".to_string());
            seen_prober = true;
        } else if need_cryptodisk
            && (trimmed.starts_with("GRUB_ENABLE_CRYPTODISK=")
                || trimmed.starts_with("#GRUB_ENABLE_CRYPTODISK="))
        {
            updated.push("GRUB_ENABLE_CRYPTODISK=y".to_string());
            seen_crypto = true;
        } else if !preload_modules.is_empty()
            && (trimmed.starts_with("GRUB_PRELOAD_MODULES=")
                || trimmed.starts_with("#GRUB_PRELOAD_MODULES="))
        {
            let val = trimmed
                .split_once('=')
                .map(|(_, v)| v.trim().trim_matches('"').trim_matches('\''))
                .unwrap_or("");
            let mut mods: Vec<String> = val.split_whitespace().map(str::to_string).collect();
            for m in preload_modules {
                if !mods.iter().any(|x| x == m) {
                    mods.push((*m).to_string());
                }
            }
            updated.push(format!("GRUB_PRELOAD_MODULES=\"{}\"", mods.join(" ")));
            seen_preload = true;
        } else {
            updated.push(line.to_string());
        }
    }
    if !seen_cmd {
        updated.push(format!("GRUB_CMDLINE_LINUX_DEFAULT=\"{cmdline_str}\""));
    }
    if !seen_to {
        updated.push(format!("GRUB_TIMEOUT={timeout_s}"));
    }
    if !seen_style {
        updated.push(format!("GRUB_TIMEOUT_STYLE={timeout_style}"));
    }
    if !seen_prober {
        updated.push("GRUB_DISABLE_OS_PROBER=false".to_string());
    }
    if need_cryptodisk && !seen_crypto {
        updated.push("GRUB_ENABLE_CRYPTODISK=y".to_string());
    }
    if !preload_modules.is_empty() && !seen_preload {
        updated.push(format!(
            "GRUB_PRELOAD_MODULES=\"{}\"",
            preload_modules.join(" ")
        ));
    }
    format!("{}\n", updated.join("\n"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_grub(
    request: &InstallRequest,
    probe: &SystemProbe,
    prepared: &PreparedTarget,
    cmdline: &[String],
    timeout_s: u64,
    grub_id: &str,
    cfg: &Value,
    ctx: &MountContext,
) -> Result<()> {
    if !ctx.dry_run && request.parch.online_mode && probe.internet_connected {
        ensure_online_bootloader_packages(
            request,
            probe,
            cfg,
            ctx,
            &["grub"],
            &["parch-grub"],
            "GRUB",
        )?;
    }

    let effective_timeout_s = resolve_grub_timeout(timeout_s, request, probe, prepared, ctx);
    let cmdline_str = cmdline.join(" ");
    let need_cryptodisk =
        !prepared.luks_backing_partition.is_empty() && prepared.boot_partition.is_empty();
    let mut preload_modules = Vec::new();
    if !prepared.raid_devices.is_empty() {
        preload_modules.push("mdraid1x");
    }
    if !prepared.lvm_vg_name.is_empty() {
        preload_modules.push("lvm");
    }
    let grub_default = ctx.target_root.join("etc/default/grub");
    if ctx.dry_run {
        ctx.log(&format!(
            "[dry-run] Would configure GRUB cmdline: {cmdline_str} (GRUB_TIMEOUT={effective_timeout_s}, preload={preload_modules:?})"
        ));
    } else {
        let existing = if grub_default.is_file() {
            fs::read_to_string(&grub_default)?
        } else {
            String::new()
        };
        let rendered = render_grub_default_config(
            &existing,
            &cmdline_str,
            effective_timeout_s,
            need_cryptodisk,
            &preload_modules,
        );
        if let Some(p) = grub_default.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&grub_default, rendered)?;
    }

    write_target_file(
        ctx,
        "etc/grub.d/35_parch_btrfs_dualboot",
        PARCH_BTRFS_GRUB_PROBER_SCRIPT,
        Some(0o755),
    )?;

    let target_uefi = request.parch.effective_target_uefi(probe);
    if target_uefi {
        let id_arg = format!("--bootloader-id={grub_id}");
        let mut grub_args = vec![
            "grub-install",
            "--target=x86_64-efi",
            "--efi-directory=/boot/efi",
            &id_arg,
            "--recheck",
        ];
        if !probe.is_uefi {
            grub_args.push("--removable");
            grub_args.push("--no-nvram");
        }
        chroot_run(ctx, &grub_args, None, true)?;
        sync_secondary_boot_partitions(prepared, ctx);
        let grub_loader = format!("EFI/{grub_id}/grubx64.efi");
        sync_secondary_efi_partitions(prepared, ctx, grub_id, &grub_loader);
    } else {
        let bios_disks: Vec<String> = if !prepared.raid_member_disks.is_empty() {
            prepared.raid_member_disks.clone()
        } else if !request.storage.target_disk.is_empty() {
            vec![request.storage.target_disk.clone()]
        } else {
            vec![parent_disk_path(&prepared.root_partition)]
        };
        for target_disk in &bios_disks {
            chroot_run(
                ctx,
                &["grub-install", "--target=i386-pc", "--recheck", target_disk],
                None,
                true,
            )?;
        }
    }

    chroot_run(
        ctx,
        &["grub-mkconfig", "-o", "/boot/grub/grub.cfg"],
        None,
        true,
    )?;
    remove_target_packages_if_installed(ctx, &["parch-refind", "refind"], "rEFInd", cfg);
    Ok(())
}
