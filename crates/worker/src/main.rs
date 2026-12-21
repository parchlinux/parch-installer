mod cli;
mod events;
mod install;
mod ipc;

use eyre::Result;
use std::path::Path;

use parch_installer_core::config::{load_config, validate_config};
use parch_installer_core::engine::execute_install;
use parch_installer_core::model::{InstallRequest, RefreshHomeProbe, SystemProbe};
use parch_installer_core::probe::{
    probe_refresh_home, probe_refresh_home_read_only, probe_system, probe_system_read_only,
    scan_migration_candidates, scan_migration_candidates_read_only,
};

use events::EventSink;
use install::{InstallOutcome, ProbeSource};

const TARGET_ROOT: &str = "/mnt/parch-install";

fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("parch worker starting");

    let options = cli::parse_from_env();
    let config_dir = options.config_dir;
    let plan_file = options.plan_file;
    let probe_refresh_home_part = options.probe_refresh_home_part;
    let do_probe = options.do_probe;
    let do_scan_migration = options.do_scan_migration;
    let do_check_config = options.do_check_config;
    let dry_run = options.dry_run;

    if let Some(part_path) = probe_refresh_home_part.as_deref() {
        let res = if dry_run {
            with_dry_run_reason(probe_refresh_home_read_only(part_path))
        } else {
            probe_refresh_home(part_path)
        };
        println!("{}", serde_json::to_string_pretty(&res)?);
        return Ok(());
    }

    if do_check_config {
        let notes = validate_config(config_dir.as_deref())?;
        for n in notes {
            println!("OK: {n}");
        }
        return Ok(());
    }

    let cfg = load_config(config_dir.as_deref())?;

    if do_probe {
        let probe = if dry_run {
            probe_system_read_only(&cfg)
        } else {
            probe_system(&cfg)
        };
        println!("{}", serde_json::to_string_pretty(&probe)?);
        return Ok(());
    }

    if do_scan_migration {
        let cands = if dry_run {
            tracing::info!(
                "Dry-run: skipped mounting unmounted filesystems; scanning migration candidates on already-mounted filesystems only"
            );
            let probe = probe_system_read_only(&cfg);
            scan_migration_candidates_read_only(&probe.disks)
        } else {
            let probe = probe_system(&cfg);
            scan_migration_candidates(&probe.disks)
        };
        println!("{}", serde_json::to_string_pretty(&cands)?);
        return Ok(());
    }

    let log = EventSink::new();
    let probe_fn = |read_only: bool| {
        if read_only {
            probe_system_read_only(&cfg)
        } else {
            probe_system(&cfg)
        }
    };
    let execute = |request: &InstallRequest,
                   probe: &SystemProbe,
                   dry_run: bool,
                   log: &EventSink|
     -> Result<()> {
        execute_install(
            request,
            probe,
            &cfg,
            Path::new(TARGET_ROOT),
            config_dir.as_deref(),
            dry_run,
            log.emitter(),
        )
    };

    if let Some(plan_path) = plan_file {
        let outcome = install::run_install(
            &log,
            dry_run,
            ProbeSource::Fresh,
            || install::load_request(&plan_path, dry_run),
            &probe_fn,
            &execute,
        )?;
        if matches!(outcome, InstallOutcome::Failed) {
            std::process::exit(1);
        }
        return Ok(());
    }

    ipc::run(&log, dry_run, &probe_fn, &execute)
}

fn with_dry_run_reason(mut probe: RefreshHomeProbe) -> RefreshHomeProbe {
    if !probe.error.is_empty() && !probe.error.starts_with("Dry-run:") {
        probe.error = format!("Dry-run: {}", probe.error);
    }
    probe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_reason_annotates_refresh_home_errors_only() {
        let skipped = with_dry_run_reason(RefreshHomeProbe {
            root_partition: "/dev/vda2".to_string(),
            error: "Read-only probe: skipping mount.".to_string(),
            ..Default::default()
        });
        assert!(skipped.error.starts_with("Dry-run: "));
        assert!(skipped.error.contains("skipping mount"));

        let missing = with_dry_run_reason(RefreshHomeProbe {
            root_partition: "/dev/vda2".to_string(),
            ..Default::default()
        });
        assert!(missing.error.is_empty());
    }
}
