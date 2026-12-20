use crate::config::UserConfig;
use crate::darwin::{
    KernelScratch, ProcSummary, current_uid, executable_path, process_cwd, send_sigterm,
};
use crate::git::BranchCache;
use crate::identity::{
    Application, LaunchPlistCache, LaunchService, ProcessCommand, enclosing_application,
    find_ancestor_service, resolve_owner, should_keep_fallback_process,
};
use crate::model::{ActivePort, PortOwner, ScanDiagnostics, unix_now_secs};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PidKey {
    pid: i32,
    start_sec: i64,
    start_usec: i32,
}

struct CachedOwner {
    owner: PortOwner,
    keep_fallback: bool,
    resolved_at: Instant,
}

const OWNER_CACHE_TTL: Duration = Duration::from_secs(60);
const LAUNCHCTL_TIMEOUT: Duration = Duration::from_secs(5);

pub struct PortScanner {
    my_uid: u32,
    scratch: KernelScratch,
    branch_cache: BranchCache,
    plist_cache: LaunchPlistCache,
    plist_dirs: Vec<PathBuf>,
    /// Resolved owner per live `(pid, start_sec, start_usec)` so unchanged processes
    /// require ZERO `proc_pidpath`, `KERN_PROCARGS2`, `Info.plist`, or `launchctl` calls!
    owner_cache: HashMap<PidKey, CachedOwner>,
    /// Cached running `.app` bundles keyed by `(pid, start_sec, start_usec)` of app main procs.
    app_cache: HashMap<PidKey, Option<Application>>,
    /// Last `launchctl list` service map; refreshed ONLY on cache miss for a new listening PID.
    cached_services: HashMap<i32, LaunchService>,
}

impl PortScanner {
    pub fn new() -> Self {
        Self {
            my_uid: current_uid(),
            scratch: KernelScratch::default(),
            branch_cache: BranchCache::default(),
            plist_cache: LaunchPlistCache::default(),
            plist_dirs: LaunchPlistCache::default_directories(),
            owner_cache: HashMap::new(),
            app_cache: HashMap::new(),
            cached_services: HashMap::new(),
        }
    }

