use port_menu_core::config::{UserConfig, is_launch_at_login_enabled, set_launch_at_login};
use port_menu_core::darwin::{
    acquire_instance_lock, cumulative_sleep_ticks, release_unused_heap,
};
use port_menu_core::ipc::{UiToWatcher, WatcherToUi};
use port_menu_core::model::{RefreshInterval, unix_now_secs};
use port_menu_core::scanner::{PortScanner, PortTracker};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

static SIGNAL_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    let fd = SIGNAL_PIPE_WRITE.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = [1u8];
        unsafe {
            libc::write(fd, byte.as_ptr().cast(), 1);
        }
    }
}

fn setup_signal_pipe() -> io::Result<RawFd> {
    let mut fds = [-1 as libc::c_int; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            let cloexec = libc::fcntl(fd, libc::F_GETFD);
            libc::fcntl(fd, libc::F_SETFD, cloexec | libc::FD_CLOEXEC);
        }
    }
    SIGNAL_PIPE_WRITE.store(fds[1], Ordering::Relaxed);
    unsafe {
        libc::signal(libc::SIGINT, handle_shutdown_signal as *const () as usize);
        libc::signal(libc::SIGTERM, handle_shutdown_signal as *const () as usize);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    Ok(fds[0])
}

struct UiHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    read_buf: Vec<u8>,
}

impl UiHandle {
    fn spawn(ui_bin: &PathBuf) -> io::Result<Self> {
        let mut child = Command::new(ui_bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?;
        // Set stdout non-blocking for single-threaded poll loop.
        unsafe {
            let fd = stdout.as_raw_fd();
            let flags = libc::fcntl(fd, libc::F_GETFL);
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        Ok(Self {
            child,
            stdin,
            stdout,
            read_buf: Vec::with_capacity(512),
        })
    }

    fn send(&mut self, msg: &WatcherToUi) -> bool {
        let Ok(mut line) = serde_json::to_string(msg) else {
            return false;
        };
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).is_ok() && self.stdin.flush().is_ok()
    }

    fn drain_messages(&mut self) -> (Vec<UiToWatcher>, bool) {
        let mut msgs = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut eof = false;
        loop {
            match self.stdout.read(&mut chunk) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => self.read_buf.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    eof = true;
                    break;
                }
            }
        }
        while let Some(pos) = self.read_buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.read_buf.drain(..=pos).collect();
            if let Ok(cmd) = serde_json::from_slice::<UiToWatcher>(&line) {
                msgs.push(cmd);
            }
        }
        (msgs, eof)
    }

    fn shutdown(mut self) {
        let _ = self.send(&WatcherToUi::Shutdown);
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

fn ui_binary_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("port-menu"));
    exe.parent()
        .map(|dir| dir.join("port-menu-ui"))
        .unwrap_or_else(|| PathBuf::from("port-menu-ui"))
}

fn build_state_msg(tracker: &PortTracker) -> WatcherToUi {
    let now_secs = unix_now_secs();
    WatcherToUi::State {
        entries: tracker.entries.clone(),
        last_error: tracker.last_error.clone(),
        diagnostics: tracker.last_diagnostics.clone(),
        refresh_interval_secs: tracker.config.refresh_interval().secs(),
        launch_at_login: is_launch_at_login_enabled(),
        diagnostics_text: tracker.diagnostics_snapshot(),
        hidden_items: tracker.config.active_hidden_items(now_secs),
    }
}

