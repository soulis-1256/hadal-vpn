use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::{Parser, Subcommand};
use hadal_core::{DEFAULT_SOCKET_PATH, DEFAULT_WG_IFACE};
use hadald::daemon::{run_daemon, DaemonConfig};
use hadald::net::dns::DnsMode;

#[derive(Parser)]
#[command(
    name = "hadald",
    version,
    about = "Hadal VPN privileged Linux network daemon"
)]
struct Args {
    #[command(subcommand)]
    command: Option<DaemonCommand>,

    /// Unix domain socket path for CLI & GUI IPC
    #[arg(long, env = "HADALD_SOCKET", default_value = DEFAULT_SOCKET_PATH)]
    socket: PathBuf,

    /// Directory for temporary runtime backups/state
    #[arg(long, env = "HADALD_STATE_DIR", default_value = "/run/hadald")]
    state_dir: PathBuf,

    /// Optional persistent directory (e.g. /var/lib/hadald) for boot-time killswitch state
    #[arg(long, env = "HADALD_PERSISTENT_STATE_DIR")]
    persistent_state_dir: Option<PathBuf>,

    /// Kernel WireGuard interface name
    #[arg(long, env = "HADALD_IFACE", default_value = DEFAULT_WG_IFACE)]
    iface: String,

    /// DNS backend: auto (systemd-resolved if present), resolved (D-Bus), or resolv-conf
    #[arg(long, env = "HADALD_DNS_MODE", value_enum, default_value_t = DnsMode::Auto)]
    dns_mode: DnsMode,

    /// Path to resolv.conf when using resolv-conf DNS mode (useful in netns tests)
    #[arg(long, env = "HADALD_RESOLV_CONF", default_value = "/etc/resolv.conf")]
    resolv_conf: PathBuf,

    /// Unix group allowed to connect to the IPC socket without root
    #[arg(long, env = "HADALD_GROUP", default_value = "network")]
    group: String,
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Atomically verify and install a staged release archive into a local bin dir (invoked via pkexec)
    ApplyUpdate {
        /// Path to the downloaded release `.tar.gz` archive
        #[arg(long)]
        archive: PathBuf,
        /// Expected release tag (e.g. `v0.7.0`)
        #[arg(long)]
        tag: String,
        /// Expected SHA-256 hex digest of the release archive
        #[arg(long)]
        sha256: String,
        /// Target binary installation directory (e.g. `/usr/local/bin`)
        #[arg(long, default_value = "/usr/local/bin")]
        bin_dir: PathBuf,
        /// Skip restarting `hadald.service` after swapping binaries
        #[arg(long)]
        no_restart: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();

    if let Some(DaemonCommand::ApplyUpdate {
        archive,
        tag,
        sha256,
        bin_dir,
        no_restart,
    }) = args.command
    {
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("hadald apply-update must be run as root (via pkexec)");
            return ExitCode::FAILURE;
        }
        if let Err(err) = hadal_update::apply_staged_update(&archive, &tag, &sha256, &bin_dir) {
            eprintln!("Failed to apply update {tag}: {err:#}");
            return ExitCode::FAILURE;
        }
        if !no_restart && PathBuf::from("/run/systemd/system").is_dir() {
            let _ = Command::new("systemctl")
                .args(["restart", "--no-block", "hadald.service"])
                .status();
        }
        return ExitCode::SUCCESS;
    }

    match run_daemon(DaemonConfig {
        socket_path: args.socket,
        state_dir: args.state_dir,
        persistent_state_dir: args.persistent_state_dir,
        iface: args.iface,
        dns_mode: args.dns_mode,
        resolv_conf_path: args.resolv_conf,
        socket_group: args.group,
    })
    .await
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("hadald error: {err}");
            ExitCode::FAILURE
        }
    }
}
