use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixDatagram};
use std::path::{Path, PathBuf};

use hadal_core::Result;
use tracing::warn;

pub const KILLSWITCH_STATE_FILE: &str = "killswitch.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistedKillswitch {
    pub enabled: bool,
    pub ipv6_block: bool,
    pub bypass_lan: bool,
}

pub fn killswitch_state_path(dir: &Path) -> PathBuf {
    dir.join(KILLSWITCH_STATE_FILE)
}

/// Load persisted boot-time killswitch policy from `<dir>/killswitch.json`.
///
/// Returns `None` on fresh installs (`NotFound`) or unreadable/corrupt files.
pub fn load_persisted_killswitch(dir: &Path) -> Option<PersistedKillswitch> {
    let path = killswitch_state_path(dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            warn!(
                "Failed to read persisted killswitch state at {}: {err}",
                path.display()
            );
            return None;
        }
    };

    let val: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            warn!(
                "Ignoring invalid persisted killswitch state at {}: {err}",
                path.display()
            );
            return None;
        }
    };

    let enabled = val
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let ipv6_block = val
        .get("ipv6_block")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let bypass_lan = val
        .get("bypass_lan")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);

    Some(PersistedKillswitch {
        enabled,
        ipv6_block,
        bypass_lan,
    })
}

/// Atomically persist the boot-time killswitch policy to `<dir>/killswitch.json` (`0600`).
pub fn save_persisted_killswitch(dir: &Path, state: PersistedKillswitch) -> Result<()> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

    let payload = serde_json::json!({
        "enabled": state.enabled,
        "ipv6_block": state.ipv6_block,
        "bypass_lan": state.bypass_lan,
    });
    let serialized = serde_json::to_string_pretty(&payload)?;

    let path = killswitch_state_path(dir);
    let tmp_path = dir.join(format!(".{KILLSWITCH_STATE_FILE}.tmp.{}", std::process::id()));

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp_path)?;
    file.write_all(serialized.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);

    fs::rename(&tmp_path, &path)?;
    Ok(())
}

/// Send a `sd_notify` status datagram (e.g. `"READY=1"` or `"STOPPING=1"`) if `NOTIFY_SOCKET` is set.
pub fn notify_systemd(state: &str) -> bool {
    let Ok(socket_name) = std::env::var("NOTIFY_SOCKET") else {
        return false;
    };
    notify_systemd_at(&socket_name, state)
}

pub fn notify_systemd_at(socket_name: &str, state: &str) -> bool {
    let trimmed = socket_name.trim();
    if trimmed.is_empty() {
        return false;
    }

    let addr = if let Some(abstract_name) = trimmed.strip_prefix('@') {
        match UnixSocketAddr::from_abstract_name(abstract_name.as_bytes()) {
            Ok(a) => a,
            Err(err) => {
                warn!("Invalid abstract NOTIFY_SOCKET '{trimmed}': {err}");
                return false;
            }
        }
    } else if trimmed.starts_with('/') {
        match UnixSocketAddr::from_pathname(trimmed) {
            Ok(a) => a,
            Err(err) => {
                warn!("Invalid NOTIFY_SOCKET path '{trimmed}': {err}");
                return false;
            }
        }
    } else {
        return false;
    };

    let Ok(sock) = UnixDatagram::unbound() else {
        return false;
    };
    match sock.send_to_addr(state.as_bytes(), &addr) {
        Ok(_) => true,
        Err(err) => {
            warn!("Failed to send systemd notification '{state}': {err}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "hadald-persist-{tag}-{}-{n}",
                std::process::id()
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn persisted_killswitch_round_trips_and_handles_missing_file() {
        let dir = TempDir::new("roundtrip");
        assert_eq!(load_persisted_killswitch(&dir.0), None);

        let armed = PersistedKillswitch {
            enabled: true,
            ipv6_block: true,
            bypass_lan: false,
        };
        save_persisted_killswitch(&dir.0, armed).unwrap();
        assert_eq!(load_persisted_killswitch(&dir.0), Some(armed));

        let disarmed = PersistedKillswitch {
            enabled: false,
            ipv6_block: false,
            bypass_lan: true,
        };
        save_persisted_killswitch(&dir.0, disarmed).unwrap();
        assert_eq!(load_persisted_killswitch(&dir.0), Some(disarmed));
    }

    #[test]
    fn notify_systemd_delivers_datagram_to_unix_socket() {
        let dir = TempDir::new("notify");
        let sock_path = dir.0.join("notify.sock");
        let receiver = UnixDatagram::bind(&sock_path).unwrap();

        assert!(notify_systemd_at(&sock_path.to_string_lossy(), "READY=1"));

        let mut buf = [0u8; 64];
        let n = receiver.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");
        assert!(!notify_systemd_at("", "READY=1"));
        assert!(!notify_systemd_at("relative/path.sock", "READY=1"));
    }
}
