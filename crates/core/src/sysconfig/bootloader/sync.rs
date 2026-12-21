use std::fs;
use std::path::Path;

use super::super::which_exists;
use crate::disk::{parent_disk_path, MountContext, PreparedTarget};

pub(super) fn sync_secondary_boot_partitions(prepared: &PreparedTarget, ctx: &MountContext) {
    if prepared.secondary_boot_partitions.is_empty() {
        return;
    }
    let primary_boot_dir = ctx.target_root.join("boot");
    let src_arg = format!("{}/", primary_boot_dir.display());
    for sec_part in &prepared.secondary_boot_partitions {
        if ctx.dry_run {
            ctx.log(&format!(
                "[dry-run] Would mirror /boot contents to secondary RAID /boot partition {sec_part}"
            ));
            continue;
        }
        let tmp_mnt = Path::new("/tmp/parch-boot-clone");
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&tmp_s], None, false);
        if let Err(e) = fs::create_dir_all(tmp_mnt) {
            ctx.log(&format!(
                "Warning: failed to create temp mountpoint for secondary /boot {sec_part}: {e}"
            ));
            continue;
        }
        match ctx.run("mount", &[sec_part, &tmp_s], None, false) {
            Ok(out) if out.code == 0 => {
                let dst_arg = format!("{}/", tmp_mnt.display());
                // Exclude /efi mountpoint so we don't recursively copy the mounted ESP into /boot
                match ctx.run(
                    "rsync",
                    &["-a", "--delete", "--exclude=/efi", &src_arg, &dst_arg],
                    None,
                    false,
                ) {
                    Ok(r) if r.code == 0 => {}
                    Ok(r) => ctx.log(&format!(
                        "Warning: rsync to secondary /boot {sec_part} exited with code {}",
                        r.code
                    )),
                    Err(e) => ctx.log(&format!(
                        "Warning: failed to run rsync for secondary /boot {sec_part}: {e}"
                    )),
                }
                let _ = ctx.run("sync", &[], None, false);
                let _ = ctx.run("umount", &[&tmp_s], None, false);
            }
            Ok(out) => ctx.log(&format!(
                "Warning: could not mount secondary /boot {sec_part} (exit {})",
                out.code
            )),
            Err(e) => ctx.log(&format!(
                "Warning: failed to mount secondary /boot {sec_part}: {e}"
            )),
        }
    }
}

pub(super) fn sync_secondary_efi_partitions(
    prepared: &PreparedTarget,
    ctx: &MountContext,
    boot_label: &str,
    loader_rel: &str,
) {
    if prepared.secondary_efi_partitions.is_empty() {
        return;
    }
    let primary_efi_dir = ctx.target_root.join("boot/efi");
    let src_arg = format!("{}/", primary_efi_dir.display());
    for (idx, sec_part) in prepared.secondary_efi_partitions.iter().enumerate() {
        if ctx.dry_run {
            ctx.log(&format!(
                "[dry-run] Would clone ESP contents from /boot/efi to secondary RAID ESP {sec_part} (fallback BOOTX64.EFI + efibootmgr entry)"
            ));
            continue;
        }
        let tmp_mnt = Path::new("/tmp/parch-esp-clone");
        let tmp_s = tmp_mnt.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&tmp_s], None, false);
        if let Err(e) = fs::create_dir_all(tmp_mnt) {
            ctx.log(&format!(
                "Warning: failed to create temp mountpoint for secondary ESP {sec_part}: {e}"
            ));
            continue;
        }
        match ctx.run("mount", &[sec_part, &tmp_s], None, false) {
            Ok(out) if out.code == 0 => {
                let dst_arg = format!("{}/", tmp_mnt.display());
                // FAT32 does not support POSIX perms/owners/groups; avoid rsync exit 23 skipping fallback EFI copy.
                match ctx.run(
                    "rsync",
                    &[
                        "-rt",
                        "--delete",
                        "--no-perms",
                        "--no-owner",
                        "--no-group",
                        "--modify-window=1",
                        &src_arg,
                        &dst_arg,
                    ],
                    None,
                    false,
                ) {
                    Ok(r) if r.code == 0 => {
                        let loader_src = tmp_mnt.join(loader_rel);
                        let fallback_dir = tmp_mnt.join("EFI/BOOT");
                        let fallback_efi = fallback_dir.join("BOOTX64.EFI");
                        if loader_src.is_file() && !fallback_efi.is_file() {
                            if let Err(e) = fs::create_dir_all(&fallback_dir)
                                .and_then(|_| fs::copy(&loader_src, &fallback_efi).map(|_| ()))
                            {
                                ctx.log(&format!(
                                    "Warning: failed to install fallback EFI/BOOT/BOOTX64.EFI on {sec_part}: {e}"
                                ));
                            }
                        }
                    }
                    Ok(r) => ctx.log(&format!(
                        "Warning: rsync to secondary ESP {sec_part} exited with code {}",
                        r.code
                    )),
                    Err(e) => ctx.log(&format!(
                        "Warning: failed to run rsync for secondary ESP {sec_part}: {e}"
                    )),
                }
                let _ = ctx.run("sync", &[], None, false);
                let _ = ctx.run("umount", &[&tmp_s], None, false);

                if which_exists("efibootmgr") {
                    let disk = parent_disk_path(sec_part);
                    let part_num = sec_part
                        .rsplit(|c: char| !c.is_ascii_digit())
                        .next()
                        .unwrap_or("");
                    if !disk.is_empty() && !part_num.is_empty() {
                        let sec_label = format!("{boot_label} (RAID Backup {})", idx + 2);
                        let win_loader = format!("\\{}", loader_rel.replace('/', "\\"));
                        let res = ctx.run(
                            "efibootmgr",
                            &[
                                "--create",
                                "--disk",
                                &disk,
                                "--part",
                                part_num,
                                "--label",
                                &sec_label,
                                "--loader",
                                &win_loader,
                            ],
                            None,
                            false,
                        );
                        if res.map(|o| o.code != 0).unwrap_or(true) {
                            ctx.log(&format!(
                                "Warning: could not register backup UEFI NVRAM entry for {sec_part}"
                            ));
                        }
                    }
                }
            }
            Ok(out) => ctx.log(&format!(
                "Warning: could not mount secondary ESP {sec_part} (exit {})",
                out.code
            )),
            Err(e) => ctx.log(&format!(
                "Warning: failed to mount secondary ESP {sec_part}: {e}"
            )),
        }
    }
}
