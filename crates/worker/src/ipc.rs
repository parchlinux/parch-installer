use eyre::Result;
use std::io::{self, BufRead};

use parch_installer_core::model::{InstallRequest, SystemProbe, WorkerCommand, WorkerEvent};
use parch_installer_core::probe::{scan_migration_candidates, scan_migration_candidates_read_only};

use super::events::EventSink;
use super::install::{self, ProbeSource};

pub(super) fn run<Q, X>(log: &EventSink, dry_run: bool, probe_system: &Q, execute: &X) -> Result<()>
where
    Q: Fn(bool) -> SystemProbe,
    X: Fn(&InstallRequest, &SystemProbe, bool, &EventSink) -> Result<()>,
{
    let stdin = io::stdin();
    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(err) => {
                log.emit(&WorkerEvent::Error {
                    message: format!("IPC stdin read error: {err}"),
                });
                return Err(err.into());
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cmd: WorkerCommand = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(err) => {
                log.emit(&WorkerEvent::Error {
                    message: format!("Invalid JSON command: {err}"),
                });
                continue;
            }
        };

        match cmd {
            WorkerCommand::Probe => {
                let probe = probe_system(dry_run);
                log.emit(&WorkerEvent::Probe { data: probe });
            }
            WorkerCommand::ScanMigration => {
                let candidates = if dry_run {
                    tracing::info!(
                        "Dry-run: skipped mounting unmounted filesystems; scanning migration candidates on already-mounted filesystems only"
                    );
                    let probe = probe_system(true);
                    scan_migration_candidates_read_only(&probe.disks)
                } else {
                    let probe = probe_system(false);
                    scan_migration_candidates(&probe.disks)
                };
                log.emit(&WorkerEvent::Migration { candidates });
            }
            WorkerCommand::Install {
                request,
                probe,
                dry_run: req_dry,
            } => {
                let use_dry = dry_run || req_dry;
                tracing::info!(dry_run = use_dry, "starting installation request");
                install::run_install(
                    log,
                    use_dry,
                    ProbeSource::ProvidedIfDry(probe),
                    || Ok(request),
                    probe_system,
                    execute,
                )?;
            }
            WorkerCommand::Quit => {
                log.emit(&WorkerEvent::Bye);
                break;
            }
        }
    }

    Ok(())
}
