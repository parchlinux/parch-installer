use eyre::{bail, Result};
use std::path::Path;

use super::{MountContext, PreparedTarget};

const MAPPER_NAME: &str = "parch_crypt";

pub(super) fn close(ctx: &MountContext, mapper: &str) {
    let _ = ctx.run("cryptsetup", &["close", mapper], None, false);
}

pub(super) fn format_and_open(
    ctx: &mut MountContext,
    prepared: &mut PreparedTarget,
    backing_device: String,
    vg_name: &str,
    passphrase: &str,
) -> Result<String> {
    if passphrase.is_empty() {
        bail!("LUKS passphrase cannot be empty when encryption is enabled.");
    }
    let mapper = MAPPER_NAME;
    if !ctx.dry_run {
        let _ = ctx.run("vgchange", &["-an", vg_name], None, false);
        let mapper_node = format!("/dev/mapper/{mapper}");
        if Path::new(&mapper_node).exists() {
            close(ctx, mapper);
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
    Ok(format!("/dev/mapper/{mapper}"))
}
