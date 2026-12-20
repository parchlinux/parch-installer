use eyre::Result;
use std::path::Path;
use toml::Value;

use crate::disk::{prepare_storage, write_fstab, write_mdadm_conf, MountContext};
use crate::model::{InstallRequest, SystemProbe, WorkerEvent};
use crate::plugins::resolve_workflow_plugins;
use crate::rootfs::{copy_kernel_images, extract_rootfs};
use crate::sysconfig::{
    apply_plugins_to_target, configure_locale_and_keyboard, configure_mkinitcpio_and_bootloader,
    configure_network_carryover, configure_nvidia, configure_parch_tuning,
    configure_users_and_hostname, migrate_user_data, run_online_updates, run_post_install_cleanup,
};

#[tracing::instrument(skip_all, fields(dry_run, target_root = %target_root.display()))]
pub fn execute_install<F>(
    request: &InstallRequest,
    probe: &SystemProbe,
    cfg: &Value,
    target_root: &Path,
    config_dir: Option<&Path>,
    dry_run: bool,
    emit: F,
) -> Result<()>
where
    F: Fn(WorkerEvent) + Send + Sync + Clone + 'static,
{
    let phase = |step_index: usize, title: &str, progress: f64| {
        tracing::info!(step_index, title, progress, "installation phase started");
        emit(WorkerEvent::Phase {
            step_index,
            title: title.to_string(),
            progress,
        });
    };

    let (choice_plugins, script_plugins) = resolve_workflow_plugins(cfg, config_dir)?;

    let emit_log = emit.clone();
    let mut ctx = MountContext::new(target_root.to_path_buf(), dry_run, move |line| {
        emit_log(WorkerEvent::Log {
            line: line.to_string(),
        });
    });

    phase(0, "Preparing disks, partitions, and target mounts", 0.10);
    ctx.log(&format!(
        "Target root: {} (dry_run={dry_run}, online_mode={})",
        target_root.display(),
        request.parch.online_mode
    ));
    let prepared = prepare_storage(request, probe, cfg, &mut ctx)?;

    phase(
        1,
        "Extracting live root filesystem and copying kernel",
        0.28,
    );
    extract_rootfs(cfg, &ctx)?;
    copy_kernel_images(cfg, &ctx)?;
    write_fstab(&prepared, &ctx)?;
    ctx.mount_api_filesystems()?;

    phase(
        2,
        "Synchronizing repositories, updates, and applying plugins",
        0.48,
    );
    run_online_updates(request, probe, cfg, &ctx)?;
    apply_plugins_to_target(request, probe, &choice_plugins, &script_plugins, &ctx)?;

    phase(
        3,
        "Configuring locale, accounts, network, tuning, and NVIDIA",
        0.68,
    );
    configure_locale_and_keyboard(request, &ctx)?;
    configure_users_and_hostname(request, cfg, &ctx)?;
    configure_network_carryover(&ctx)?;
    migrate_user_data(request, &ctx)?;
    configure_parch_tuning(request, probe, cfg, &ctx)?;
    let nvidia_meta = configure_nvidia(request, probe, cfg, &ctx)?;

    phase(4, "Building initramfs and installing bootloader", 0.86);
    write_mdadm_conf(&prepared, &ctx)?;
    configure_mkinitcpio_and_bootloader(request, probe, &prepared, cfg, &nvidia_meta, &ctx)?;

    phase(
        5,
        "Running final cleanup and safely unmounting target",
        0.96,
    );
    run_post_install_cleanup(cfg, &ctx)?;
    ctx.cleanup();

    phase(5, "Installation finished", 1.0);
    Ok(())
}
