use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub const APP_NAME: &str = "Port Menu";
pub const BUNDLE_ID: &str = "build.robin.port-menu";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default background services hidden by stable owner ID (matching Robin's fork).
pub const DEFAULT_HIDDEN_OWNER_IDS: &[&str] = &[
    "app:com.raycast.macos",
    "homebrew:omlx",
    "launchd:com.opencodex.proxy",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PortOwner {
    pub name: String,
    pub id: String,
    pub project_root: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActivePort {
    pub port: u16,
    pub pid: i32,
    pub project_name: String,
    pub branch: String,
    /// Process start time as Unix timestamp in seconds.
    pub start_time_secs: Option<i64>,
    pub owner_id: Option<String>,
}

impl ActivePort {
    pub fn id(&self) -> String {
        format!("{}-{}", self.port, self.pid)
    }

    pub fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    pub fn is_hidden_service(&self, extra_hidden: &[String]) -> bool {
        let Some(ref owner) = self.owner_id else {
            return false;
        };
        DEFAULT_HIDDEN_OWNER_IDS.contains(&owner.as_str())
            || extra_hidden.iter().any(|h| h == owner)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanDiagnostics {
    pub duration_ms: f64,
    pub ports_found: usize,
    pub data_source: String,
    pub timestamp_secs: i64,
}

impl ScanDiagnostics {
    pub fn summary(&self) -> String {
        format!(
            "Scan: {:.1}ms | {} ports | source: {}",
            self.duration_ms, self.ports_found, self.data_source
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefreshInterval {
    Fast = 2,
    Normal = 5,
    Relaxed = 10,
    Slow = 30,
}

impl RefreshInterval {
    pub const ALL: [RefreshInterval; 4] = [
        RefreshInterval::Fast,
        RefreshInterval::Normal,
        RefreshInterval::Relaxed,
        RefreshInterval::Slow,
    ];

    pub fn secs(self) -> u64 {
        self as u64
    }

    pub fn from_secs(secs: u64) -> Self {
        match secs {
            2 => RefreshInterval::Fast,
            5 => RefreshInterval::Normal,
            10 => RefreshInterval::Relaxed,
            30 => RefreshInterval::Slow,
            _ => RefreshInterval::Normal,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RefreshInterval::Fast => "2s (Fast)",
            RefreshInterval::Normal => "5s (Normal)",
            RefreshInterval::Relaxed => "10s (Relaxed)",
            RefreshInterval::Slow => "30s (Slow)",
        }
    }
}

impl Default for RefreshInterval {
    fn default() -> Self {
        RefreshInterval::Normal
    }
}

pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_uptime(start_time_secs: i64, now_secs: i64) -> String {
    let elapsed = (now_secs - start_time_secs).max(0);
    if elapsed < 60 {
        return "<1m".to_string();
    }
    let m = elapsed / 60;
    if m < 60 {
        return format!("{m}m");
    }
    let h = m / 60;
    if h < 24 {
        return format!("{h}h {}m", m % 60);
    }
    format!("{}d {}h", h / 24, h % 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_id() {
        let p = ActivePort {
            port: 3000,
            pid: 123,
            project_name: "test".into(),
            branch: "main".into(),
            start_time_secs: None,
            owner_id: None,
        };
        assert_eq!(p.url(), "http://localhost:3000");
        assert_eq!(p.id(), "3000-123");
    }

    #[test]
    fn uptime_formatting() {
        let now = 1_700_000_000;
        assert_eq!(format_uptime(now - 30, now), "<1m");
        assert_eq!(format_uptime(now - 300, now), "5m");
        assert_eq!(format_uptime(now - 3660, now), "1h 1m");
        assert_eq!(format_uptime(now - 90_000, now), "1d 1h");
    }

    #[test]
    fn refresh_interval_order() {
        let vals: Vec<u64> = RefreshInterval::ALL.iter().map(|i| i.secs()).collect();
        assert_eq!(vals, vec![2, 5, 10, 30]);
        assert_eq!(RefreshInterval::default(), RefreshInterval::Normal);
    }
}