fn run_once(json: bool) {
    let config = UserConfig::load();
    let mut scanner = PortScanner::new();
    let mut tracker = PortTracker::new(config);
    let res = scanner.scan();
    tracker.apply_scan(res);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&tracker.entries).unwrap_or_else(|_| "[]".into())
        );
    } else {
        println!("{}", tracker.diagnostics_snapshot());
        for entry in &tracker.entries {
            let branch = if entry.branch.is_empty() {
                String::new()
            } else {
                format!(" [{}]", entry.branch)
            };
            println!(
                "  :{:<5}  {:<28}  pid={:<6}  owner={}{}",
                entry.port,
                entry.project_name,
                entry.pid,
                entry.owner_id.as_deref().unwrap_or("-"),
                branch
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--once" || a == "--scan") {
        let json = args.iter().any(|a| a == "--json");
        run_once(json);
        return;
    }
    if args.iter().any(|a| a == "--bench") {
        let mut scanner = PortScanner::new();
        let cold = scanner.scan().map(|(_, d)| d.duration_ms).unwrap_or(-1.0);
        let iters = 50;
        let t0 = Instant::now();
        for _ in 0..iters {
            let _ = scanner.scan();
        }
        let avg_ms = (t0.elapsed().as_secs_f64() * 1000.0) / (iters as f64);
        println!("cold_scan_ms={cold:.2} warm_avg_ms={avg_ms:.2} ({iters} iters)");
        return;
    }

    let _lock = match acquire_instance_lock() {
        Some(f) => f,
        None => return,
    };

    let sig_fd = match setup_signal_pipe() {
        Ok(fd) => fd,
        Err(_) => return,
    };

    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/Applications/Port Menu.app/Contents/MacOS/port-menu"));
    let ui_bin = ui_binary_path();

    let mut scanner = PortScanner::new();
    let mut tracker = PortTracker::new(UserConfig::load());
    let mut ui: Option<UiHandle> = None;
    let mut last_sleep_ticks = cumulative_sleep_ticks();
    let mut next_scan = Instant::now();
    let mut force_ui_sync = false;

    loop {
        let now = Instant::now();
        if now >= next_scan {
            let sleep_ticks = cumulative_sleep_ticks();
            if sleep_ticks > last_sleep_ticks {
                last_sleep_ticks = sleep_ticks;
                // Brief settle delay after macOS wakes from sleep.
                next_scan = Instant::now() + Duration::from_millis(1500);
            } else {
                let timed_before = tracker.config.hidden_until.len();
                let scan_res = scanner.scan();
                let changed = tracker.apply_scan(scan_res);
                if tracker.config.hidden_until.len() < timed_before {
                    let _ = tracker.config.persist_pruned_hides(unix_now_secs());
                }
                // Match Robin's fork: hide menu bar item whenever filtered entries are empty.
                let should_show_ui = !tracker.entries.is_empty();

                if should_show_ui {
                    if ui.is_none() && ui_bin.exists() {
                        if let Ok(mut handle) = UiHandle::spawn(&ui_bin) {
                            let _ = handle.send(&build_state_msg(&tracker));
                            ui = Some(handle);
                            force_ui_sync = false;
                        }
                    } else if (changed || force_ui_sync)
                        && let Some(ref mut handle) = ui
                    {
                        if !handle.send(&build_state_msg(&tracker)) {
                            if let Some(dead) = ui.take() {
                                dead.shutdown();
                            }
                        } else {
                            force_ui_sync = false;
                        }
                    }
                } else if let Some(handle) = ui.take() {
                    handle.shutdown();
                }

                // Release freed scan temporaries back to XNU once all locals are dropped.
                release_unused_heap();

                let interval = Duration::from_secs(tracker.config.refresh_interval().secs());
                next_scan = Instant::now() + interval;
            }
        }

        let wait_ms = next_scan
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128) as libc::c_int;

        let mut pfds = [
            libc::pollfd {
                fd: sig_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: ui.as_ref().map(|u| u.stdout.as_raw_fd()).unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds: libc::nfds_t = if ui.is_some() { 2 } else { 1 };
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, wait_ms) };

        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        // Shutdown signal received
        if (pfds[0].revents & libc::POLLIN) != 0 {
            break;
        }

        // Commands from UI process
        if nfds == 2 && pfds[1].revents != 0 {
            let mut should_quit = false;
            let mut ui_closed = false;

            if let Some(ref mut handle) = ui {
                let (msgs, eof) = handle.drain_messages();
                ui_closed = eof;
                for cmd in msgs {
                    match cmd {
                        UiToWatcher::Kill { pid, port } => {
                            if tracker.kill_port(pid, port) {
                                force_ui_sync = true;
                            }
                        }
                        UiToWatcher::KillAll => {
                            if tracker.kill_all() {
                                force_ui_sync = true;
                            }
                        }
                        UiToWatcher::Hide {
                            owner_id,
                            label,
                            duration_secs,
                        } => {
                            if tracker.hide_owner(&owner_id, &label, duration_secs) {
                                force_ui_sync = true;
                            }
                        }
                        UiToWatcher::Unhide { owner_id } => {
                            if tracker.unhide_owner(&owner_id) {
                                next_scan = Instant::now();
                                force_ui_sync = true;
                            }
                        }
                        UiToWatcher::UnhideAll => {
                            if tracker.unhide_all() {
                                next_scan = Instant::now();
                                force_ui_sync = true;
                            }
                        }
                        UiToWatcher::Refresh => {
                            next_scan = Instant::now();
                            force_ui_sync = true;
                        }
                        UiToWatcher::SetRefreshInterval { secs } => {
                            let interval = RefreshInterval::from_secs(secs);
                            let _ = tracker.config.persist_refresh_interval(interval.secs());
                            next_scan = Instant::now() + Duration::from_secs(interval.secs());
                            force_ui_sync = true;
                        }
                        UiToWatcher::SetLaunchAtLogin { enabled } => {
                            let _ = set_launch_at_login(enabled, &exe_path);
                            force_ui_sync = true;
                        }
                        UiToWatcher::Quit => {
                            should_quit = true;
                        }
                    }
                }
            }

            if should_quit {
                break;
            }

            if ui_closed {
                if let Some(dead) = ui.take() {
                    dead.shutdown();
                }
            } else if force_ui_sync {
                if tracker.entries.is_empty() {
                    if let Some(handle) = ui.take() {
                        handle.shutdown();
                    }
                    force_ui_sync = false;
                } else if let Some(ref mut handle) = ui {
                    if !handle.send(&build_state_msg(&tracker)) {
                        if let Some(dead) = ui.take() {
                            dead.shutdown();
                        }
                    } else {
                        force_ui_sync = false;
                    }
                }
            }
        }
    }

    if let Some(handle) = ui.take() {
        handle.shutdown();
    }
}
