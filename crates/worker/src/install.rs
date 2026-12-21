use std::fs::{self, File, OpenOptions};
use std::path::Path;

use eyre::{Context, Result};
use nix::fcntl::{Flock, FlockArg};

use parch_installer_core::model::{InstallRequest, SystemProbe, WorkerEvent};

use super::events::EventSink;

const LOCK_PATH: &str = "/var/lock/parch-installer.lock";

pub(super) enum ProbeSource {
    Fresh,
    ProvidedIfDry(Option<SystemProbe>),
}

pub(super) enum InstallOutcome {
    Completed,
    Failed,
}

fn acquire_process_lock() -> std::result::Result<Flock<File>, String> {
    if let Some(parent) = Path::new(LOCK_PATH).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(LOCK_PATH)
        .map_err(|e| format!("Failed to open lock file {LOCK_PATH}: {e}"))?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_f, errno)| {
        if errno == nix::errno::Errno::EWOULDBLOCK || errno == nix::errno::Errno::EAGAIN {
            format!("Another installation process holds {LOCK_PATH}.")
        } else {
            format!("Failed to lock {LOCK_PATH}: {errno}")
        }
    })
}

pub(super) fn load_request(path: &Path, dry_run: bool) -> Result<InstallRequest> {
    tracing::info!(plan = %path.display(), dry_run, "starting install from plan file");
    let raw =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    let request: InstallRequest = serde_json::from_str(&raw)?;
    Ok(request)
}

fn resolve_probe<Q>(dry_run: bool, probe_source: ProbeSource, probe_system: &Q) -> SystemProbe
where
    Q: Fn(bool) -> SystemProbe,
{
    match probe_source {
        ProbeSource::ProvidedIfDry(Some(probe)) if dry_run => probe,
        _ if dry_run => probe_system(true),
        _ => probe_system(false),
    }
}

pub(super) fn run_install<P, Q, X>(
    log: &EventSink,
    dry_run: bool,
    probe_source: ProbeSource,
    prepare_request: P,
    probe_system: &Q,
    execute: &X,
) -> Result<InstallOutcome>
where
    P: FnOnce() -> Result<InstallRequest>,
    Q: Fn(bool) -> SystemProbe,
    X: Fn(&InstallRequest, &SystemProbe, bool, &EventSink) -> Result<()>,
{
    let _lock = if !dry_run && nix::unistd::geteuid().is_root() {
        match acquire_process_lock() {
            Ok(f) => Some(f),
            Err(details) => {
                log.emit(&WorkerEvent::Failed {
                    title: "Installer Already Running".to_string(),
                    details,
                });
                return Ok(InstallOutcome::Failed);
            }
        }
    } else {
        None
    };

    if dry_run {
        log.close_session_log();
    } else {
        log.open_session_log();
    }

    let request = prepare_request()?;
    // Real installs always probe again at root level instead of trusting unprivileged IPC data.
    let sys_probe = resolve_probe(dry_run, probe_source, probe_system);

    match execute(&request, &sys_probe, dry_run, log) {
        Ok(()) => {
            log.emit(&WorkerEvent::Finished { ok: true });
            Ok(InstallOutcome::Completed)
        }
        Err(err) => {
            tracing::error!(error = %err, "installation failed");
            log.emit(&WorkerEvent::Failed {
                title: "Installation Failed".to_string(),
                details: format!("{err:#}"),
            });
            Ok(InstallOutcome::Failed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn marker_probe(marker: bool) -> SystemProbe {
        SystemProbe {
            internet_connected: marker,
            ..Default::default()
        }
    }

    #[test]
    fn dry_run_uses_read_only_probe_when_ipc_probe_is_missing() {
        let calls = RefCell::new(Vec::new());
        let probe_system = |read_only: bool| {
            calls.borrow_mut().push(read_only);
            marker_probe(read_only)
        };
        let probe = resolve_probe(true, ProbeSource::ProvidedIfDry(None), &probe_system);
        assert_eq!(&*calls.borrow(), &[true]);
        assert!(probe.internet_connected);
    }

    #[test]
    fn dry_run_plan_uses_read_only_probe() {
        let calls = RefCell::new(Vec::new());
        let probe_system = |read_only: bool| {
            calls.borrow_mut().push(read_only);
            marker_probe(read_only)
        };
        let probe = resolve_probe(true, ProbeSource::Fresh, &probe_system);
        assert_eq!(&*calls.borrow(), &[true]);
        assert!(probe.internet_connected);
    }

    #[test]
    fn dry_run_uses_supplied_probe_without_probing() {
        let called = Cell::new(false);
        let probe_system = |_read_only: bool| {
            called.set(true);
            marker_probe(false)
        };
        let probe = resolve_probe(
            true,
            ProbeSource::ProvidedIfDry(Some(marker_probe(true))),
            &probe_system,
        );
        assert!(!called.get());
        assert!(probe.internet_connected);
    }

    #[test]
    fn real_install_uses_fresh_probe_even_when_ipc_probe_is_supplied() {
        let calls = RefCell::new(Vec::new());
        let probe_system = |read_only: bool| {
            calls.borrow_mut().push(read_only);
            marker_probe(true)
        };
        let probe = resolve_probe(
            false,
            ProbeSource::ProvidedIfDry(Some(marker_probe(false))),
            &probe_system,
        );
        assert_eq!(&*calls.borrow(), &[false]);
        assert!(probe.internet_connected);
    }
}