    pub fn scan(&mut self) -> Result<(Vec<ActivePort>, ScanDiagnostics), String> {
        let start = Instant::now();
        // Fast path: only list current user's processes (~3x smaller than KERN_PROC_ALL).
        let procs = self.scratch.list_user_processes(self.my_uid)?;
        let listening = self.scratch.find_listening_ports(&procs, self.my_uid);

        if listening.is_empty() {
            self.owner_cache.clear();
            self.branch_cache.prune(&HashSet::new());
            let diag = ScanDiagnostics {
                duration_ms: start.elapsed().as_secs_f64() * 1000.0,
                ports_found: 0,
                data_source: "libproc".to_string(),
                timestamp_secs: unix_now_secs(),
            };
            return Ok((Vec::new(), diag));
        }

        // Index user process summaries by PID for O(1) lookup.
        let mut proc_by_pid: HashMap<i32, &ProcSummary> = HashMap::with_capacity(procs.len());
        for p in &procs {
            proc_by_pid.insert(p.pid, p);
        }

        // Identify which listening PIDs are cache misses (or TTL-expired).
        let now = Instant::now();
        let mut active_pid_keys = HashSet::with_capacity(listening.len());
        let mut misses: Vec<(&ProcSummary, &str)> = Vec::new();
        for sock in &listening {
            let Some(&proc) = proc_by_pid.get(&sock.pid) else {
                continue;
            };
            let key = PidKey {
                pid: proc.pid,
                start_sec: proc.start_sec,
                start_usec: proc.start_usec,
            };
            let is_fresh = self
                .owner_cache
                .get(&key)
                .is_some_and(|c| now.saturating_duration_since(c.resolved_at) < OWNER_CACHE_TTL);
            if active_pid_keys.insert(key) && !is_fresh {
                misses.push((proc, &sock.process_name));
            }
        }

        // Prune stale owner cache entries for exited processes.
        self.owner_cache.retain(|k, _| active_pid_keys.contains(k));

        // Only gather running apps / launchctl / argv / cwd when there's an uncached listening PID!
        let had_misses = !misses.is_empty();
        let mut uncached_owners: HashMap<PidKey, CachedOwner> = HashMap::new();
        if had_misses {
            let mut miss_details = Vec::with_capacity(misses.len());
            let mut needs_running_apps = false;
            for (proc, proc_name) in misses {
                let exe = executable_path(proc.pid);
                let args = self.scratch.process_arguments(proc.pid);
                let cwd = process_cwd(proc.pid);
                if !needs_running_apps {
                    let check = |s: &str| {
                        s.contains(".app/") || s.contains("/Library/Application Support/")
                    };
                    if exe.as_deref().is_some_and(check) || args.iter().any(|a| check(a)) {
                        needs_running_apps = true;
                    }
                }
                miss_details.push((proc, proc_name, exe, args, cwd));
            }

            let applications = if needs_running_apps {
                self.collect_running_applications(&procs)
            } else {
                Vec::new()
            };

            // Only snapshot KERN_PROC_ALL on a cache miss so ancestor ppid chains reach launchd.
            let all_procs = self.scratch.list_processes().unwrap_or_default();
            let commands: HashMap<i32, ProcessCommand> = if all_procs.is_empty() {
                procs
                    .iter()
                    .map(|p| {
                        (
                            p.pid,
                            ProcessCommand {
                                parent_pid: p.ppid,
                                title: p.comm_str().to_string(),
                            },
                        )
                    })
                    .collect()
            } else {
                all_procs
                    .iter()
                    .map(|p| {
                        (
                            p.pid,
                            ProcessCommand {
                                parent_pid: p.ppid,
                                title: p.comm_str().to_string(),
                            },
                        )
                    })
                    .collect()
            };

            // Refresh launchctl services with a 5s timeout (only on cache miss).
            // If launchctl fails or times out, do NOT poison owner_cache so the next scan retries.
            let services_ok = self.refresh_launch_services();

            for (proc, proc_name, exe, args, cwd) in miss_details {
                let key = PidKey {
                    pid: proc.pid,
                    start_sec: proc.start_sec,
                    start_usec: proc.start_usec,
                };
                let svc = find_ancestor_service(proc.pid, &commands, &self.cached_services);
                // Prefer argv[0] as process title (captures custom `process.title` like `ps comm`).
                let title = args.first().map(String::as_str).or(Some(proc.comm_str()));
                let owner = resolve_owner(
                    proc_name,
                    title,
                    exe.as_deref(),
                    &args,
                    cwd.as_deref(),
                    &applications,
                    svc,
                );
                let keep_fallback = should_keep_fallback_process(proc_name, cwd.as_deref());
                let entry = CachedOwner {
                    owner,
                    keep_fallback,
                    resolved_at: now,
                };
                if services_ok {
                    self.owner_cache.insert(key, entry);
                } else {
                    uncached_owners.insert(key, entry);
                }
            }
        }

        // Resolve git branches (via mtime-cached `.git/HEAD` reads — zero `git` forks!).
        let mut active_roots = HashSet::new();
        let mut branches: HashMap<String, String> = HashMap::new();
        for cached in self.owner_cache.values().chain(uncached_owners.values()) {
            if let Some(ref root) = cached.owner.project_root {
                let root_path = PathBuf::from(root);
                if active_roots.insert(root_path.clone()) {
                    let branch = self.branch_cache.branch_for(&root_path);
                    branches.insert(root.clone(), branch);
                }
            }
        }
        self.branch_cache.prune(&active_roots);

        let mut ports = Vec::with_capacity(listening.len());
        for sock in &listening {
            let Some(&proc) = proc_by_pid.get(&sock.pid) else {
                continue;
            };
            let key = PidKey {
                pid: proc.pid,
                start_sec: proc.start_sec,
                start_usec: proc.start_usec,
            };
            let Some(cached) = self.owner_cache.get(&key).or_else(|| uncached_owners.get(&key)) else {
                continue;
            };
            let is_service = cached.owner.id.starts_with("launchd:")
                || cached.owner.id.starts_with("homebrew:");
            if cached.owner.project_root.is_none() && !is_service && !cached.keep_fallback {
                continue;
            }
            let branch = cached
                .owner
                .project_root
                .as_ref()
                .and_then(|r| branches.get(r))
                .cloned()
                .unwrap_or_default();

            ports.push(ActivePort {
                port: sock.port,
                pid: sock.pid,
                project_name: cached.owner.name.clone(),
                branch,
                start_time_secs: if proc.start_sec > 0 {
                    Some(proc.start_sec)
                } else {
                    None
                },
                owner_id: Some(cached.owner.id.clone()),
            });
        }

        if had_misses {
            // Reclaim temporary buffers & plist cache right after a cold miss so no
            // fragmented small-magazine pages stay pinned while idle.
            self.scratch.release_buffers();
            self.app_cache.clear();
            self.app_cache.shrink_to_fit();
            self.cached_services.clear();
            self.cached_services.shrink_to_fit();
            self.plist_cache = LaunchPlistCache::default();
        }

        let diag = ScanDiagnostics {
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
            ports_found: ports.len(),
            data_source: "libproc".to_string(),
            timestamp_secs: unix_now_secs(),
        };
        Ok((ports, diag))
    }

