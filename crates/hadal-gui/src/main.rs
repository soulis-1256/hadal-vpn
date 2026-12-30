//! Hadal VPN native GPUI desktop tray popover application.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, AppContext, Entity, MenuItem, QuitMode};
use hadal_core::{HadalClient, TunnelState};
use tracing::{error, warn};
use tracing_subscriber::EnvFilter;

use hadal_gui_lib::assets::{HadalAssets, register_bundled_fonts};
use hadal_gui_lib::backend::{
    HadalAccountApi, SystemSettingsAndSplitBackend, UnixDaemonBridge,
};
use hadal_gui_lib::demo::{DemoPreset, build_demo_store};
use hadal_gui_lib::hyprland;
use hadal_gui_lib::notifications::{DbusSniWatcherChecker, FreedesktopNotifier};
use hadal_gui_lib::state::{AppController, AppServices};
use hadal_gui_lib::store::{AsyncUiEvent, GpuiStatusEmitter, HadalStore, spawn_store_pump};
use hadal_gui_lib::theme::apply_palette;
use hadal_gui_lib::tray::{
    GpuiTrayUpdater, TrayDisconnect, TrayGamingConnect, TrayQuickConnect, TrayQuit, TrayToggle,
    format_tray_label, install_tray, spawn_deferred_tray_registration,
};
use hadal_gui_lib::windows::WindowController;

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("hadal_gui=info,warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

fn build_tray_menu(store: &Entity<HadalStore>, cx: &App) -> Vec<MenuItem> {
    let env = &store.read(cx).daemon;
    let summary = if env.reachable {
        format_tray_label(&env.status)
    } else {
        "Daemon offline".to_string()
    };
    let disconnect_label = if env.status.state == TunnelState::KillswitchLocked {
        "Unlock Killswitch"
    } else {
        "Disconnect"
    };

    vec![
        MenuItem::action(format!("Hadal VPN · {summary}"), TrayToggle),
        MenuItem::separator(),
        MenuItem::action("Quick Connect", TrayQuickConnect),
        MenuItem::action("Connect Fastest · Gaming", TrayGamingConnect),
        MenuItem::action(disconnect_label, TrayDisconnect),
        MenuItem::separator(),
        MenuItem::action("Show / Hide Window", TrayToggle),
        MenuItem::action("Quit Hadal VPN", TrayQuit),
    ]
}

fn parse_screenshot_demo_arg(args: &[String]) -> Result<Option<DemoPreset>, String> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if let Some(val) = arg.strip_prefix("--screenshot-demo=") {
            return DemoPreset::parse(val)
                .map(Some)
                .ok_or_else(|| format!("unknown --screenshot-demo preset: {val}"));
        }
        if arg == "--screenshot-demo" {
            let val = iter
                .next()
                .ok_or_else(|| "--screenshot-demo requires a preset name".to_string())?;
            return DemoPreset::parse(val)
                .map(Some)
                .ok_or_else(|| format!("unknown --screenshot-demo preset: {val}"));
        }
    }
    Ok(None)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "--version" || a == "-V") {
        println!("hadal-gui {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    init_tracing();

    let demo_preset = match parse_screenshot_demo_arg(&args) {
        Ok(p) => p,
        Err(msg) => {
            error!("{msg} (valid presets: {})", DemoPreset::ALL_NAMES.join(", "));
            return ExitCode::FAILURE;
        }
    };

    let show_on_launch = args.iter().skip(1).any(|arg| arg == "--show");

    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        error!("failed to create Tokio runtime");
        return ExitCode::FAILURE;
    };
    let tokio_handle = runtime.handle().clone();

    if let Some(preset) = demo_preset {
        let (async_tx, _async_rx) = tokio::sync::mpsc::unbounded_channel::<AsyncUiEvent>();
        let app = gpui_platform::application()
            .with_assets(HadalAssets)
            .with_quit_mode(QuitMode::Explicit);
        let tokio_run = tokio_handle.clone();
        app.run(move |cx: &mut App| {
            gpui_component::init(cx);
            register_bundled_fonts(cx);
            let store = cx.new(|_| build_demo_store(preset, tokio_run.clone(), async_tx.clone()));
            apply_palette(store.read(cx).is_dark(), &store.read(cx).theme(), cx);
            WindowController::init(store, cx);
            WindowController::show(false, cx);
        });
        runtime.shutdown_timeout(Duration::from_millis(250));
        return ExitCode::SUCCESS;
    }

    let (async_tx, async_rx) = tokio::sync::mpsc::unbounded_channel::<AsyncUiEvent>();

    let client = Arc::new(HadalClient::new());
    let controller = Arc::new(AppController::new(AppServices {
        account: Arc::new(HadalAccountApi::new(client.clone())),
        daemon: Arc::new(UnixDaemonBridge::new(client)),
        settings_split: Arc::new(SystemSettingsAndSplitBackend),
        notifier_transport: Arc::new(FreedesktopNotifier),
        tray: Arc::new(GpuiTrayUpdater::new(async_tx.clone())),
        emitter: Arc::new(GpuiStatusEmitter::new(async_tx.clone())),
    }));

    // Keep Hyprland popover rules installed across config reloads.
    hyprland::spawn_rule_watcher(&tokio_handle);

    // Background 2s daemon poll loop.
    let poll_ctrl = controller.clone();
    tokio_handle.spawn(async move {
        loop {
            poll_ctrl.poll_once().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // Startup auto-connect retry loop (respects `AppSettings::auto_connect` and `boot_locked`).
    let auto_ctrl = controller.clone();
    tokio_handle.spawn(async move {
        const RETRY_DELAYS_SECS: &[u64] = &[0, 1, 2, 2, 2, 3, 4, 5, 8, 12, 20];
        for (attempt, &delay) in RETRY_DELAYS_SECS.iter().enumerate() {
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            match auto_ctrl.run_startup_auto_connect().await {
                Ok(_) => break,
                Err(err) => {
                    warn!("Startup auto-connect attempt {} failed ({err})", attempt + 1);
                }
            }
        }
    });

    let app = gpui_platform::application()
        .with_assets(HadalAssets)
        .with_quit_mode(QuitMode::Explicit);

    let ctrl_run = controller.clone();
    let tokio_run = tokio_handle.clone();
    let tx_run = async_tx.clone();

    app.run(move |cx: &mut App| {
        gpui_component::init(cx);
        register_bundled_fonts(cx);

        let store = cx.new(|_| {
            HadalStore::new(ctrl_run.clone(), tokio_run.clone(), tx_run.clone())
        });
        apply_palette(store.read(cx).is_dark(), &store.read(cx).theme(), cx);
        WindowController::init(store.clone(), cx);

        // Bind global tray actions.
        cx.on_action(|_: &TrayToggle, cx| {
            WindowController::toggle(true, cx);
        });
        let ctrl_quick = ctrl_run.clone();
        let tokio_quick = tokio_run.clone();
        cx.on_action(move |_: &TrayQuickConnect, _cx| {
            let ctrl = ctrl_quick.clone();
            tokio_quick.spawn(async move {
                let _ = ctrl.quick_connect().await;
            });
        });
        let ctrl_gaming = ctrl_run.clone();
        let tokio_gaming = tokio_run.clone();
        cx.on_action(move |_: &TrayGamingConnect, _cx| {
            let ctrl = ctrl_gaming.clone();
            tokio_gaming.spawn(async move {
                let _ = ctrl.gaming_quick_connect().await;
            });
        });
        let store_disc = store.clone();
        cx.on_action(move |_: &TrayDisconnect, cx| {
            if store_disc.read(cx).daemon.status.state == TunnelState::KillswitchLocked {
                store_disc.update(cx, HadalStore::request_killswitch_change);
                WindowController::show(true, cx);
            } else {
                store_disc.update(cx, |s, cx| {
                    s.disconnect(s.effective_killswitch_checked(), cx);
                });
            }
        });
        cx.on_action(|_: &TrayQuit, cx| {
            cx.quit();
        });

        let store_tray = store.clone();
        let try_install_tray = move |cx: &mut App| -> bool {
            let (init_state, init_theme) = {
                let s = store_tray.read(cx);
                (s.daemon.status.state, s.theme())
            };
            let st_menu = store_tray.clone();
            install_tray(init_state, &init_theme, cx, move |cx| {
                build_tray_menu(&st_menu, cx)
            })
        };

        let tray_ok = try_install_tray(cx);
        if !tray_ok {
            spawn_deferred_tray_registration(
                &tokio_run,
                tx_run.clone(),
                Arc::new(DbusSniWatcherChecker),
            );
        }

        spawn_store_pump(store.clone(), async_rx, try_install_tray, cx);
        store.update(cx, |s, _| s.bootstrap_initial());

        // Show immediately if invoked with `--show`, or if no system tray is available yet.
        if show_on_launch || !tray_ok {
            WindowController::show(false, cx);
        }
    });

    runtime.shutdown_timeout(Duration::from_millis(250));
    ExitCode::SUCCESS
}
