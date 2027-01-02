// Release builds open no console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analytics;
mod assets;
mod backend;
use backend::BackendExt as _;
mod commands;
mod connect;
mod data_transfer;
mod editor;
mod external;
mod files;
mod http;
mod i18n;
mod instance;
mod keys;
mod manage;
mod model;
mod settings;
mod shell;
mod system_terminal;
mod terminal;
mod theme;
mod tunnels;
mod ui;
mod updates;

fn main() {
    // Release builds keep dependencies at warn: some quote endpoints or certificate names. russh
    // quotes requests of the server, whose text never goes to the log.
    let default = if cfg!(debug_assertions) {
        "info,russh=error"
    } else {
        "warn,russh=error,carapace_core=info,carapace_app=info"
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(default)).init();

    // Before anything reads or writes the app home. Held until the process ends.
    let _instance = match instance::claim() {
        instance::Start::Run(lock) => lock,
        instance::Start::AlreadyOpen(home) => {
            log::warn!("Carapace is already open on this app home");
            instance::say_already_open(&home);
            return;
        }
    };

    let backend = match backend::Backend::start() {
        Ok(backend) => backend,
        Err(e) => {
            log::error!("cannot start: {e}");
            std::process::exit(1);
        }
    };

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        // A single-window app with no menu bar: on macOS the default would leave it running,
        // windowless, with no way to quit.
        .with_quit_mode(gpui_kit::QuitMode::LastWindowClosed)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_global(backend);
            settings::init(cx);
            i18n::init(cx);
            theme::init(cx);
            model::init(cx);
            connect::init(cx);
            shell::init(cx);
            terminal::init(cx);
            commands::init(cx);
            files::init(cx);
            http::init(cx);
            tunnels::init(cx);
            editor::init(cx);
            external::init(cx);
            updates::init(cx);
            cx.backend().start_background();
            cx.on_app_quit(|cx| {
                cx.backend().exit_tasks();
                async {}
            })
            .detach();
            // Asked once the main window is up, never stacked on its first render.
            cx.observe_new::<shell::Shell>(|_, window, cx| {
                if let Some(window) = window {
                    window.defer(cx, analytics::init);
                }
            })
            .detach();
            shell::open_main_window(cx);
        });
}
