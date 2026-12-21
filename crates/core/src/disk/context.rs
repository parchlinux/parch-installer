use eyre::{bail, Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::luks2;
use crate::model::FilesystemType;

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
    pub luks_use_tpm2: bool,
    pub lvm_vg_name: String,
    pub lvm_root_lv: String,
    pub lvm_swap_lv: String,
    pub raid_devices: Vec<String>,
    pub raid_member_disks: Vec<String>,
    pub btrfs_raid_members: Vec<String>,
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
            luks2::close(self, &mapper);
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

pub(super) fn ensure_clean_temp_mount(ctx: &MountContext, mountpoint: &Path) -> Result<()> {
    if !ctx.dry_run {
        let mp_s = mountpoint.to_string_lossy().to_string();
        let _ = ctx.run("umount", &[&mp_s], None, false);
        fs::create_dir_all(mountpoint)?;
    }
    Ok(())
}
