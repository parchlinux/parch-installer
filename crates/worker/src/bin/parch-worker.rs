#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used)]

use eyre::{Context, Result};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use parch_installer_core::config::{load_config, validate_config};
use parch_installer_core::engine::execute_install;
use parch_installer_core::model::{InstallRequest, WorkerCommand, WorkerEvent};
use parch_installer_core::probe::{probe_refresh_home, probe_system, scan_migration_candidates};

const LOCK_PATH: &str = "/var/lock/parch-installer.lock";
const SESSION_LOG_PATH: &str = "/tmp/parch-installer.log";

fn acquire_process_lock() -> Option<nix::fcntl::Flock<fs::File>> {
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_PATH)
    {
        return nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock).ok();
    }
    None
}

fn emit_event(ev: &WorkerEvent, log_file: &Arc<Mutex<Option<fs::File>>>) {
    if let Ok(json_line) = serde_json::to_string(ev) {
        println!("{json_line}");
        let _ = io::stdout().flush();

        if let Ok(mut guard) = log_file.lock() {
            if let Some(ref mut f) = *guard {
                if let WorkerEvent::Log { line } = ev {
                    let _ = writeln!(f, "{line}");
                } else {
                    let _ = writeln!(f, "{json_line}");
                }
            }
        }
    }
}

fn main() -> Result<()> {
    color_eyre::install()?;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("parch worker starting");

    let mut args = env::args().skip(1);
    let mut config_dir: Option<PathBuf> = None;
    let mut plan_file: Option<PathBuf> = None;
    let mut do_probe = false;
    let mut do_scan_migration = false;
    let mut probe_refresh_home_part: Option<String> = None;
    let mut do_check_config = false;
    let mut dry_run = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config-dir" => {
                if let Some(v) = args.next() {
                    config_dir = Some(PathBuf::from(v));
                }
            }
            "--plan" => {
                if let Some(v) = args.next() {
                    plan_file = Some(PathBuf::from(v));
                }
            }
            "--probe" => do_probe = true,
            "--scan-migration" => do_scan_migration = true,
            "--probe-refresh-home" => {
                if let Some(v) = args.next() {
                    probe_refresh_home_part = Some(v);
                }
            }
            "--check-config" => do_check_config = true,
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                println!(
                    "Usage: parch-worker [--config-dir DIR] [--probe | --scan-migration | --probe-refresh-home PART | --check-config | --plan FILE] [--dry-run]"
                );
                return Ok(());
            }
            other => {
                eprintln!("Unknown option: {other}");
                std::process::exit(2);
            }
        }
    }

    if let Some(ref part_path) = probe_refresh_home_part {
        let res = probe_refresh_home(part_path);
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
        let probe = probe_system(&cfg);
        println!("{}", serde_json::to_string_pretty(&probe)?);
        return Ok(());
    }

    if do_scan_migration {
        let probe = probe_system(&cfg);
        let cands = scan_migration_candidates(&probe.disks);
        println!("{}", serde_json::to_string_pretty(&cands)?);
        return Ok(());
    }

    let log_handle = Arc::new(Mutex::new(
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(SESSION_LOG_PATH)
            .ok(),
    ));

    if let Some(plan_path) = plan_file {
        let _lock = if !dry_run && nix::unistd::geteuid().is_root() {
            match acquire_process_lock() {
                Some(f) => Some(f),
                None => {
                    emit_event(
                        &WorkerEvent::Failed {
                            title: "Installer Already Running".to_string(),
                            details: format!("Another installation process holds {LOCK_PATH}."),
                        },
                        &log_handle,
                    );
                    std::process::exit(1);
                }
            }
        } else {
            None
        };
        tracing::info!(plan = %plan_path.display(), dry_run, "starting install from plan file");
        let raw = fs::read_to_string(&plan_path)
            .with_context(|| format!("Failed to read {}", plan_path.display()))?;
        let request: InstallRequest = serde_json::from_str(&raw)?;
        let probe = probe_system(&cfg);
        let log_c = Arc::clone(&log_handle);

        let res = execute_install(
            &request,
            &probe,
            &cfg,
            Path::new("/mnt/parch-install"),
            config_dir.as_deref(),
            dry_run,
            move |ev| emit_event(&ev, &log_c),
        );
        match res {
            Ok(()) => emit_event(&WorkerEvent::Finished { ok: true }, &log_handle),
            Err(err) => {
                tracing::error!(error = %err, "installation failed");
                emit_event(
                    &WorkerEvent::Failed {
                        title: "Installation Failed".to_string(),
                        details: format!("{err:#}"),
                    },
                    &log_handle,
                );
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    // Stdio JSON-Lines IPC mode
    let stdin = io::stdin();
    for line_res in stdin.lock().lines() {
        let line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cmd: WorkerCommand = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(err) => {
                emit_event(
                    &WorkerEvent::Error {
                        message: format!("Invalid JSON command: {err}"),
                    },
                    &log_handle,
                );
                continue;
            }
        };

        match cmd {
            WorkerCommand::Probe => {
                let probe = probe_system(&cfg);
                emit_event(&WorkerEvent::Probe { data: probe }, &log_handle);
            }
            WorkerCommand::ScanMigration => {
                let probe = probe_system(&cfg);
                let cands = scan_migration_candidates(&probe.disks);
                emit_event(&WorkerEvent::Migration { candidates: cands }, &log_handle);
            }
            WorkerCommand::Install {
                request,
                probe,
                dry_run: req_dry,
            } => {
                let use_dry = dry_run || req_dry;
                tracing::info!(dry_run = use_dry, "starting installation request");
                let _lock = if !use_dry && nix::unistd::geteuid().is_root() {
                    match acquire_process_lock() {
                        Some(f) => Some(f),
                        None => {
                            emit_event(
                                &WorkerEvent::Failed {
                                    title: "Installer Already Running".to_string(),
                                    details: format!(
                                        "Another installation process holds {LOCK_PATH}."
                                    ),
                                },
                                &log_handle,
                            );
                            continue;
                        }
                    }
                } else {
                    None
                };

                let sys_probe = probe.unwrap_or_else(|| probe_system(&cfg));
                let log_c = Arc::clone(&log_handle);
                let res = execute_install(
                    &request,
                    &sys_probe,
                    &cfg,
                    Path::new("/mnt/parch-install"),
                    config_dir.as_deref(),
                    use_dry,
                    move |ev| emit_event(&ev, &log_c),
                );
                match res {
                    Ok(()) => emit_event(&WorkerEvent::Finished { ok: true }, &log_handle),
                    Err(err) => {
                        tracing::error!(error = %err, "installation failed");
                        emit_event(
                            &WorkerEvent::Failed {
                                title: "Installation Failed".to_string(),
                                details: format!("{err:#}"),
                            },
                            &log_handle,
                        );
                    }
                }
            }
            WorkerCommand::Quit => {
                emit_event(&WorkerEvent::Bye, &log_handle);
                break;
            }
        }
    }

    Ok(())
}
