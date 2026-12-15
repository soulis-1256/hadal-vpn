use std::collections::HashSet;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hadal_core::split_tunnel::{
    derive_slice_rel_path, find_matching_pids_by_aliases, is_in_slice_child_cgroup,
    list_proc_snapshots_from, parse_self_cgroup_v2, process_matches, read_proc_snapshot_from,
    TRACKED_LEAF_CGROUP,
};
use hadal_core::{active_slice_for_mode, SplitMode, BYPASS_SLICE, DEFAULT_SLICE, VPN_SLICE};
use tracing::{debug, info, warn};

use super::sock_diag::SockDiagBackend;

const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;
const PROC_CN_MCAST_LISTEN: u32 = 1;
const PROC_CN_MCAST_IGNORE: u32 = 2;

const PROC_EVENT_NONE: u32 = 0x0000_0000;
const PROC_EVENT_FORK: u32 = 0x0000_0001;
const PROC_EVENT_EXEC: u32 = 0x0000_0002;
const PROC_EVENT_EXIT: u32 = 0x8000_0000;
const WATCHED_PROC_EVENTS: u32 = PROC_EVENT_FORK | PROC_EVENT_EXEC | PROC_EVENT_EXIT;

const NLMSG_HDRLEN: usize = 16;
const CN_MSG_LEN: usize = 20;
const PROC_EVENT_HDR_LEN: usize = 16;

const FALLBACK_RECONCILE_INTERVAL: Duration = Duration::from_secs(3);

/// Desired split-tunnel process-watching configuration managed by `hadald`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitWatchConfig {
    pub mode: SplitMode,
    /// Relative cgroupv2 slice path (e.g. `user.slice/.../app.slice/app-hadal_bypass.slice`).
    pub slice_rel_path: Option<String>,
    /// Lowercased executable/comm/Flatpak aliases to route into `slice_rel_path/tracked`.
    pub aliases: Vec<String>,
    /// When true and `mode == SplitMode::Off`, drain any remaining split-slice PIDs back to `DEFAULT_SLICE`.
    pub drain_slices: bool,
    /// Reset active WAN sockets via `SOCK_DESTROY` whenever a PID's cgroup changes.
    pub reset_sockets_on_reconcile: bool,
}

impl SplitWatchConfig {
    pub fn inactive() -> Self {
        Self {
            mode: SplitMode::Off,
            slice_rel_path: None,
            aliases: Vec::new(),
            drain_slices: false,
            reset_sockets_on_reconcile: false,
        }
    }

    pub fn is_active(&self) -> bool {
        self.mode != SplitMode::Off
            && self
                .slice_rel_path
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            && !self.aliases.is_empty()
    }
}

/// Abstraction over kernel process-event split-tunnel cgroup migration (`NETLINK_CONNECTOR`).
pub trait SplitWatcherBackend: Send + Sync {
    fn update_watch(&self, cfg: SplitWatchConfig);
}

/// No-op watcher useful in unit tests or headless environments without split watching.
#[derive(Default)]
pub struct NoopSplitWatcher;

