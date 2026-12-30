//! Unprivileged GitHub release checking and `pkexec`-elevated installation for `hadal-gui`.
//!
//! - Checks GitHub Releases API (never sends account/VPN metadata).
//! - Downloads and verifies exact SHA-256 + x86-64 ELF archive contents unprivileged first so
//!   the user is never prompted for a password if a download fails verification.
//! - Hands the verified archive to the currently installed `hadald apply-update` via `pkexec`,
//!   which re-verifies SHA-256 into a root-owned copy, atomically swaps all 3 binaries with
//!   `.previous` backups, and restarts `hadald.service`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use hadal_core::hadal_config_dir;
pub use hadal_update::{RELEASES_URL, Update};
use serde::{Deserialize, Serialize};

const PENDING_RECONNECT_FILE: &str = "pending_update_reconnect.json";
const MAX_PENDING_RECONNECT_AGE_SECS: u64 = 180;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    Current,
    Available(Update),
    Managed(String),
    Downloading,
    Authorizing,
    Installed(String),
    Failed(&'static str),
}

impl UpdateStatus {
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available(_) | Self::Managed(_))
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading | Self::Authorizing)
    }

    #[must_use]
    pub fn presentation(&self) -> (String, Option<&'static str>) {
        match self {
            Self::Idle => ("Check GitHub for new releases.".into(), Some("Check")),
            Self::Checking => ("Checking for updates…".into(), None),
            Self::Current => ("You’re up to date.".into(), Some("Check")),
            Self::Available(update) => (format!("{} is available.", update.tag()), Some("Install")),
            Self::Managed(tag) => (
                format!("{tag} is available. Update via your package manager or GitHub Releases."),
                Some("Releases"),
            ),
            Self::Downloading => ("Downloading and verifying…".into(), None),
            Self::Authorizing => ("Waiting for administrator authorization…".into(), None),
            Self::Installed(tag) => (
                format!("{tag} installed. Restarting Hadal…"),
                None,
            ),
            Self::Failed(message) => ((*message).into(), Some("Retry")),
        }
    }

    pub fn check() -> Self {
        match Update::check(env!("CARGO_PKG_VERSION")) {
            Ok(Some(update)) if can_self_update() => Self::Available(update),
            Ok(Some(update)) => Self::Managed(update.tag().to_string()),
            Ok(None) => Self::Current,
            Err(err) => {
                tracing::warn!("Update check failed: {err:#}");
                Self::Failed("Couldn’t reach GitHub to check for updates.")
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingReconnect {
    pub cluster_id: String,
    pub endpoint: Option<String>,
    pub mtu: Option<u16>,
    #[serde(default)]
    pub game_only_cidrs: Vec<String>,
    pub saved_at_epoch: u64,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn pending_reconnect_path() -> PathBuf {
    hadal_config_dir().join(PENDING_RECONNECT_FILE)
}

pub fn save_pending_reconnect(
    cluster_id: String,
    endpoint: Option<String>,
    mtu: Option<u16>,
    game_only_cidrs: Vec<String>,
) {
    let payload = PendingReconnect {
        cluster_id,
        endpoint,
        mtu,
        game_only_cidrs,
        saved_at_epoch: now_epoch(),
    };
    let path = pending_reconnect_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(&payload) {
        let _ = fs::write(&path, json);
    }
}

pub fn clear_pending_reconnect() {
    let _ = fs::remove_file(pending_reconnect_path());
}

/// Consume and return a recent pre-update VPN connection marker so the restarted `hadal-gui`
/// can seamlessly restore the user's VPN session.
pub fn take_pending_reconnect() -> Option<PendingReconnect> {
    let path = pending_reconnect_path();
    let raw = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let parsed: PendingReconnect = serde_json::from_str(&raw).ok()?;
    if now_epoch().saturating_sub(parsed.saved_at_epoch) <= MAX_PENDING_RECONNECT_AGE_SECS {
        Some(parsed)
    } else {
        None
    }
}

pub fn install_bin_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    hadal_update::eligible_install_dir(&exe)
}

pub fn can_self_update() -> bool {
    install_bin_dir().is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallError {
    Canceled,
    UnsupportedInstall,
    DownloadFailed,
    VerificationFailed,
    PkexecUnavailable,
    ApplyFailed,
}

impl InstallError {
    #[must_use]
    pub fn user_message(self) -> &'static str {
        match self {
            Self::Canceled => "Update canceled.",
            Self::UnsupportedInstall => "Self-update is only supported for local installs.",
            Self::DownloadFailed => "Couldn’t download the update from GitHub.",
            Self::VerificationFailed => "Downloaded update failed verification.",
            Self::PkexecUnavailable => "Couldn’t launch pkexec for administrator authorization.",
            Self::ApplyFailed => "Installing the update failed.",
        }
    }
}

/// Download & verify the release unprivileged, then invoke `pkexec <bin_dir>/hadald apply-update`
/// to swap `/usr/local/bin/{hadal-cli,hadal-gui,hadald}` atomically and restart `hadald.service`.
pub fn install_via_pkexec(
    update: &Update,
    on_authorizing: impl FnOnce(),
) -> Result<PathBuf, InstallError> {
    let bin_dir = install_bin_dir().ok_or(InstallError::UnsupportedInstall)?;
    let hadald_path = bin_dir.join("hadald");

    let staging_dir = tempfile::Builder::new()
        .prefix("hadal-update-")
        .tempdir()
        .map_err(|_| InstallError::DownloadFailed)?;
    let _ = fs::set_permissions(staging_dir.path(), fs::Permissions::from_mode(0o700));

    let archive = update
        .download(staging_dir.path())
        .map_err(|err| {
            tracing::warn!("Update download failed: {err:#}");
            InstallError::DownloadFailed
        })?;
    let sha_hex = update.sha256_hex();

    // Validate archive SHA-256 and all 3 x86-64 ELF members unprivileged BEFORE prompting via pkexec.
    hadal_update::verify_archive_contents(archive.path(), update.tag(), &sha_hex).map_err(
        |err| {
            tracing::warn!("Update archive verification failed: {err:#}");
            InstallError::VerificationFailed
        },
    )?;

    on_authorizing();

    let output = Command::new("pkexec")
        .arg(&hadald_path)
        .args([
            "apply-update",
            "--archive",
        ])
        .arg(archive.path())
        .args(["--tag", update.tag(), "--sha256", &sha_hex, "--bin-dir"])
        .arg(&bin_dir)
        .output()
        .map_err(|err| {
            tracing::warn!("Failed to spawn pkexec: {err}");
            InstallError::PkexecUnavailable
        })?;

    if output.status.success() {
        return Ok(bin_dir);
    }

    // Polkit returns 126 when the user dismisses the auth dialog, 127 when auth fails/no agent.
    match output.status.code() {
        Some(126) => Err(InstallError::Canceled),
        _ => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            tracing::warn!(
                "pkexec apply-update failed (status {:?}): {}",
                output.status.code(),
                stderr.trim()
            );
            Err(InstallError::ApplyFailed)
        }
    }
}

/// Restart `hadal-gui` into the newly swapped binary: prefers `systemctl --user restart` when
/// managed by `hadal-gui.service`, otherwise spawns the new executable detached so caller can quit.
pub fn restart_gui_into(bin_dir: &Path) -> bool {
    let unit_active = Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", "hadal-gui.service"])
        .status()
        .is_ok_and(|s| s.success());
    if unit_active {
        let restarted = Command::new("systemctl")
            .args(["--user", "restart", "--no-block", "hadal-gui.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if restarted {
            return true;
        }
    }

    let new_gui = bin_dir.join("hadal-gui");
    Command::new(new_gui)
        .arg("--show")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}
