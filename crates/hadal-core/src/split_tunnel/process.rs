use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use sysinfo::System;

use crate::error::{Result, HadalError};
use crate::split_tunnel::desktop::app_aliases;

/// Lightweight, OS-independent view of a running process for deterministic matching tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSnapshot {
    pub pid: u32,
    pub ppid: Option<u32>,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub cmd: Vec<String>,
    pub is_thread: bool,
}

/// Process enumeration and executable lookup seam.
pub trait ProcessInspector: Send + Sync {
    fn self_pid(&self) -> u32;
    fn list_processes(&self) -> Vec<ProcessSnapshot>;
    fn resolve_binary(&self, app: &str) -> Result<String>;
}

/// Production [`ProcessInspector`] backed by `sysinfo` and `which`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SysinfoProcessInspector;

impl ProcessInspector for SysinfoProcessInspector {
    fn self_pid(&self) -> u32 {
        std::process::id()
    }

    fn list_processes(&self) -> Vec<ProcessSnapshot> {
        let sys = System::new_all();
        sys.processes()
            .iter()
            .map(|(pid, proc_info)| ProcessSnapshot {
                pid: pid.as_u32(),
                ppid: proc_info.parent().map(|p| p.as_u32()),
                name: proc_info.name().to_string_lossy().into_owned(),
                exe: proc_info.exe().map(Path::to_path_buf),
                cmd: proc_info
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().into_owned())
                    .collect(),
                is_thread: proc_info.thread_kind().is_some(),
            })
            .collect()
    }

    fn resolve_binary(&self, app: &str) -> Result<String> {
        resolve_app_binary(app)
    }
}

fn path_file_name_lower(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase()
}

pub fn find_matching_pids_by_aliases(
    processes: &[ProcessSnapshot],
    aliases: &[String],
    self_pid: u32,
) -> Vec<u32> {
    let mut out = HashSet::new();
    let mut queue = VecDeque::new();
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();

    for proc_info in processes {
        if proc_info.pid == self_pid || proc_info.pid <= 1 || proc_info.is_thread {
            continue;
        }
        if let Some(ppid) = proc_info.ppid {
            if ppid > 1 && ppid != proc_info.pid {
                children_by_ppid
                    .entry(ppid)
                    .or_default()
                    .push(proc_info.pid);
            }
        }
        if process_matches(aliases, proc_info) && out.insert(proc_info.pid) {
            queue.push_back(proc_info.pid);
        }
    }

    // Walk descendant processes so terminals/launchers whose children spawn under different binary
    // names or systemd transient scopes (e.g. Ghostty -> fish -> agy, Steam -> Proton games) inherit
    // the parent's split-tunnel slice.
    while let Some(parent) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&parent) {
            for &child in children {
                if child != self_pid && child > 1 && out.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    let mut list: Vec<u32> = out.into_iter().collect();
    list.sort_unstable();
    list
}

/// Extract the parent PID (`ppid`) from a Linux `/proc/<pid>/stat` line.
/// Handles process names (`comm`) that contain spaces or closing parentheses.
pub fn parse_proc_stat_ppid(stat: &str) -> Option<u32> {
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 1..)?.trim_start();
    // Fields after `)`: 0 = state, 1 = ppid
    let ppid_tok = rest.split_whitespace().nth(1)?;
    ppid_tok.parse::<u32>().ok()
}

/// Read a single process snapshot directly from `<proc_root>/<pid>` without scanning all processes.
pub fn read_proc_snapshot_from(proc_root: &Path, pid: u32) -> Option<ProcessSnapshot> {
    if pid <= 1 {
        return None;
    }
    let dir = proc_root.join(pid.to_string());
    let comm = std::fs::read_to_string(dir.join("comm")).ok()?;
    let name = comm.trim_end_matches(&['\n', '\r'][..]).to_string();
    let ppid = std::fs::read_to_string(dir.join("stat"))
        .ok()
        .and_then(|s| parse_proc_stat_ppid(&s));
    let exe = std::fs::read_link(dir.join("exe")).ok();
    let cmd = std::fs::read(dir.join("cmdline"))
        .ok()
        .map(|bytes| {
            bytes
                .split(|&b| b == 0)
                .filter(|seg| !seg.is_empty())
                .map(|seg| String::from_utf8_lossy(seg).into_owned())
                .collect()
        })
        .unwrap_or_default();

    Some(ProcessSnapshot {
        pid,
        ppid,
        name,
        exe,
        cmd,
        is_thread: false,
    })
}

/// Read a single process snapshot directly from `/proc/<pid>`.
pub fn read_proc_snapshot(pid: u32) -> Option<ProcessSnapshot> {
    read_proc_snapshot_from(Path::new("/proc"), pid)
}