impl SplitWatcherBackend for NoopSplitWatcher {
    fn update_watch(&self, _cfg: SplitWatchConfig) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcEvent {
    Ack {
        err: u32,
    },
    Fork {
        parent_pid: u32,
        parent_tgid: u32,
        child_pid: u32,
        child_tgid: u32,
    },
    Exec {
        process_pid: u32,
        process_tgid: u32,
    },
    Exit {
        process_pid: u32,
        process_tgid: u32,
    },
}

fn align_nlmsg(len: usize) -> usize {
    (len + 3) & !3
}

/// Parse one or more `NETLINK_CONNECTOR` (`CN_IDX_PROC`) messages from a received datagram buffer.
pub fn parse_proc_connector_messages(buf: &[u8]) -> Vec<ProcEvent> {
    let mut events = Vec::new();
    let mut off = 0usize;
    while off + NLMSG_HDRLEN <= buf.len() {
        let mlen = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        let mtype = u16::from_ne_bytes(buf[off + 4..off + 6].try_into().unwrap());
        if mlen < NLMSG_HDRLEN || off + mlen > buf.len() {
            break;
        }
        if mtype == libc::NLMSG_DONE as u16 && mlen >= NLMSG_HDRLEN + CN_MSG_LEN + PROC_EVENT_HDR_LEN
        {
            let cn = &buf[off + NLMSG_HDRLEN..off + mlen];
            let idx = u32::from_ne_bytes(cn[0..4].try_into().unwrap());
            let val = u32::from_ne_bytes(cn[4..8].try_into().unwrap());
            let cn_len = u16::from_ne_bytes(cn[16..18].try_into().unwrap()) as usize;
            if idx == CN_IDX_PROC
                && val == CN_VAL_PROC
                && cn_len >= PROC_EVENT_HDR_LEN
                && CN_MSG_LEN + cn_len <= cn.len()
            {
                let ev = &cn[CN_MSG_LEN..CN_MSG_LEN + cn_len];
                let what = u32::from_ne_bytes(ev[0..4].try_into().unwrap());
                match what {
                    PROC_EVENT_NONE if ev.len() >= PROC_EVENT_HDR_LEN + 4 => {
                        let err = u32::from_ne_bytes(ev[16..20].try_into().unwrap());
                        events.push(ProcEvent::Ack { err });
                    }
                    PROC_EVENT_FORK if ev.len() >= PROC_EVENT_HDR_LEN + 16 => {
                        let parent_pid = i32::from_ne_bytes(ev[16..20].try_into().unwrap());
                        let parent_tgid = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
                        let child_pid = i32::from_ne_bytes(ev[24..28].try_into().unwrap());
                        let child_tgid = i32::from_ne_bytes(ev[28..32].try_into().unwrap());
                        if parent_pid >= 0 && parent_tgid >= 0 && child_pid >= 0 && child_tgid >= 0
                        {
                            events.push(ProcEvent::Fork {
                                parent_pid: parent_pid as u32,
                                parent_tgid: parent_tgid as u32,
                                child_pid: child_pid as u32,
                                child_tgid: child_tgid as u32,
                            });
                        }
                    }
                    PROC_EVENT_EXEC if ev.len() >= PROC_EVENT_HDR_LEN + 8 => {
                        let process_pid = i32::from_ne_bytes(ev[16..20].try_into().unwrap());
                        let process_tgid = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
                        if process_pid >= 0 && process_tgid >= 0 {
                            events.push(ProcEvent::Exec {
                                process_pid: process_pid as u32,
                                process_tgid: process_tgid as u32,
                            });
                        }
                    }
                    PROC_EVENT_EXIT if ev.len() >= PROC_EVENT_HDR_LEN + 8 => {
                        let process_pid = i32::from_ne_bytes(ev[16..20].try_into().unwrap());
                        let process_tgid = i32::from_ne_bytes(ev[20..24].try_into().unwrap());
                        if process_pid >= 0 && process_tgid >= 0 {
                            events.push(ProcEvent::Exit {
                                process_pid: process_pid as u32,
                                process_tgid: process_tgid as u32,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        off += align_nlmsg(mlen);
    }
    events
}

fn build_cn_subscribe_packet(nl_pid: u32, seq: u32, op: u32, event_mask: Option<u32>) -> Vec<u8> {
    let data_len = if event_mask.is_some() { 8usize } else { 4usize };
    let total_len = NLMSG_HDRLEN + CN_MSG_LEN + data_len;
    let mut pkt = vec![0u8; total_len];

    // nlmsghdr
    pkt[0..4].copy_from_slice(&(total_len as u32).to_ne_bytes());
    pkt[4..6].copy_from_slice(&(libc::NLMSG_DONE as u16).to_ne_bytes());
    pkt[6..8].copy_from_slice(&0u16.to_ne_bytes());
    pkt[8..12].copy_from_slice(&seq.to_ne_bytes());
    pkt[12..16].copy_from_slice(&nl_pid.to_ne_bytes());

    // cn_msg
    let cn = &mut pkt[NLMSG_HDRLEN..];
    cn[0..4].copy_from_slice(&CN_IDX_PROC.to_ne_bytes());
    cn[4..8].copy_from_slice(&CN_VAL_PROC.to_ne_bytes());
    cn[8..12].copy_from_slice(&seq.to_ne_bytes());
    cn[12..16].copy_from_slice(&0u32.to_ne_bytes());
    cn[16..18].copy_from_slice(&(data_len as u16).to_ne_bytes());
    cn[18..20].copy_from_slice(&0u16.to_ne_bytes());

    // proc_cn_mcast_op / proc_input
    cn[CN_MSG_LEN..CN_MSG_LEN + 4].copy_from_slice(&op.to_ne_bytes());
    if let Some(mask) = event_mask {
        cn[CN_MSG_LEN + 4..CN_MSG_LEN + 8].copy_from_slice(&mask.to_ne_bytes());
    }
    pkt
}

struct ProcConnectorSocket {
    fd: OwnedFd,
    nl_pid: u32,
}

impl ProcConnectorSocket {
    fn open_and_subscribe() -> io::Result<Self> {
        let raw = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                libc::NETLINK_CONNECTOR,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };

        // Generous receive buffer so fork storms (e.g. `cargo build`) don't drop proc events.
        let rcvbuf: libc::c_int = 1 << 20;
        unsafe {
            libc::setsockopt(
                fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&rcvbuf as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }

        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_pid = 0; // Let kernel pick an unused port ID
        addr.nl_groups = CN_IDX_PROC;
        let rc = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&addr as *const libc::sockaddr_nl).cast(),
                std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }

        let mut bound_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        let _ = unsafe {
            libc::getsockname(
                fd.as_raw_fd(),
                (&mut addr as *mut libc::sockaddr_nl).cast(),
                &mut bound_len,
            )
        };
        let sock = Self {
            fd,
            nl_pid: addr.nl_pid,
        };

        // Prefer Linux 6.6+ kernel-side event filtering (FORK | EXEC | EXIT),
        // falling back cleanly to classic 4-byte PROC_CN_MCAST_LISTEN on older kernels.
        let filtered_ok = sock
            .send_subscribe(1, PROC_CN_MCAST_LISTEN, Some(WATCHED_PROC_EVENTS))
            .is_ok()
            && sock.wait_for_ack(Duration::from_millis(200)) == Some(0);
        if !filtered_ok {
            sock.send_subscribe(2, PROC_CN_MCAST_LISTEN, None)?;
            match sock.wait_for_ack(Duration::from_millis(200)) {
                Some(0) => {}
                Some(err) => {
                    return Err(io::Error::other(format!(
                        "proc connector listen rejected with err={err}"
                    )));
                }
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for proc connector subscribe ack",
                    ));
                }
            }
        }
        Ok(sock)
    }

    fn send_subscribe(&self, seq: u32, op: u32, event_mask: Option<u32>) -> io::Result<()> {
        let pkt = build_cn_subscribe_packet(self.nl_pid, seq, op, event_mask);
        let rc = unsafe {
            libc::send(
                self.fd.as_raw_fd(),
                pkt.as_ptr().cast(),
                pkt.len(),
                0,
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn wait_for_ack(&self, timeout: Duration) -> Option<u32> {
        let deadline = Instant::now() + timeout;
        let mut buf = vec![0u8; 8192];
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            let mut pfd = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, rem.as_millis().min(i32::MAX as u128) as i32) };
            if rc <= 0 {
                continue;
            }
            let n = unsafe {
                libc::recv(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    0,
                )
            };
            if n <= 0 {
                continue;
            }
            for ev in parse_proc_connector_messages(&buf[..n as usize]) {
                if let ProcEvent::Ack { err } = ev {
                    return Some(err);
                }
            }
        }
    }

    fn raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }
}

impl Drop for ProcConnectorSocket {
    fn drop(&mut self) {
        let _ = self.send_subscribe(99, PROC_CN_MCAST_IGNORE, None);
    }
}

fn chown_like_parent(dir: &Path) {
    let Some(parent) = dir.parent() else {
        return;
    };
    let Ok(meta) = std::fs::metadata(parent) else {
        return;
    };
    let Ok(cpath) = CString::new(dir.as_os_str().as_bytes()) else {
        return;
    };
    unsafe {
        let _ = libc::chown(cpath.as_ptr(), meta.uid(), meta.gid());
    }
}

/// Core split-tunnel cgroup migration & event-handling state machine.
/// Separated from OS netlink sockets so all event-handling and cgroup invariants can be unit tested.
pub struct SplitWatchEngine {
    cgroup_root: PathBuf,
    proc_root: PathBuf,
    sock_diag: Arc<dyn SockDiagBackend>,
    self_pid: u32,
    cfg: SplitWatchConfig,
    last_slice_rel: Option<String>,
    tracked_pids: HashSet<u32>,
}

impl SplitWatchEngine {
    pub fn system(sock_diag: Arc<dyn SockDiagBackend>) -> Self {
        Self::with_roots(
            PathBuf::from("/sys/fs/cgroup"),
            PathBuf::from("/proc"),
            sock_diag,
            std::process::id(),
        )
    }

    pub fn with_roots(
        cgroup_root: PathBuf,
        proc_root: PathBuf,
        sock_diag: Arc<dyn SockDiagBackend>,
        self_pid: u32,
    ) -> Self {
        Self {
            cgroup_root,
            proc_root,
            sock_diag,
            self_pid,
            cfg: SplitWatchConfig::inactive(),
            last_slice_rel: None,
            tracked_pids: HashSet::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.cfg.is_active()
    }

    pub fn tracked_pids(&self) -> &HashSet<u32> {
        &self.tracked_pids
    }

    pub fn apply_config(&mut self, cfg: SplitWatchConfig) -> Vec<u32> {
        if let Some(ref rel) = cfg.slice_rel_path {
            let trimmed = rel.trim().trim_matches('/');
            if !trimmed.is_empty() {
                self.last_slice_rel = Some(trimmed.to_string());
            }
        }
        self.cfg = cfg;

        if self.cfg.is_active() || self.cfg.drain_slices {
            self.reconcile_all()
        } else {
            self.tracked_pids.clear();
            Vec::new()
        }
    }

    /// Handle a single kernel `PROC_EVENT_*` notification in-place.
    /// Returns `Some(pid)` if a PID was moved into the target split slice.
    pub fn handle_event(&mut self, ev: ProcEvent) -> Option<u32> {
        if !self.cfg.is_active() {
            return None;
        }
        match ev {
            ProcEvent::Ack { .. } => None,
            ProcEvent::Fork {
                parent_tgid,
                child_pid,
                child_tgid,
                ..
            } => {
                if child_pid != child_tgid || child_tgid <= 1 || child_tgid == self.self_pid {
                    return None;
                }
                if !self.tracked_pids.contains(&parent_tgid) {
                    return None;
                }
                self.tracked_pids.insert(child_tgid);
                self.ensure_pid_in_active_slice(child_tgid, "fork")
            }
            ProcEvent::Exec {
                process_pid,
                process_tgid,
            } => {
                if process_pid != process_tgid || process_tgid <= 1 || process_tgid == self.self_pid
                {
                    return None;
                }
                let snap = read_proc_snapshot_from(&self.proc_root, process_tgid)?;
                let matched = self.tracked_pids.contains(&process_tgid)
                    || snap.ppid.is_some_and(|pp| self.tracked_pids.contains(&pp))
                    || process_matches(&self.cfg.aliases, &snap);
                if !matched {
                    return None;
                }
                self.tracked_pids.insert(process_tgid);
                self.ensure_pid_in_active_slice(process_tgid, "exec")
            }
            ProcEvent::Exit {
                process_pid,
                process_tgid,
            } => {
                if process_pid == process_tgid {
                    self.tracked_pids.remove(&process_tgid);
                }
                None
            }
        }
    }

    /// Full reconciliation pass (used on connect/config-change and periodic fallback sweep).
    pub fn reconcile_all(&mut self) -> Vec<u32> {
        let base_rel = self
            .cfg
            .slice_rel_path
            .as_deref()
            .map(|s| s.trim().trim_matches('/'))
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.last_slice_rel.clone());

        let Some(base_rel) = base_rel else {
            self.tracked_pids.clear();
            return Vec::new();
        };

        let target_slice = active_slice_for_mode(self.cfg.mode);
        let desired_pids: HashSet<u32> = if target_slice.is_some() && !self.cfg.aliases.is_empty() {
            let procs = list_proc_snapshots_from(&self.proc_root);
            find_matching_pids_by_aliases(&procs, &self.cfg.aliases, self.self_pid)
                .into_iter()
                .collect()
        } else {
            HashSet::new()
        };

        let mut moved: HashSet<u32> = HashSet::new();
        let default_rel = derive_slice_rel_path(&base_rel, DEFAULT_SLICE);
        let default_procs = self.ensure_tracked_procs(&default_rel);

        if let Some(ref def_procs) = default_procs {
            // Drain inactive split slices back to DEFAULT_SLICE/tracked
            for slice in [BYPASS_SLICE, VPN_SLICE] {
                if Some(slice) == target_slice {
                    continue;
                }
                let slice_rel = derive_slice_rel_path(&base_rel, slice);
                for pid in self.collect_slice_pids(&slice_rel) {
                    if self.move_pid_to_procs(def_procs, pid) {
                        moved.insert(pid);
                    }
                }
            }

            // Restore removed/non-matching PIDs from the active slice back to DEFAULT_SLICE/tracked
            if let Some(active) = target_slice {
                let active_rel = derive_slice_rel_path(&base_rel, active);
                for pid in self.collect_slice_pids(&active_rel) {
                    if !desired_pids.contains(&pid) && self.move_pid_to_procs(def_procs, pid) {
                        moved.insert(pid);
                    }
                }
            }
        }

        // Move matched PIDs (and descendants) into `<active_slice>/tracked/cgroup.procs`
        if let Some(active) = target_slice {
            let active_rel = derive_slice_rel_path(&base_rel, active);
            if let Some(target_procs) = self.ensure_tracked_procs(&active_rel) {
                for &pid in &desired_pids {
                    let already_in_child = self
                        .pid_cgroup_v2(pid)
                        .is_some_and(|rel| is_in_slice_child_cgroup(&rel, active));
                    if !already_in_child && self.move_pid_to_procs(&target_procs, pid) {
                        moved.insert(pid);
                    }
                }
            }
        }

        self.tracked_pids = desired_pids;

        let mut moved_list: Vec<u32> = moved.into_iter().collect();
        moved_list.sort_unstable();
        if !moved_list.is_empty() && self.cfg.reset_sockets_on_reconcile {
            let closed = self.sock_diag.reset_app_sockets(&moved_list);
            info!(
                "Split watcher reconciled {} moved PID(s), reset {} stale socket(s)",
                moved_list.len(),
                closed
            );
        }
        moved_list
    }

    fn ensure_pid_in_active_slice(&self, pid: u32, reason: &str) -> Option<u32> {
        let slice_name = active_slice_for_mode(self.cfg.mode)?;
        let slice_rel = self.cfg.slice_rel_path.as_deref()?.trim().trim_matches('/');
        if slice_rel.is_empty() {
            return None;
        }
        if self
            .pid_cgroup_v2(pid)
            .is_some_and(|rel| is_in_slice_child_cgroup(&rel, slice_name))
        {
            return None;
        }
        let target_procs = self.ensure_tracked_procs(slice_rel)?;
        if !self.move_pid_to_procs(&target_procs, pid) {
            return None;
        }
        let closed = if self.cfg.reset_sockets_on_reconcile {
            self.sock_diag.reset_app_sockets(&[pid])
        } else {
            0
        };
        debug!(
            "Split watcher ({reason}) moved PID {pid} into {slice_name}/{TRACKED_LEAF_CGROUP} (reset {closed} socket(s))"
        );
        Some(pid)
    }

    fn ensure_tracked_procs(&self, slice_rel: &str) -> Option<PathBuf> {
        let slice_dir = self.cgroup_root.join(slice_rel);
        if !slice_dir.exists() {
            if std::fs::create_dir_all(&slice_dir).is_err() {
                return None;
            }
            chown_like_parent(&slice_dir);
        }
        let leaf = slice_dir.join(TRACKED_LEAF_CGROUP);
        if !leaf.exists() {
            if std::fs::create_dir_all(&leaf).is_err() {
                return None;
            }
            chown_like_parent(&leaf);
        }
        Some(leaf.join("cgroup.procs"))
    }

    fn collect_slice_pids(&self, slice_rel: &str) -> Vec<u32> {
        let slice_dir = self.cgroup_root.join(slice_rel);
        let mut pids = Vec::new();
        let mut read_procs = |path: &Path| {
            if let Ok(raw) = std::fs::read_to_string(path) {
                for line in raw.lines() {
                    if let Ok(pid) = line.trim().parse::<u32>() {
                        pids.push(pid);
                    }
                }
            }
        };
        read_procs(&slice_dir.join("cgroup.procs"));
        if let Ok(entries) = std::fs::read_dir(&slice_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    read_procs(&p.join("cgroup.procs"));
                }
            }
        }
        pids
    }

