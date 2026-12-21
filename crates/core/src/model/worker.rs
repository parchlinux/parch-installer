use serde::{Deserialize, Serialize};

use super::migration::MigrationCandidate;
use super::probe::SystemProbe;
use super::request::InstallRequest;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEvent {
    Probe {
        data: SystemProbe,
    },
    Migration {
        candidates: Vec<MigrationCandidate>,
    },
    Phase {
        step_index: usize,
        title: String,
        progress: f64,
    },
    Log {
        line: String,
    },
    Finished {
        ok: bool,
    },
    Failed {
        title: String,
        details: String,
    },
    Error {
        message: String,
    },
    Bye,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
// Command payloads are transient; keeping the request inline avoids a separate heap allocation.
#[allow(clippy::large_enum_variant)]
pub enum WorkerCommand {
    Probe,
    ScanMigration,
    Install {
        request: InstallRequest,
        #[serde(default)]
        probe: Option<SystemProbe>,
        #[serde(default)]
        dry_run: bool,
    },
    Quit,
}
