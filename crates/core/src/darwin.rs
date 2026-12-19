//! Direct macOS Darwin kernel bindings (`sysctl` + `libproc`) — zero subprocesses.

use std::collections::HashSet;
use std::ffi::{CStr, c_int, c_void};
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::PathBuf;

// Verified against macOS SDK <sys/proc_info.h> and <sys/sysctl.h> (64-bit Darwin ABI)
const KINFO_PROC_SIZE: usize = 648;
const OFF_P_STARTTIME: usize = 0; // struct timeval (i64 tv_sec, i32 tv_usec)
const OFF_P_PID: usize = 40; // i32
const OFF_P_COMM: usize = 243; // [u8; 17]
const LEN_P_COMM: usize = 17;
const OFF_CR_UID: usize = 420; // u32
const OFF_E_PPID: usize = 560; // i32

const PROC_FDINFO_SIZE: usize = 8; // (i32 proc_fd, u32 proc_fdtype)
const PROX_FDTYPE_SOCKET: u32 = 2;

const PROC_PIDLISTFDS: c_int = 1;
const PROC_PIDFDSOCKETINFO: c_int = 3;
const PROC_PIDVNODEPATHINFO: c_int = 9;

const SOCKET_FDINFO_SIZE: usize = 792;
const OFF_SOI_FAMILY: usize = 184; // i32
const OFF_SOI_KIND: usize = 256; // i32
const OFF_INSI_LPORT: usize = 268; // i32 (network byte order in low 16 bits)
const OFF_TCPSI_STATE: usize = 344; // i32

const SOCKINFO_TCP: i32 = 2;
const TSI_S_LISTEN: i32 = 1;

const PROC_VNODEPATHINFO_SIZE: usize = 2352;
const OFF_PVI_CDIR_PATH: usize = 152; // [u8; 1024]
const MAXPATHLEN: usize = 1024;

const CTL_KERN: c_int = 1;
const KERN_PROC: c_int = 14;
const KERN_PROC_ALL: c_int = 0;
const KERN_PROC_UID: c_int = 5;
const KERN_PROCARGS2: c_int = 49;

unsafe extern "C" {
    fn proc_pidinfo(
        pid: c_int,
        flavor: c_int,
        arg: u64,
        buffer: *mut c_void,
        buffersize: c_int,
    ) -> c_int;
    fn proc_pidfdinfo(
        pid: c_int,
        fd: c_int,
        flavor: c_int,
        buffer: *mut c_void,
        buffersize: c_int,
    ) -> c_int;
    fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    fn mach_absolute_time() -> u64;
    fn mach_continuous_time() -> u64;
    fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
}

/// Return unused malloc magazine pages back to the macOS kernel.
pub fn release_unused_heap() {
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcSummary {
    pub pid: i32,
    pub ppid: i32,
    pub uid: u32,
    comm_buf: [u8; LEN_P_COMM],
    comm_len: u8,
    pub start_sec: i64,
    pub start_usec: i32,
}

impl ProcSummary {
    #[inline]
    pub fn comm_str(&self) -> &str {
        std::str::from_utf8(&self.comm_buf[..self.comm_len as usize]).unwrap_or("")
    }
}

/// Page-aligned anonymous `mmap` buffer so large transient syscall buffers never
/// bloat macOS `libmalloc`'s Small magazine.
struct MmapBuf {
    ptr: *mut u8,
    len: usize,
}

impl MmapBuf {
    fn new(min_len: usize) -> Option<Self> {
        if min_len == 0 {
            return None;
        }
        let page = 16384usize;
        let len = (min_len + page - 1) & !(page - 1);
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            None
        } else {
            Some(Self {
                ptr: ptr.cast(),
                len,
            })
        }
    }

    #[inline]
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for MmapBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr.cast(), self.len);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListeningSocket {
    pub port: u16,
    pub pid: i32,
    pub process_name: String,
}