    fn pid_cgroup_v2(&self, pid: u32) -> Option<String> {
        let raw =
            std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("cgroup")).ok()?;
        parse_self_cgroup_v2(&raw)
    }

    fn move_pid_to_procs(&self, procs_file: &Path, pid: u32) -> bool {
        std::fs::write(procs_file, pid.to_string()).is_ok()
    }
}

struct SharedWatch {
    generation: u64,
    cfg: SplitWatchConfig,
    shutdown: bool,
}

/// Production `NETLINK_CONNECTOR` (`PROC_EVENT_FORK`/`EXEC`/`EXIT`) + fallback sweep watcher.
pub struct KernelSplitWatcher {
    shared: Arc<Mutex<SharedWatch>>,
    wake_fd: Arc<OwnedFd>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl KernelSplitWatcher {
    pub fn start(sock_diag: Arc<dyn SockDiagBackend>) -> Self {
        let raw_efd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(raw_efd >= 0, "eventfd failed: {}", io::Error::last_os_error());
        let wake_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(raw_efd) });

        let shared = Arc::new(Mutex::new(SharedWatch {
            generation: 0,
            cfg: SplitWatchConfig::inactive(),
            shutdown: false,
        }));

        let bg_shared = shared.clone();
        let bg_wake = wake_fd.clone();
        let handle = thread::Builder::new()
            .name("hadald-proc-watch".into())
            .spawn(move || run_watcher_loop(bg_shared, bg_wake, sock_diag))
            .expect("spawn hadald-proc-watch thread");