    /// Discover running `.app` bundles without linking AppKit (`NSWorkspace`),
    /// using cached `proc_pidpath` + `Info.plist` for user processes.
    fn collect_running_applications(&mut self, procs: &[ProcSummary]) -> Vec<Application> {
        let mut live_keys = HashSet::new();
        let mut apps_by_path: HashMap<String, Application> = HashMap::new();

        for proc in procs {
            if proc.uid != self.my_uid {
                continue;
            }
            let key = PidKey {
                pid: proc.pid,
                start_sec: proc.start_sec,
                start_usec: proc.start_usec,
            };
            live_keys.insert(key);

            let entry = self.app_cache.entry(key).or_insert_with(|| {
                let exe = executable_path(proc.pid)?;
                if !exe.contains(".app/") {
                    return None;
                }
                enclosing_application(&exe)
            });

            if let Some(app) = entry {
                apps_by_path
                    .entry(app.path.clone())
                    .or_insert_with(|| app.clone());
            }
        }

        self.app_cache.retain(|k, _| live_keys.contains(k));
        apps_by_path.into_values().collect()
    }

    fn refresh_launch_services(&mut self) -> bool {
        let Some(text) = run_command_with_timeout("/bin/launchctl", &["list"], LAUNCHCTL_TIMEOUT)
        else {
            self.cached_services.clear();
            return false;
        };
        self.cached_services = self
            .plist_cache
            .services_for_launchctl(&text, &self.plist_dirs);
        true
    }
}

fn run_command_with_timeout(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::Stdio;

    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Set stdout non-blocking so we can drain it concurrently with the timeout via poll(2).
    let fd = stdout.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }

    let deadline = Instant::now() + timeout;
    let mut out = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut eof = false;

    while !eof {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, remaining.as_millis().min(200) as libc::c_int) };
        if rc > 0 {
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => out.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }
            }
        }
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };

    if status.success() {
        Some(String::from_utf8_lossy(&out).into_owned())
    } else {
        None
    }
}

impl Default for PortScanner {
    fn default() -> Self {
        Self::new()
    }
}

/// Stateful port tracker handling recently-killed suppression, hidden services,
/// and diagnostics snapshots.
pub struct PortTracker {
    pub entries: Vec<ActivePort>,
    pub last_error: Option<String>,
    pub last_diagnostics: Option<ScanDiagnostics>,
    pub config: UserConfig,
    recently_killed: HashMap<u16, Instant>,
}

impl PortTracker {
    const KILL_GRACE: Duration = Duration::from_secs(8);

    pub fn new(config: UserConfig) -> Self {
        Self {
            entries: Vec::new(),
            last_error: None,
            last_diagnostics: None,
            config,
            recently_killed: HashMap::new(),
        }
    }