#[inline]
fn read_i32(buf: &[u8], off: usize) -> i32 {
    i32::from_ne_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
fn read_i64(buf: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes(buf[off..off + 8].try_into().unwrap())
}

fn cstr_from_slice(slice: &[u8]) -> String {
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

/// Stateless kernel helper using transient `mmap` buffers (immediately returned to XNU on drop).
#[derive(Default)]
pub struct KernelScratch;

impl KernelScratch {
    /// Snapshot processes owned by `uid` via `KERN_PROC_UID` (much smaller than `KERN_PROC_ALL`).
    pub fn list_user_processes(&mut self, uid: u32) -> Result<Vec<ProcSummary>, String> {
        self.list_processes_mib([CTL_KERN, KERN_PROC, KERN_PROC_UID, uid as c_int], 4)
    }

    /// Snapshot all processes on the machine via `KERN_PROC_ALL`.
    pub fn list_processes(&mut self) -> Result<Vec<ProcSummary>, String> {
        self.list_processes_mib([CTL_KERN, KERN_PROC, KERN_PROC_ALL, 0], 3)
    }

    pub fn release_buffers(&mut self) {}

    fn list_processes_mib(
        &mut self,
        mut mib: [c_int; 4],
        mib_len: u32,
    ) -> Result<Vec<ProcSummary>, String> {
        let mut size: usize = 0;

        for _ in 0..3 {
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    mib_len,
                    std::ptr::null_mut(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc != 0 {
                return Err(format!(
                    "sysctl KERN_PROC size failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let alloc_size = size + 16 * KINFO_PROC_SIZE;
            let mut buf = MmapBuf::new(alloc_size)
                .ok_or_else(|| "mmap failed for kinfo_proc".to_string())?;
            let mut out_size = buf.len;
            let rc = unsafe {
                libc::sysctl(
                    mib.as_mut_ptr(),
                    mib_len,
                    buf.as_mut_ptr().cast(),
                    &mut out_size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc == 0 {
                let count = out_size / KINFO_PROC_SIZE;
                let data = buf.as_slice();
                let mut procs = Vec::with_capacity(count);
                for i in 0..count {
                    let base = i * KINFO_PROC_SIZE;
                    let chunk = &data[base..base + KINFO_PROC_SIZE];
                    let pid = read_i32(chunk, OFF_P_PID);
                    if pid <= 0 {
                        continue;
                    }
                    let ppid = read_i32(chunk, OFF_E_PPID);
                    let uid = read_u32(chunk, OFF_CR_UID);
                    let start_sec = read_i64(chunk, OFF_P_STARTTIME);
                    let start_usec = read_i32(chunk, OFF_P_STARTTIME + 8);
                    let raw_comm = &chunk[OFF_P_COMM..OFF_P_COMM + LEN_P_COMM];
                    let len = raw_comm.iter().position(|&b| b == 0).unwrap_or(LEN_P_COMM);
                    let mut comm_buf = [0u8; LEN_P_COMM];
                    comm_buf[..len].copy_from_slice(&raw_comm[..len]);
                    procs.push(ProcSummary {
                        pid,
                        ppid,
                        uid,
                        comm_buf,
                        comm_len: len as u8,
                        start_sec,
                        start_usec,
                    });
                }
                return Ok(procs);
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENOMEM) {
                return Err(format!("sysctl KERN_PROC read failed: {err}"));
            }
        }
        Err("sysctl KERN_PROC kept returning ENOMEM".into())
    }

    /// Inspect all TCP LISTEN sockets in [1024, 49152) for processes owned by `my_uid`.
    /// Replaces `/usr/sbin/lsof -iTCP -sTCP:LISTEN -n -P` with zero forks.
    /// When multiple processes share a listening socket (e.g. pre-fork gunicorn/Puma clusters),
    /// picks the ancestor/oldest process (master) rather than a worker child.
    pub fn find_listening_ports(&mut self, procs: &[ProcSummary], my_uid: u32) -> Vec<ListeningSocket> {
        let mut holders_by_port: std::collections::HashMap<u16, Vec<&ProcSummary>> =
            std::collections::HashMap::new();
        let mut sock_buf = [0u8; SOCKET_FDINFO_SIZE];
        let mut fd_buf = MmapBuf::new(64 * 1024);

        for proc in procs {
            if proc.uid != my_uid {
                continue;
            }
            let needed = unsafe {
                proc_pidinfo(proc.pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
            };
            if needed <= 0 {
                continue;
            }
            let needed = needed as usize;
            if fd_buf.as_ref().is_none_or(|b| b.len < needed) {
                fd_buf = MmapBuf::new(needed + 32 * PROC_FDINFO_SIZE);
            }
            let Some(ref mut fbuf) = fd_buf else {
                continue;
            };
            let filled = unsafe {
                proc_pidinfo(
                    proc.pid,
                    PROC_PIDLISTFDS,
                    0,
                    fbuf.as_mut_ptr().cast(),
                    fbuf.len as c_int,
                )
            };
            if filled <= 0 {
                continue;
            }
            let fd_slice = fbuf.as_slice();
            let fd_count = (filled as usize) / PROC_FDINFO_SIZE;
            let mut proc_seen_ports = HashSet::new();
            for i in 0..fd_count {
                let off = i * PROC_FDINFO_SIZE;
                let fdtype = read_u32(fd_slice, off + 4);
                if fdtype != PROX_FDTYPE_SOCKET {
                    continue;
                }
                let fd = read_i32(fd_slice, off);
                let ret = unsafe {
                    proc_pidfdinfo(
                        proc.pid,
                        fd,
                        PROC_PIDFDSOCKETINFO,
                        sock_buf.as_mut_ptr().cast(),
                        SOCKET_FDINFO_SIZE as c_int,
                    )
                };
                if (ret as usize) < SOCKET_FDINFO_SIZE {
                    continue;
                }
                let family = read_i32(&sock_buf, OFF_SOI_FAMILY);
                if family != libc::AF_INET && family != libc::AF_INET6 {
                    continue;
                }
                let kind = read_i32(&sock_buf, OFF_SOI_KIND);
                if kind != SOCKINFO_TCP {
                    continue;
                }
                let state = read_i32(&sock_buf, OFF_TCPSI_STATE);
                if state != TSI_S_LISTEN {
                    continue;
                }
                let raw_lport = read_i32(&sock_buf, OFF_INSI_LPORT);
                let port = u16::from_be((raw_lport & 0xFFFF) as u16);

                if !(1024..49152).contains(&port) {
                    continue;
                }
                if proc_seen_ports.insert(port) {
                    holders_by_port.entry(port).or_default().push(proc);
                }
            }
        }

        let ppid_map: std::collections::HashMap<i32, i32> =
            procs.iter().map(|p| (p.pid, p.ppid)).collect();

        let mut results: Vec<ListeningSocket> = holders_by_port
            .into_iter()
            .filter_map(|(port, holders)| {
                let winner = pick_primary_socket_holder(&holders, &ppid_map)?;
                Some(ListeningSocket {
                    port,
                    pid: winner.pid,
                    process_name: winner.comm_str().to_string(),
                })
            })
            .collect();

        results.sort_by_key(|s| s.port);
        results
    }

    /// Read process argv via `KERN_PROCARGS2` without ever exposing environment variables.
    pub fn process_arguments(&mut self, pid: i32) -> Vec<String> {
        let mut mib = [CTL_KERN, KERN_PROCARGS2, pid];
        let mut size: usize = 0;
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || size <= 4 {
            return Vec::new();
        }
        let Some(mut buf) = MmapBuf::new(size) else {
            return Vec::new();
        };
        let mut out_size = buf.len;
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut out_size,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || out_size <= 4 {
            return Vec::new();
        }
        parse_procargs2(&buf.as_slice()[..out_size])
    }
}

/// Pick the root-most / oldest process among all holders of a shared listening socket
/// (e.g., master process over forked workers in gunicorn/Puma clusters).
pub fn pick_primary_socket_holder<'a>(
    holders: &[&'a ProcSummary],
    ppid_map: &std::collections::HashMap<i32, i32>,
) -> Option<&'a ProcSummary> {
    if holders.len() <= 1 {
        return holders.first().copied();
    }
    let holder_pids: HashSet<i32> = holders.iter().map(|p| p.pid).collect();
    // Prefer holders that do NOT have another holder as an ancestor.
    let roots: Vec<&'a ProcSummary> = holders
        .iter()
        .copied()
        .filter(|p| {
            let mut cur = p.ppid;
            let mut visited = HashSet::new();
            while cur > 1 && visited.insert(cur) {
                if holder_pids.contains(&cur) {
                    return false;
                }
                match ppid_map.get(&cur) {
                    Some(&next) => cur = next,
                    None => break,
                }
            }
            true
        })
        .collect();

    let candidates = if roots.is_empty() { holders } else { &roots };
    candidates
        .iter()
        .copied()
        .min_by_key(|p| (p.start_sec, p.start_usec, p.pid))
}

/// Pure parser for Darwin `KERN_PROCARGS2` layout:
/// `[i32 argc][exec_path\0][\0...][argv0\0]...[argv_{argc-1}\0][env...]`
pub fn parse_procargs2(data: &[u8]) -> Vec<String> {
    if data.len() <= 4 {
        return Vec::new();
    }
    let argc = i32::from_le_bytes(data[0..4].try_into().unwrap());
    if argc <= 0 {
        return Vec::new();
    }
    let mut idx = 4;
    while idx < data.len() && data[idx] != 0 {
        idx += 1;
    }
    while idx < data.len() && data[idx] == 0 {
        idx += 1;
    }
    let mut args = Vec::with_capacity((argc as usize).min(64));
    for _ in 0..argc {
        if idx >= data.len() {
            break;
        }
        let start = idx;
        while idx < data.len() && data[idx] != 0 {
            idx += 1;
        }
        args.push(String::from_utf8_lossy(&data[start..idx]).into_owned());
        idx += 1;
    }
    args
}

/// Resolve process CWD directly via `PROC_PIDVNODEPATHINFO` (zero `lsof`).
pub fn process_cwd(pid: i32) -> Option<String> {
    let mut buf = [0u8; PROC_VNODEPATHINFO_SIZE];
    let ret = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDVNODEPATHINFO,
            0,
            buf.as_mut_ptr().cast(),
            PROC_VNODEPATHINFO_SIZE as c_int,
        )
    };
    if (ret as usize) < PROC_VNODEPATHINFO_SIZE {
        return None;
    }
    let slice = &buf[OFF_PVI_CDIR_PATH..OFF_PVI_CDIR_PATH + MAXPATHLEN];
    let path = cstr_from_slice(slice);
    if path.is_empty() { None } else { Some(path) }
}

/// Resolve process executable path via `proc_pidpath`.
pub fn executable_path(pid: i32) -> Option<String> {
    let mut buf = [0u8; 4 * MAXPATHLEN];
    let ret = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if ret <= 0 {
        return None;
    }
    let cstr = CStr::from_bytes_until_nul(&buf[..=ret as usize]).ok()?;
    Some(cstr.to_string_lossy().into_owned())
}

pub fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn send_sigterm(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

/// Returns total cumulative sleep ticks (`mach_continuous_time - mach_absolute_time`).
/// Increases whenever the Mac sleeps; zero framework links needed!
pub fn cumulative_sleep_ticks() -> u64 {
    unsafe {
        let cont = mach_continuous_time();
        let abs = mach_absolute_time();
        cont.saturating_sub(abs)
    }
}

/// Acquire a single-instance non-blocking `flock` lockfile in `~/Library/Caches/build.robin.port-menu/instance.lock`.
/// Keeping the returned `File` alive holds the lock for the process lifetime.
pub fn acquire_instance_lock() -> Option<File> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home)
        .join("Library")
        .join("Caches")
        .join(crate::model::BUNDLE_ID);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("instance.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)
        .ok()?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 { Some(file) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_procargs2_without_reading_env() {
        let mut bytes: Vec<u8> = vec![3, 0, 0, 0];
        bytes.extend_from_slice(
            b"/opt/homebrew/bin/node\0\0node\0/tmp/my server.js\0\0SECRET=do-not-read\0",
        );
        assert_eq!(
            parse_procargs2(&bytes),
            vec!["node", "/tmp/my server.js", ""]
        );
        assert!(parse_procargs2(&[]).is_empty());
    }

    #[test]
    fn picks_prefork_master_over_newer_worker_children() {
        fn mk(pid: i32, ppid: i32, start_sec: i64) -> ProcSummary {
            let mut comm_buf = [0u8; LEN_P_COMM];
            comm_buf[..8].copy_from_slice(b"gunicorn");
            ProcSummary {
                pid,
                ppid,
                uid: 501,
                comm_buf,
                comm_len: 8,
                start_sec,
                start_usec: 0,
            }
        }
        let master = mk(27763, 1000, 100);
        let worker1 = mk(27765, 27763, 101);
        let worker2 = mk(27766, 27763, 102);
        // Simulate KERN_PROC returning newest processes first (worker2 before master)
        let holders = [&worker2, &worker1, &master];
        let mut ppids = std::collections::HashMap::new();
        ppids.insert(27763, 1000);
        ppids.insert(27765, 27763);
        ppids.insert(27766, 27763);
        let winner = pick_primary_socket_holder(&holders, &ppids).unwrap();
        assert_eq!(winner.pid, 27763);
    }

    #[test]
    fn detects_live_listening_tcp_socket_and_cwd() {
        // Bind a real ephemeral-safe test port in [1024, 49152)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // Keep trying until we get a port < 49152, or pick a high non-ephemeral port
        let listener = if listener.local_addr().unwrap().port() >= 49152 {
            TcpListener::bind("127.0.0.1:41987").unwrap_or(listener)
        } else {
            listener
        };
        let port = listener.local_addr().unwrap().port();
        if (1024..49152).contains(&port) {
            let mut scratch = KernelScratch::default();
            let procs = scratch.list_processes().unwrap();
            let found = scratch.find_listening_ports(&procs, current_uid());
            let my_pid = std::process::id() as i32;
            assert!(
                found.iter().any(|s| s.port == port && s.pid == my_pid),
                "expected to detect port {port} for pid {my_pid}, got: {found:?}"
            );
            assert!(process_cwd(my_pid).is_some());
            assert!(executable_path(my_pid).is_some());
        }
        drop(listener);
    }
}