        Self {
            shared,
            wake_fd,
            thread: Mutex::new(Some(handle)),
        }
    }

    fn signal_wake(&self) {
        let val: u64 = 1;
        unsafe {
            let _ = libc::write(
                self.wake_fd.as_raw_fd(),
                (&val as *const u64).cast(),
                std::mem::size_of::<u64>(),
            );
        }
    }
}

impl SplitWatcherBackend for KernelSplitWatcher {
    fn update_watch(&self, cfg: SplitWatchConfig) {
        {
            let mut guard = self.shared.lock().unwrap();
            guard.cfg = cfg;
            guard.generation = guard.generation.wrapping_add(1);
        }
        self.signal_wake();
    }
}

impl Drop for KernelSplitWatcher {
    fn drop(&mut self) {
        {
            let mut guard = self.shared.lock().unwrap();
            guard.shutdown = true;
            guard.generation = guard.generation.wrapping_add(1);
        }
        self.signal_wake();
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

fn drain_eventfd(fd: i32) {
    let mut val: u64 = 0;
    loop {
        let rc = unsafe {
            libc::read(
                fd,
                (&mut val as *mut u64).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if rc <= 0 {
            break;
        }
    }
}

fn run_watcher_loop(
    shared: Arc<Mutex<SharedWatch>>,
    wake_fd: Arc<OwnedFd>,
    sock_diag: Arc<dyn SockDiagBackend>,
) {
    let mut engine = SplitWatchEngine::system(sock_diag);
    let mut seen_gen: u64 = 0;
    let mut nl_sock: Option<ProcConnectorSocket> = None;
    let mut next_sweep = Instant::now() + FALLBACK_RECONCILE_INTERVAL;
    let mut recv_buf = vec![0u8; 65536];

    loop {
        // 1. Apply any pending config update or shutdown
        let pending = {
            let guard = shared.lock().unwrap();
            if guard.shutdown {
                return;
            }
            if guard.generation != seen_gen {
                Some((guard.generation, guard.cfg.clone()))
            } else {
                None
            }
        };

        if let Some((new_gen, cfg)) = pending {
            seen_gen = new_gen;
            engine.apply_config(cfg);
            if engine.is_active() {
                if nl_sock.is_none() {
                    match ProcConnectorSocket::open_and_subscribe() {
                        Ok(sock) => {
                            info!("Split watcher subscribed to kernel NETLINK_CONNECTOR proc events");
                            nl_sock = Some(sock);
                        }
                        Err(e) => {
                            warn!(
                                "Split watcher could not open NETLINK_CONNECTOR ({e}); using fallback reconcile sweep"
                            );
                        }
                    }
                }
                next_sweep = Instant::now() + FALLBACK_RECONCILE_INTERVAL;
            } else {
                if nl_sock.take().is_some() {
                    debug!("Split watcher closed NETLINK_CONNECTOR socket (inactive)");
                }
            }
        }

        // 2. Sleep cleanly in poll() until wake_fd, netlink proc event, or fallback sweep deadline
        if !engine.is_active() {
            let mut pfd = libc::pollfd {
                fd: wake_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                let _ = libc::poll(&mut pfd, 1, -1);
            }
            drain_eventfd(wake_fd.as_raw_fd());
            continue;
        }

        let timeout_ms = next_sweep
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128) as i32;

        if let Some(ref sock) = nl_sock {
            let mut pfds = [
                libc::pollfd {
                    fd: wake_fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: sock.raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
            if rc > 0 {
                if (pfds[0].revents & libc::POLLIN) != 0 {
                    drain_eventfd(wake_fd.as_raw_fd());
                }
                if (pfds[1].revents & (libc::POLLIN | libc::POLLERR)) != 0 {
                    let mut overflowed = false;
                    loop {
                        let n = unsafe {
                            libc::recv(
                                sock.raw_fd(),
                                recv_buf.as_mut_ptr().cast(),
                                recv_buf.len(),
                                0,
                            )
                        };
                        if n > 0 {
                            for ev in parse_proc_connector_messages(&recv_buf[..n as usize]) {
                                engine.handle_event(ev);
                            }
                            continue;
                        }
                        let err = io::Error::last_os_error();
                        match err.raw_os_error() {
                            Some(libc::EAGAIN) => break,
                            Some(libc::EINTR) => continue,
                            Some(libc::ENOBUFS) => {
                                overflowed = true;
                                break;
                            }
                            _ => break,
                        }
                    }
                    if overflowed {
                        debug!("NETLINK_CONNECTOR ENOBUFS; running immediate fallback reconcile");
                        engine.reconcile_all();
                        next_sweep = Instant::now() + FALLBACK_RECONCILE_INTERVAL;
                    }
                }
            }
        } else {
            let mut pfd = libc::pollfd {
                fd: wake_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                drain_eventfd(wake_fd.as_raw_fd());
            }
        }

        if Instant::now() >= next_sweep {
            engine.reconcile_all();
            next_sweep = Instant::now() + FALLBACK_RECONCILE_INTERVAL;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "hadald-procwatch-{prefix}-{nanos}-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct RecordingSockDiag {
        resets: Mutex<Vec<Vec<u32>>>,
    }

    impl SockDiagBackend for RecordingSockDiag {
        fn reset_app_sockets(&self, pids: &[u32]) -> usize {
            self.resets.lock().unwrap().push(pids.to_vec());
            0
        }
    }

    fn build_event_frame(what: u32, payload: &[u8]) -> Vec<u8> {
        let cn_len = PROC_EVENT_HDR_LEN + payload.len();
        let total = NLMSG_HDRLEN + CN_MSG_LEN + cn_len;
        let mut pkt = vec![0u8; total];
        pkt[0..4].copy_from_slice(&(total as u32).to_ne_bytes());
        pkt[4..6].copy_from_slice(&(libc::NLMSG_DONE as u16).to_ne_bytes());
        let cn = &mut pkt[NLMSG_HDRLEN..];
        cn[0..4].copy_from_slice(&CN_IDX_PROC.to_ne_bytes());
        cn[4..8].copy_from_slice(&CN_VAL_PROC.to_ne_bytes());
        cn[16..18].copy_from_slice(&(cn_len as u16).to_ne_bytes());
        let ev = &mut cn[CN_MSG_LEN..];
        ev[0..4].copy_from_slice(&what.to_ne_bytes());
        ev[16..16 + payload.len()].copy_from_slice(payload);
        pkt
    }

    fn write_fake_proc(proc_root: &Path, pid: u32, ppid: u32, comm: &str, cmd: &str, cg_rel: &str) {
        let dir = proc_root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        std::fs::write(dir.join("stat"), format!("{pid} ({comm}) S {ppid} {pid} {ppid} 0 -1\n"))
            .unwrap();
        std::fs::write(dir.join("cmdline"), format!("{cmd}\0")).unwrap();
        std::fs::write(dir.join("cgroup"), format!("0::/{cg_rel}\n")).unwrap();
    }

    #[test]
    fn parses_proc_connector_ack_fork_exec_exit_and_ignores_other_connectors() {
        let mut ack_data = [0u8; 4];
        ack_data.copy_from_slice(&0u32.to_ne_bytes());
        let mut fork_data = [0u8; 16];
        fork_data[0..4].copy_from_slice(&7034i32.to_ne_bytes());
        fork_data[4..8].copy_from_slice(&7034i32.to_ne_bytes());
        fork_data[8..12].copy_from_slice(&7133i32.to_ne_bytes());
        fork_data[12..16].copy_from_slice(&7133i32.to_ne_bytes());
        let mut exec_data = [0u8; 8];
        exec_data[0..4].copy_from_slice(&8800i32.to_ne_bytes());
        exec_data[4..8].copy_from_slice(&8800i32.to_ne_bytes());
        let mut exit_data = [0u8; 8];
        exit_data[0..4].copy_from_slice(&8800i32.to_ne_bytes());
        exit_data[4..8].copy_from_slice(&8800i32.to_ne_bytes());

        let mut combined = Vec::new();
        combined.extend_from_slice(&build_event_frame(PROC_EVENT_NONE, &ack_data));
        combined.extend_from_slice(&build_event_frame(PROC_EVENT_FORK, &fork_data));
        combined.extend_from_slice(&build_event_frame(PROC_EVENT_EXEC, &exec_data));
        combined.extend_from_slice(&build_event_frame(PROC_EVENT_EXIT, &exit_data));

        let parsed = parse_proc_connector_messages(&combined);
        assert_eq!(
            parsed,
            vec![
                ProcEvent::Ack { err: 0 },
                ProcEvent::Fork {
                    parent_pid: 7034,
                    parent_tgid: 7034,
                    child_pid: 7133,
                    child_tgid: 7133,
                },
                ProcEvent::Exec {
                    process_pid: 8800,
                    process_tgid: 8800,
                },
                ProcEvent::Exit {
                    process_pid: 8800,
                    process_tgid: 8800,
                },
            ]
        );

        // Wrong connector id must be ignored
        let mut other = build_event_frame(PROC_EVENT_EXEC, &exec_data);
        other[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].copy_from_slice(&99u32.to_ne_bytes());
        assert!(parse_proc_connector_messages(&other).is_empty());
    }

    #[test]
    fn engine_moves_execd_discord_and_descendant_ghostty_processes_immediately() {
        let cg = TempRoot::new("cg");
        let pr = TempRoot::new("proc");
        let sock = Arc::new(RecordingSockDiag::default());

        let base_app = "user.slice/user-1000.slice/user@1000.service/app.slice";
        let bypass_rel = format!("{base_app}/{BYPASS_SLICE}");
        std::fs::create_dir_all(cg.0.join(&bypass_rel)).unwrap();

        // Pre-existing ghostty + escaped surface child `fish` -> `agy`
        write_fake_proc(
            &pr.0,
            7034,
            4274,
            "ghostty",
            "/usr/bin/ghostty",
            &format!("{bypass_rel}/{TRACKED_LEAF_CGROUP}"),
        );
        write_fake_proc(
            &pr.0,
            7133,
            7034,
            "fish",
            "/usr/bin/fish",
            &format!("{base_app}/app-ghostty-surface-transient-7133.scope"),
        );
        write_fake_proc(
            &pr.0,
            9314,
            7133,
            "agy",
            "/home/u/.local/bin/agy",
            &format!("{base_app}/app-ghostty-surface-transient-7133.scope"),
        );

        let mut engine = SplitWatchEngine::with_roots(cg.0.clone(), pr.0.clone(), sock.clone(), 1);
        let moved = engine.apply_config(SplitWatchConfig {
            mode: SplitMode::Bypass,
            slice_rel_path: Some(bypass_rel.clone()),
            aliases: vec!["discord".into(), "ghostty".into()],
            drain_slices: true,
            reset_sockets_on_reconcile: true,
        });
        // ghostty (7034) was already in bypass/tracked, so only escaped children 7133 & 9314 moved
        assert_eq!(moved, vec![7133, 9314]);
        assert!(engine.tracked_pids().contains(&7034));
        assert!(engine.tracked_pids().contains(&7133));
        assert!(engine.tracked_pids().contains(&9314));
        assert_eq!(sock.resets.lock().unwrap().as_slice(), &[vec![7133, 9314]]);

        // Newly launched Discord triggers PROC_EVENT_EXEC -> moved immediately before opening sockets
        write_fake_proc(
            &pr.0,
            8800,
            1506,
            "Discord",
            "/opt/discord/Discord",
            &format!("{base_app}/discord.scope"),
        );
        let exec_moved = engine.handle_event(ProcEvent::Exec {
            process_pid: 8800,
            process_tgid: 8800,
        });
        assert_eq!(exec_moved, Some(8800));
        assert!(engine.tracked_pids().contains(&8800));
        assert_eq!(
            std::fs::read_to_string(cg.0.join(&bypass_rel).join(TRACKED_LEAF_CGROUP).join("cgroup.procs"))
                .unwrap(),
            "8800"
        );

        // Thread fork inside Discord is ignored; real process fork is tracked
        assert_eq!(
            engine.handle_event(ProcEvent::Fork {
                parent_pid: 8800,
                parent_tgid: 8800,
                child_pid: 8801,
                child_tgid: 8800, // thread
            }),
            None
        );
        write_fake_proc(
            &pr.0,
            8810,
            8800,
            "Discord",
            "/opt/discord/Discord --type=utility",
            &format!("{bypass_rel}/{TRACKED_LEAF_CGROUP}"), // inherited from parent
        );
        // Inherited child already in slice -> tracked, zero extra cgroup write or socket reset
        assert_eq!(
            engine.handle_event(ProcEvent::Fork {
                parent_pid: 8800,
                parent_tgid: 8800,
                child_pid: 8810,
                child_tgid: 8810,
            }),
            None
        );
        assert!(engine.tracked_pids().contains(&8810));

        // Process exit removes from tracked set
        engine.handle_event(ProcEvent::Exit {
            process_pid: 8810,
            process_tgid: 8810,
        });
        assert!(!engine.tracked_pids().contains(&8810));

        // Switching to SplitMode::Off with drain_slices=true drains tracked PIDs back to DEFAULT_SLICE
        let drained = engine.apply_config(SplitWatchConfig {
            mode: SplitMode::Off,
            slice_rel_path: None,
            aliases: Vec::new(),
            drain_slices: true,
            reset_sockets_on_reconcile: true,
        });
        assert_eq!(drained, vec![8800]);
        let def_procs = cg
            .0
            .join(format!("{base_app}/{DEFAULT_SLICE}/{TRACKED_LEAF_CGROUP}/cgroup.procs"));
        assert_eq!(std::fs::read_to_string(def_procs).unwrap(), "8800");
        assert!(engine.tracked_pids().is_empty());
    }
}