    /// Apply a raw scan result, returning `true` if visible state changed.
    pub fn apply_scan(&mut self, result: Result<(Vec<ActivePort>, ScanDiagnostics), String>) -> bool {
        self.apply_scan_at(result, unix_now_secs())
    }

    pub fn apply_scan_at(
        &mut self,
        result: Result<(Vec<ActivePort>, ScanDiagnostics), String>,
        now_secs: i64,
    ) -> bool {
        self.prune_recently_killed();
        let pruned_hides = self.config.prune_expired_hides(now_secs);
        match result {
            Ok((ports, diag)) => {
                let prev_err = self.last_error.take();
                self.last_diagnostics = Some(diag);
                let filtered: Vec<ActivePort> = ports
                    .into_iter()
                    .filter(|p| {
                        !p.is_hidden_service(&self.config.hidden_owner_ids)
                            && !self.config.is_owner_hidden(&p.hide_key(), now_secs)
                            && !self.recently_killed.contains_key(&p.port)
                    })
                    .collect();
                let changed = filtered != self.entries || prev_err.is_some() || pruned_hides;
                self.entries = filtered;
                changed
            }
            Err(err) => {
                let changed = self.last_error.as_deref() != Some(err.as_str()) || pruned_hides;
                self.last_error = Some(err);
                changed
            }
        }
    }

    pub fn hide_owner(
        &mut self,
        owner_id: &str,
        label: &str,
        duration_secs: Option<u64>,
    ) -> bool {
        let now_secs = unix_now_secs();
        let until = duration_secs.map(|d| now_secs.saturating_add(d.min(i64::MAX as u64) as i64));
        if self
            .config
            .persist_hide_owner(owner_id, label, until, now_secs)
            .is_err()
        {
            // Even if disk write fails (e.g. corrupt manual config.json), hide in memory for this session.
            match until {
                None => {
                    if !self.config.hidden_owner_ids.iter().any(|h| h == owner_id) {
                        self.config.hidden_owner_ids.push(owner_id.to_string());
                    }
                }
                Some(ts) => {
                    self.config.hidden_until.retain(|h| h.owner_id != owner_id);
                    self.config.hidden_until.push(crate::config::TimedHiddenOwner {
                        owner_id: owner_id.to_string(),
                        label: (!label.trim().is_empty()).then(|| label.to_string()),
                        until_unix_secs: ts,
                    });
                }
            }
        }
        self.entries.retain(|e| e.hide_key() != owner_id);
        true
    }

    pub fn unhide_owner(&mut self, owner_id: &str) -> bool {
        let now_secs = unix_now_secs();
        let _ = self.config.persist_unhide_owner(owner_id, now_secs);
        true
    }

    pub fn unhide_all(&mut self) -> bool {
        let _ = self.config.persist_unhide_all();
        true
    }

    pub fn kill_port(&mut self, pid: i32, port: u16) -> bool {
        send_sigterm(pid);
        self.recently_killed.insert(port, Instant::now());
        let before = self.entries.len();
        self.entries.retain(|e| e.port != port);
        self.entries.len() != before
    }

    pub fn kill_all(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let now = Instant::now();
        for entry in &self.entries {
            send_sigterm(entry.pid);
            self.recently_killed.insert(entry.port, now);
        }
        self.entries.clear();
        true
    }

    fn prune_recently_killed(&mut self) {
        let now = Instant::now();
        self.recently_killed
            .retain(|_, killed_at| now.saturating_duration_since(*killed_at) < Self::KILL_GRACE);
    }

