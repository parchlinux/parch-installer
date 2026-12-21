use eyre::{bail, Context, Result};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::{which_exists, MountContext, PreparedTarget};

const MAPPER_NAME: &str = "parch_crypt";

/// Returns `true` when a TPM2 device node is exposed by the kernel.
pub fn tpm2_available() -> bool {
    Path::new("/dev/tpmrm0").exists() || Path::new("/dev/tpm0").exists()
}

pub(super) fn close(ctx: &MountContext, mapper: &str) {
    let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
}

struct TempKeyFile(PathBuf);

impl Drop for TempKeyFile {
    fn drop(&mut self) {
        if let Ok(meta) = fs::metadata(&self.0) {
            let zeros = vec![0u8; meta.len() as usize];
            if let Ok(mut f) = OpenOptions::new().write(true).open(&self.0) {
                let _ = f.write_all(&zeros);
                let _ = f.flush();
            }
        }
        let _ = fs::remove_file(&self.0);
    }
}

fn create_temp_random_keyfile() -> Result<TempKeyFile> {
    let path = PathBuf::from(format!("/tmp/parch-luks-tpm2-{}.key", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut key = [0u8; 64];
    fs::File::open("/dev/urandom")
        .context("Failed to open /dev/urandom for temporary LUKS key")?
        .read_exact(&mut key)
        .context("Failed to read random bytes for temporary LUKS key")?;
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("Failed to create temporary keyfile {}", path.display()))?;
    f.write_all(&key)?;
    f.flush()?;
    Ok(TempKeyFile(path))
}

fn write_temp_passphrase_keyfile(passphrase: &str) -> Result<TempKeyFile> {
    let path = PathBuf::from(format!("/tmp/parch-luks-pass-{}.key", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("Failed to create temporary keyfile {}", path.display()))?;
    f.write_all(passphrase.as_bytes())?;
    f.flush()?;
    Ok(TempKeyFile(path))
}

pub(super) fn format_and_open(
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
    backing_device: String,
    vg_name: &str,
    passphrase: &str,
    use_tpm2: bool,
) -> Result<String> {
    if !use_tpm2 && passphrase.is_empty() {
        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
    }
    if use_tpm2 && !ctx.dry_run {
        if !tpm2_available() {
            bail!(
                "No TPM2 device (/dev/tpmrm0 or /dev/tpm0) was detected; disable TPM2 unlock or enter a LUKS passphrase."
            );
        }
        if !which_exists("systemd-cryptenroll") {
            bail!("systemd-cryptenroll is required to enroll a TPM2 key slot.");
        }
    }

    let mapper = MAPPER_NAME;
    if !ctx.dry_run {
        let _ = ctx.run("vgchange", &["-an", vg_name], None, false);
        let mapper_node = format!("/dev/mapper/{mapper}");
        if Path::new(&mapper_node).exists() {
            close(ctx, mapper);
        }
    }

    if use_tpm2 {
        let using_temp_key = passphrase.is_empty();
        if ctx.dry_run {
            let tmp_label = "/tmp/parch-luks-tpm2.key";
            if using_temp_key {
                ctx.run(
                    "cryptsetup",
                    &[
                        "luksFormat",
                        "--type",
                        "luks2",
                        "--batch-mode",
                        "--key-file",
                        tmp_label,
                        backing_device.as_str(),
                    ],
                    None,
                    true,
                )?;
                ctx.run(
                    "cryptsetup",
                    &[
                        "open",
                        "--key-file",
                        tmp_label,
                        backing_device.as_str(),
                        mapper,
                    ],
                    None,
                    true,
                )?;
                ctx.run(
                    "systemd-cryptenroll",
                    &[
                        "--tpm2-device=auto",
                        "--tpm2-pcrs=0+7",
                        "--unlock-key-file",
                        tmp_label,
                        backing_device.as_str(),
                    ],
                    None,
                    true,
                )?;
                ctx.run(
                    "systemd-cryptenroll",
                    &[
                        "--recovery-key",
                        "--unlock-key-file",
                        tmp_label,
                        backing_device.as_str(),
                    ],
                    None,
                    true,
                )?;
                ctx.run(
                    "cryptsetup",
                    &[
                        "luksRemoveKey",
                        "--batch-mode",
                        "--key-file",
                        tmp_label,
                        backing_device.as_str(),
                        tmp_label,
                    ],
                    None,
                    true,
                )?;
            } else {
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
                        backing_device.as_str(),
                    ],
                    Some(passphrase),
                    true,
                )?;
                ctx.run(
                    "cryptsetup",
                    &["open", "--key-file=-", backing_device.as_str(), mapper],
                    Some(passphrase),
                    true,
                )?;
                ctx.run(
                    "systemd-cryptenroll",
                    &[
                        "--tpm2-device=auto",
                        "--tpm2-pcrs=0+7",
                        "--unlock-key-file",
                        tmp_label,
                        backing_device.as_str(),
                    ],
                    None,
                    true,
                )?;
            }
            ctx.track_luks(mapper);
            prepared.luks_mapper_name = mapper.to_string();
            prepared.luks_backing_partition = backing_device;
            prepared.luks_use_tpm2 = true;
            return Ok(format!("/dev/mapper/{mapper}"));
        }

        let tmp_key = if using_temp_key {
            create_temp_random_keyfile()?
        } else {
            write_temp_passphrase_keyfile(passphrase)?
        };
        let key_s = tmp_key.0.to_string_lossy().to_string();

        ctx.run(
            "cryptsetup",
            &[
                "luksFormat",
                "--type",
                "luks2",
                "--batch-mode",
                "--key-file",
                &key_s,
                backing_device.as_str(),
            ],
            None,
            true,
        )?;
        ctx.run(
            "cryptsetup",
            &[
                "open",
                "--key-file",
                &key_s,
                backing_device.as_str(),
                mapper,
            ],
            None,
            true,
        )?;
        ctx.track_luks(mapper);

        ctx.run(
            "systemd-cryptenroll",
            &[
                "--tpm2-device=auto",
                "--tpm2-pcrs=0+7",
                "--unlock-key-file",
                &key_s,
                backing_device.as_str(),
            ],
            None,
            true,
        )?;

        if using_temp_key {
            match ctx.run(
                "systemd-cryptenroll",
                &[
                    "--recovery-key",
                    "--unlock-key-file",
                    &key_s,
                    backing_device.as_str(),
                ],
                None,
                true,
            ) {
                Ok(out) => {
                    let rec = out.stdout.trim();
                    if !rec.is_empty() {
                        ctx.log(&format!(
                            "IMPORTANT — Save your LUKS2 TPM2 recovery key: {rec}"
                        ));
                    }
                }
                Err(err) => {
                    ctx.log(&format!(
                        "Warning: Failed to enroll recovery key ({err}); keeping temporary key slot disabled is skipped."
                    ));
                    prepared.luks_mapper_name = mapper.to_string();
                    prepared.luks_backing_partition = backing_device;
                    prepared.luks_use_tpm2 = true;
                    return Ok(format!("/dev/mapper/{mapper}"));
                }
            }
            ctx.run(
                "cryptsetup",
                &[
                    "luksRemoveKey",
                    "--batch-mode",
                    "--key-file",
                    &key_s,
                    backing_device.as_str(),
                    &key_s,
                ],
                None,
                true,
            )?;
        }

        prepared.luks_mapper_name = mapper.to_string();
        prepared.luks_backing_partition = backing_device;
        prepared.luks_use_tpm2 = true;
        return Ok(format!("/dev/mapper/{mapper}"));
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
            backing_device.as_str(),
        ],
        Some(passphrase),
        true,
    )?;
    ctx.run(
        "cryptsetup",
        &["open", "--key-file=-", backing_device.as_str(), mapper],
        Some(passphrase),
        true,
    )?;
    ctx.track_luks(mapper);
    prepared.luks_mapper_name = mapper.to_string();
    prepared.luks_backing_partition = backing_device;
    prepared.luks_use_tpm2 = false;
    Ok(format!("/dev/mapper/{mapper}"))
}
