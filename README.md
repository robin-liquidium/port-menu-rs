# Port Menu (Rust)

**localhost, organized — hyper-optimized in Rust.**

A native macOS menu bar app that detects local dev servers across projects, rewritten from scratch in Rust to eliminate SwiftUI/Sparkle overhead and subprocess polling.

## Why rewrite it?

The original SwiftUI build spawns 5–6 subprocesses (`lsof` ×2, `ps` ×2, `launchctl`, `git`) every 5 seconds and keeps SwiftUI + Sparkle loaded in memory even when no dev servers are running.

This Rust rewrite replaces all steady-state polling with direct macOS kernel syscalls (`sysctl` + `libproc`) and splits the app into a tiny headless watcher (`port-menu`, linking only `libSystem`) and an on-demand native AppKit menu bar UI (`port-menu-ui`) that is only spawned while at least one dev server is active.

### Measured comparison (macOS arm64)

| Metric | Original SwiftUI (`0.8.10-robin.4`) | Rust Rewrite (`1.0.0`) | Improvement |
|---|---|---|---|
| Idle physical footprint (0 dev servers) | **25 MB** (34 MB RSS + 11 MB compressed) | **2.5–3.5 MB** (3.5–4.4 MB RSS, 0 compressed) | **~7–10x less footprint (~10x less total RAM)** |
| Active physical footprint (menu bar visible) | **25 MB** | **~12–15 MB** (macOS 27 AppKit floor) | **~2x less** |
| Steady-state scan latency | ~50–150 ms (5–6 forks every 5s) | **0.6–0.9 ms** (0 forks) | **~60–200x faster** |
| Steady-state CPU | ~0.32% self + ~1%+ child forks (`7m37s` / 40h) | **~0.015%** | **~20–80x less CPU** |
| Subprocess forks / hour (steady state) | ~3,600–4,320 | **0** | **Eliminated** |
| Idle threads | 8–9 | **1** | **~8x fewer** |
| Signed `.app` bundle size | 4.0 MB | **1.0 MB** (`542 KB` + `396 KB`) | **4x smaller** |

## Features

- **Zero-subprocess steady-state scanning**: Uses `KERN_PROC_UID`, `PROC_PIDLISTFDS`, `PROC_PIDFDSOCKETINFO`, `PROC_PIDVNODEPATHINFO`, `proc_pidpath`, and `KERN_PROCARGS2` directly in-kernel, with direct `.git/HEAD` (and worktree `gitdir:`) branch reading.
- **On-demand native AppKit UI**: Menu bar item (`● 2`) and lazy `NSPopover` are only loaded while dev servers are running; when idle, `port-menu-ui` exits and memory drops back to ~2.5 MB.
- **Smart process attribution**: Identifies app bundles (including `/Library/Application Support/<bundle-id>` runtimes), `launchd` & Homebrew services (including child processes), `package.json`, Git repos & branches, Python `-m` modules, scripts, and Docker.
- **Hidden background services**: Hides `app:com.raycast.macos`, `homebrew:omlx`, and `launchd:com.opencodex.proxy` by stable owner ID (not process title).
- **Actions**: Hover `Hide` (custom hours or forever, persisted in `config.json`, unhide from `… → Hidden (N)`; if every active server is hidden, start any dev server to access Settings or edit `config.json` and restart `port-menu`) / `Kill` / `Open` buttons, `Kill all`, right-click `Copy URL` / `Copy Port` / `Open in Browser` / `Hide…` / `Kill Server`, configurable refresh interval (`2s` / `5s` / `10s` / `30s`), `Launch at Login`, and `Copy Diagnostics`.
- **Optional CLI**: Run `port-menu --once`, `port-menu --once --json`, or `port-menu --bench`.

## Optional configuration

Works out of the box with zero configuration. Optional settings live at `~/.config/port-menu/config.json`:

```json
{
  "refresh_interval_secs": 5,
  "hidden_owner_ids": []
}
```

## Download & Install

Prebuilt signed macOS (`arm64`, macOS 14+) `.dmg` and `.zip` builds are published on [GitHub Releases](https://github.com/robin-liquidium/port-menu-rs/releases/latest). See [RELEASING.md](RELEASING.md) for the automated signing and Apple notarization release workflow.

### Build from source

```bash
# Run unit tests
cargo test --workspace

# Build signed dist/Port Menu.app (ad-hoc by default; set CODE_SIGN_IDENTITY for Developer ID)
./scripts/build-app.sh

# Build, replace /Applications/Port Menu.app, and launch
./scripts/install.sh
```

## Architecture

- `crates/core` — Kernel-direct Darwin scanner (`darwin.rs`), Git reader (`git.rs`), process identity resolver (`identity.rs`), cached `PortScanner` & `PortTracker` (`scanner.rs`), config & LaunchAgent helper (`config.rs`), and IPC types (`ipc.rs`).
- `crates/watcher` (`port-menu`) — Single-threaded `poll(2)` watcher daemon linking only `libSystem`. Owns scanning, sleep/wake detection (`mach_continuous_time` vs `mach_absolute_time`), `flock` single-instance locking, and spawning/shutting down `port-menu-ui`.
- `crates/ui` (`port-menu-ui`) — Minimal pure-AppKit (`objc2-app-kit`) menu bar item & lazy `NSPopover` (no SwiftUI, no Sparkle). Tears down its view hierarchy and calls `malloc_zone_pressure_relief` whenever the popover closes.

## License

MIT — rewritten in Rust from [wieandteduard/port-menu](https://github.com/wieandteduard/port-menu).
