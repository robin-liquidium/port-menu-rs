use crate::model::{ActivePort, ScanDiagnostics};
use serde::{Deserialize, Serialize};

/// Display metadata for a user-hidden server (permanent or timed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenItemInfo {
    pub owner_id: String,
    pub label: String,
    /// `None` means hidden forever; `Some(ts)` means hidden until this Unix timestamp (seconds).
    pub until_unix_secs: Option<i64>,
}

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
        #[serde(default)]
        hidden_items: Vec<HiddenItemInfo>,
    },
    Shutdown,
}

/// Messages sent from the native AppKit UI back to the watcher over stdout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToWatcher {
    Kill {
        pid: i32,
        port: u16,
    },
    KillAll,
    Hide {
        owner_id: String,
        label: String,
        /// `None` = forever; `Some(secs)` = hide for this many seconds from now.
        duration_secs: Option<u64>,
    },
    Unhide {
        owner_id: String,
    },
    UnhideAll,
    Refresh,
    SetRefreshInterval {
        secs: u64,
    },
    SetLaunchAtLogin {
        enabled: bool,
    },
    Quit,
}
