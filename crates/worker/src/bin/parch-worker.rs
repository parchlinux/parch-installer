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

fn acquire_process_lock() -> std::result::Result<nix::fcntl::Flock<fs::File>, String> {
    if let Some(parent) = Path::new(LOCK_PATH).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_PATH)
        .map_err(|e| format!("Failed to open lock file {LOCK_PATH}: {e}"))?;
    nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock).map_err(
        |(_f, errno)| {
            if errno == nix::errno::Errno::EWOULDBLOCK || errno == nix::errno::Errno::EAGAIN {
                format!("Another installation process holds {LOCK_PATH}.")
            } else {
                format!("Failed to lock {LOCK_PATH}: {errno}")
            }
        },
    )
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
            "--config-dir" => match args.next() {
                Some(v) if !v.starts_with('-') => config_dir = Some(PathBuf::from(v)),
                _ => {
                    eprintln!("Option '--config-dir' requires a directory argument.");
                    std::process::exit(2);
                }
            },
            "--plan" => match args.next() {
                Some(v) if !v.starts_with('-') => plan_file = Some(PathBuf::from(v)),
                _ => {
                    eprintln!("Option '--plan' requires a file argument.");
                    std::process::exit(2);
                }
            },
            "--probe" => do_probe = true,
            "--scan-migration" => do_scan_migration = true,
            "--probe-refresh-home" => match args.next() {
                Some(v) if !v.starts_with('-') => probe_refresh_home_part = Some(v),
                _ => {
                    eprintln!("Option '--probe-refresh-home' requires a partition path argument.");
                    std::process::exit(2);
                }
            },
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

    let log_handle = Arc::new(Mutex::new(None));

    if let Some(plan_path) = plan_file {
        let _lock = if !dry_run && nix::unistd::geteuid().is_root() {
            match acquire_process_lock() {
                Ok(f) => Some(f),
                Err(details) => {
                    emit_event(
                        &WorkerEvent::Failed {
                            title: "Installer Already Running".to_string(),
                            details,
                        },
                        &log_handle,
                    );
                    std::process::exit(1);
                }
            }
        } else {
            None
        };
        if let Ok(mut guard) = log_handle.lock() {
            *guard = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(SESSION_LOG_PATH)
                .ok();
        }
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
            Err(err) => {
                emit_event(
                    &WorkerEvent::Error {
                        message: format!("IPC stdin read error: {err}"),
                    },
                    &log_handle,
                );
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
                        Ok(f) => Some(f),
                        Err(details) => {
                            emit_event(
                                &WorkerEvent::Failed {
                                    title: "Installer Already Running".to_string(),
                                    details,
                                },
                                &log_handle,
                            );
                            continue;
                        }
                    }
                } else {
                    None
                };
                if let Ok(mut guard) = log_handle.lock() {
                    *guard = OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(SESSION_LOG_PATH)
                        .ok();
                }

                // Always perform a fresh root-level probe on real installs instead of trusting unprivileged IPC data.
                let sys_probe = if use_dry {
                    probe.unwrap_or_else(|| probe_system(&cfg))
                } else {
                    probe_system(&cfg)
                };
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