    pub fn diagnostics_snapshot(&self) -> String {
        let mut killed: Vec<u16> = self.recently_killed.keys().copied().collect();
        killed.sort_unstable();
        let killed_str = killed
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let entries_str = self
            .entries
            .iter()
            .map(|e| format!(":{} ({})", e.port, e.project_name))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "=== Port Menu Diagnostics ===\n\
             Version: {}\n\
             Ports found: {}\n\
             Last error: {}\n\
             Refresh interval: {}s\n\
             Last scan: {}\n\
             Recently killed: {}\n\
             Entries: {}\n\
             ============================",
            crate::model::APP_VERSION,
            self.entries.len(),
            self.last_error.as_deref().unwrap_or("none"),
            self.config.refresh_interval().secs(),
            self.last_diagnostics
                .as_ref()
                .map(ScanDiagnostics::summary)
                .unwrap_or_else(|| "none".to_string()),
            killed_str,
            entries_str,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_port(port: u16, pid: i32, name: &str, owner: Option<&str>) -> ActivePort {
        ActivePort {
            port,
            pid,
            project_name: name.into(),
            branch: String::new(),
            start_time_secs: None,
            owner_id: owner.map(str::to_string),
        }
    }

    #[test]
    fn hides_default_background_services_only_by_owner_id() {
        let mut tracker = PortTracker::new(UserConfig::default());
        let ports = vec![
            mk_port(8000, 1, "oMLX", Some("homebrew:omlx")),
            mk_port(7265, 2, "Raycast", Some("app:com.raycast.macos")),
            mk_port(10100, 8, "com.opencodex.proxy", Some("launchd:com.opencodex.proxy")),
            mk_port(3000, 3, "website", None),
            mk_port(3001, 4, "homebrew", None),
            mk_port(3002, 5, "Raycast", None),
            mk_port(3003, 6, "oMLX", None),
            mk_port(3004, 7, "node", None),
            mk_port(3005, 9, "com.opencodex.proxy", None),
        ];
        let diag = ScanDiagnostics {
            duration_ms: 0.5,
            ports_found: ports.len(),
            data_source: "fake".into(),
            timestamp_secs: 0,
        };
        tracker.apply_scan(Ok((ports, diag)));
        let visible: Vec<u16> = tracker.entries.iter().map(|e| e.port).collect();
        assert_eq!(visible, vec![3000, 3001, 3002, 3003, 3004, 3005]);
    }

    #[test]
    fn command_timeout_aborts_hanging_child() {
        let start = Instant::now();
        let res = run_command_with_timeout("/bin/sleep", &["5"], Duration::from_millis(120));
        assert!(res.is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn recently_killed_suppresses_reappearance() {
        let mut tracker = PortTracker::new(UserConfig::default());
        let diag = ScanDiagnostics {
            duration_ms: 0.3,
            ports_found: 1,
            data_source: "fake".into(),
            timestamp_secs: 0,
        };
        tracker.apply_scan(Ok((vec![mk_port(3000, 999_999, "web", None)], diag.clone())));
        assert_eq!(tracker.entries.len(), 1);
        tracker.kill_port(999_999, 3000);
        assert!(tracker.entries.is_empty());
        tracker.apply_scan(Ok((vec![mk_port(3000, 999_999, "web", None)], diag)));
        assert!(tracker.entries.is_empty());
    }

    #[test]
    fn timed_hide_filters_until_expiry_then_reappears() {
        let now = 1_700_000_000;
        let mut cfg = UserConfig::default();
        cfg.hidden_until.push(crate::config::TimedHiddenOwner {
            owner_id: "launchd:com.robin.syncthing-rs".into(),
            label: Some("syncthing-rs".into()),
            until_unix_secs: now + 3600,
        });
        let mut tracker = PortTracker::new(cfg);
        let ports = vec![
            mk_port(22000, 10, "syncthing-rs", Some("launchd:com.robin.syncthing-rs")),
            mk_port(3000, 11, "web", Some("project:/tmp/web")),
        ];
        let diag = ScanDiagnostics {
            duration_ms: 0.2,
            ports_found: 2,
            data_source: "fake".into(),
            timestamp_secs: now,
        };

        tracker.apply_scan_at(Ok((ports.clone(), diag.clone())), now + 1800);
        assert_eq!(tracker.entries.len(), 1);
        assert_eq!(tracker.entries[0].port, 3000);

        // Once expired, syncthing-rs reappears and expired timed entry is pruned.
        tracker.apply_scan_at(Ok((ports, diag)), now + 3600);
        assert_eq!(tracker.entries.len(), 2);
        assert!(tracker.config.hidden_until.is_empty());
    }
}
