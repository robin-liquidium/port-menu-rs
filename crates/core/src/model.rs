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

    /// Stable identifier used when hiding this server from the menu bar.
    pub fn hide_key(&self) -> String {
        self.owner_id
            .clone()
            .unwrap_or_else(|| format!("port:{}", self.port))
    }

    pub fn is_hidden_service(&self, extra_hidden: &[String]) -> bool {
        if let Some(ref owner) = self.owner_id
            && DEFAULT_HIDDEN_OWNER_IDS.contains(&owner.as_str())
        {
            return true;
        }
        let key = self.hide_key();
        extra_hidden.iter().any(|h| h == &key)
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

pub fn format_remaining(until_unix_secs: i64, now_secs: i64) -> String {
    let rem = (until_unix_secs - now_secs).max(0);
    if rem < 60 {
        return "<1m left".to_string();
    }
    let m = (rem + 59) / 60;
    if m < 60 {
        return format!("{m}m left");
    }
    let h = m / 60;
    if h < 24 {
        let mins = m % 60;
        if mins == 0 {
            return format!("{h}h left");
        }
        return format!("{h}h {mins}m left");
    }
    let d = h / 24;
    let hrs = h % 24;
    if hrs == 0 {
        format!("{d}d left")
    } else {
        format!("{d}d {hrs}h left")
    }
}

/// Parse a user-entered duration in hours (accepting `.` or `,` decimals) into seconds.
/// Returns `None` for invalid, non-positive, or unreasonably large (>10 years) inputs.
pub fn parse_hide_hours(raw: &str) -> Option<u64> {
    const MAX_HOURS: f64 = 87_600.0; // 10 years
    let normalized = raw.trim().replace(',', ".");
    if normalized.is_empty() {
        return None;
    }
    let hours: f64 = normalized.parse().ok()?;
    if !hours.is_finite() || hours <= 0.0 || hours > MAX_HOURS {
        return None;
    }
    let secs = (hours * 3600.0).round() as u64;
    Some(secs.max(60))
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

    #[test]
    fn parse_hide_hours_handles_valid_and_invalid_inputs() {
        assert_eq!(parse_hide_hours("1"), Some(3600));
        assert_eq!(parse_hide_hours(" 24 "), Some(86_400));
        assert_eq!(parse_hide_hours("0.5"), Some(1800));
        assert_eq!(parse_hide_hours("1,5"), Some(5400));
        assert_eq!(parse_hide_hours("0.01"), Some(60));
        assert_eq!(parse_hide_hours(""), None);
        assert_eq!(parse_hide_hours("0"), None);
        assert_eq!(parse_hide_hours("-2"), None);
        assert_eq!(parse_hide_hours("abc"), None);
        assert_eq!(parse_hide_hours("NaN"), None);
        assert_eq!(parse_hide_hours("999999"), None);
    }

    #[test]
    fn remaining_time_formatting() {
        let now = 1_700_000_000;
        assert_eq!(format_remaining(now + 30, now), "<1m left");
        assert_eq!(format_remaining(now + 600, now), "10m left");
        assert_eq!(format_remaining(now + 7200, now), "2h left");
        assert_eq!(format_remaining(now + 5400, now), "1h 30m left");
        assert_eq!(format_remaining(now + 86_400, now), "1d left");
        assert_eq!(format_remaining(now + 90_000, now), "1d 1h left");
    }
}