/// Enumerate top-level process snapshots directly from `<proc_root>` (lightweight alternative to `sysinfo`).
pub fn list_proc_snapshots_from(proc_root: &Path) -> Vec<ProcessSnapshot> {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Some(fname) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(pid) = fname.parse::<u32>() else {
            continue;
        };
        if let Some(snap) = read_proc_snapshot_from(proc_root, pid) {
            out.push(snap);
        }
    }
    out
}

/// Enumerate top-level process snapshots directly from `/proc`.
pub fn list_proc_snapshots() -> Vec<ProcessSnapshot> {
    list_proc_snapshots_from(Path::new("/proc"))
}

pub fn process_matches(aliases: &[String], proc_info: &ProcessSnapshot) -> bool {
    let name = proc_info.name.to_lowercase();
    let exe = proc_info
        .exe
        .as_deref()
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let exe_base = proc_info
        .exe
        .as_deref()
        .map(path_file_name_lower)
        .unwrap_or_default();
    let cmd0 = proc_info
        .cmd
        .first()
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let cmd0_base = path_file_name_lower(Path::new(&cmd0));
    let is_flatpak = cmd0_base == "flatpak" || cmd0_base.starts_with("flatpak-");

    aliases.iter().any(|alias| {
        let a = alias.to_lowercase();
        if a.is_empty() {
            return false;
        }
        name == a
            || exe_base == a
            || exe == a
            || cmd0_base == a
            || (is_flatpak
                && proc_info
                    .cmd
                    .iter()
                    .skip(1)
                    .any(|tok| tok.eq_ignore_ascii_case(&a)))
    })
}

fn cross_platform_basename_lower(raw: &str) -> String {
    raw.rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
}

fn alias_matches_token(alias: &str, token: &str) -> bool {
    if alias.is_empty() || token.is_empty() {
        return false;
    }
    let a = alias.to_lowercase();
    let a_stem = a.strip_suffix(".exe").unwrap_or(&a);
    let t = token.to_lowercase();
    let t_stem = t.strip_suffix(".exe").unwrap_or(&t);
    t == a
        || t_stem == a_stem
        // Linux kernel truncates `/proc/<pid>/comm` to 15 bytes (`TASK_COMM_LEN - 1`).
        || (t.len() == 15 && (a.starts_with(&t) || a_stem.starts_with(&t)))
}

/// Match a running game process across native Linux binaries, Steam/Proton/Wine Windows `.exe`
/// cmdlines (with backslash paths), Flatpak args, and 15-char Linux `/proc/<pid>/comm` names.
pub fn game_process_matches(aliases: &[String], proc_info: &ProcessSnapshot) -> bool {
    if process_matches(aliases, proc_info) {
        return true;
    }

    let name = proc_info.name.to_lowercase();
    let exe_base = proc_info
        .exe
        .as_deref()
        .map(path_file_name_lower)
        .unwrap_or_default();

    for alias in aliases {
        if alias_matches_token(alias, &name) || alias_matches_token(alias, &exe_base) {
            return true;
        }
        for tok in &proc_info.cmd {
            let base = cross_platform_basename_lower(tok);
            if alias_matches_token(alias, &base) {
                return true;
            }
        }
    }
    false
}

/// Find PIDs (and descendants) for a running game using native + Wine/Proton process matching.
pub fn find_game_process_pids(
    processes: &[ProcessSnapshot],
    aliases: &[String],
    self_pid: u32,
) -> Vec<u32> {
    let mut out = HashSet::new();
    let mut queue = VecDeque::new();
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::new();

    for proc_info in processes {
        if proc_info.pid == self_pid || proc_info.pid <= 1 || proc_info.is_thread {
            continue;
        }
        if let Some(ppid) = proc_info.ppid {
            if ppid > 1 && ppid != proc_info.pid {
                children_by_ppid
                    .entry(ppid)
                    .or_default()
                    .push(proc_info.pid);
            }
        }
        if game_process_matches(aliases, proc_info) && out.insert(proc_info.pid) {
            queue.push_back(proc_info.pid);
        }
    }

    while let Some(parent) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&parent) {
            for &child in children {
                if child != self_pid && child > 1 && out.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }

    let mut list: Vec<u32> = out.into_iter().collect();
    list.sort_unstable();
    list
}

pub fn resolve_app_binary(app: &str) -> Result<String> {
    let trimmed = app.trim();
    if trimmed.is_empty() {
        return Err(HadalError::Custom("Empty application name".into()));
    }
    if Path::new(trimmed).is_file() {
        return Ok(trimmed.to_string());
    }
    for alias in app_aliases(trimmed) {
        if alias.starts_with('/') && Path::new(&alias).exists() {
            return Ok(alias);
        }
        if let Ok(out) = Command::new("which").arg(&alias).output() {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !path.is_empty() {
                    return Ok(path);
                }
            }
        }
    }
    Err(HadalError::Custom(format!(
        "Executable for '{app}' not found on PATH"
    )))
}
