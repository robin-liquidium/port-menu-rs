use crate::model::{ActivePort, ScanDiagnostics};
use serde::{Deserialize, Serialize};

/// Messages sent from the headless watcher to the native AppKit UI over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WatcherToUi {
    State {
        entries: Vec<ActivePort>,
        last_error: Option<String>,
        diagnostics: Option<ScanDiagnostics>,
        refresh_interval_secs: u64,
        launch_at_login: bool,
        diagnostics_text: String,
    },
    Shutdown,
}

/// Messages sent from the native AppKit UI back to the watcher over stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToWatcher {
    Kill { pid: i32, port: u16 },
    KillAll,
    Refresh,
    SetRefreshInterval { secs: u64 },
    SetLaunchAtLogin { enabled: bool },
    Quit,
}
