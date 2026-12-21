use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use parch_installer_core::model::WorkerEvent;

const SESSION_LOG_PATH: &str = "/tmp/parch-installer.log";

#[derive(Clone, Default)]
pub(super) struct EventSink {
    log_file: Arc<Mutex<Option<File>>>,
}

impl EventSink {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn open_session_log(&self) {
        if let Ok(mut guard) = self.log_file.lock() {
            *guard = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(SESSION_LOG_PATH)
                .ok();
        }
    }

    pub(super) fn close_session_log(&self) {
        if let Ok(mut guard) = self.log_file.lock() {
            *guard = None;
        }
    }

    pub(super) fn emit(&self, ev: &WorkerEvent) {
        if let Ok(json_line) = serde_json::to_string(ev) {
            println!("{json_line}");
            let _ = io::stdout().flush();

            if let Ok(mut guard) = self.log_file.lock() {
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

    pub(super) fn emitter(&self) -> impl Fn(WorkerEvent) + Send + Sync + Clone + 'static {
        let sink = self.clone();
        move |ev| sink.emit(&ev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_session_log_drops_previously_open_handle() {
        let sink = EventSink::new();
        let file = File::open("/dev/null").expect("/dev/null should open");
        *sink.log_file.lock().expect("log mutex should lock") = Some(file);
        sink.close_session_log();
        assert!(sink
            .log_file
            .lock()
            .expect("log mutex should lock")
            .is_none());
    }
}
