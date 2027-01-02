//! The GUI: the desktop program (main.rs) and the Android app (`android_main`) run the same window.

// Above the modules, so that all of them use it instead of the standard one.
#[cfg(target_os = "android")]
#[macro_use]
mod one_key;

mod about_page;
mod accounts_page;
mod attach;
mod callbacks;
mod cards;
mod chat_actions;
mod chat_cmds;
mod chat_md;
mod client;
mod coding;
mod combos_page;
mod compare;
mod connector_icons;
mod debate_live;
mod diff_rows;
mod discovery;
mod errmsg;
mod events;
mod git_panel;
mod gui_prefs;
mod highlight;
// The server finds its data folder with the same code.
#[path = "../../core/src/home.rs"]
mod home;
mod hosts;
mod i18n;
mod import_page;
mod markdown;
mod metrics;
mod mock_data;
mod model_field;
mod model_init;
mod model_limit;
mod models_enrich;
mod nav;
mod operations_page;
mod os_notify;
mod palette;
mod panel_data;
mod platform;
mod plugin_store;
mod plugin_waiting;
mod projects;
mod prompts;
mod refused_model;
mod reply;
mod schedule_page;
mod settings_github;
mod settings_mcp;
mod settings_page;
mod settings_phone;
mod settings_plugin_options;
mod settings_plugins;
mod settings_remote;
mod settings_roles;
mod side_panel;
mod sidebar;
mod signin_watch;
mod snapshot;
mod state;
mod stream;
mod tabs;
mod thread_stats;
#[cfg(test)]
mod ui_tests;
mod view;
#[cfg(not(target_os = "android"))]
mod window_fit;

use client::{Command, Config, Decision, Event, Level, ModelInfo, Msg, Perm, Settings, ThreadInfo};
use discovery::{Outcome, Prefs};
use slint::ComponentHandle;
use slint::{Model, ModelRc, SharedString, VecModel};
use state::*;
use std::cell::RefCell;
use std::rc::Rc;
use view::*;
use window::*;

// Private, so that the compiler leaves out what nothing uses of the window's generated code.
mod window {
    slint::include_modules!();
}

/// The entry point of the Android app (gui/android/). The system runs it in the app's process.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    platform::start(&android);
    slint::android::init(android).unwrap();
    run();
    // The activity is gone. Slint's event loop starts once per process, so the process ends too:
    // the next start of the app gets a new one. `_exit`, because the exit handlers would take down what
    // the system's drawing threads still use.
    // SAFETY: nothing of this process is used afterwards; the files are written when they are saved.
    unsafe { libc::_exit(0) }
}

pub fn run() {
    home::take_named();
    let app = AppWindow::new().unwrap();
    app.set_development(!platform::PHONE && home::separate());
    show_language(&app, &i18n::start_language());
    app.global::<Theme>().set_touch(platform::PHONE);
    app.global::<AppState>()
        .set_messages(ModelRc::from(Rc::new(VecModel::<Message>::default())));
    app.global::<AppState>()
        .set_approvals(ModelRc::from(Rc::new(VecModel::<Approval>::default())));
    app.global::<AppState>()
        .set_projects(ModelRc::from(Rc::new(VecModel::<ProjectItem>::default())));
    STATE.with(|s| {
        {
            let mut st = s.borrow_mut();
            st.prefs = discovery::load_prefs();
            st.favorites = gui_prefs::load_favorites();
            st.use_filter = gui_prefs::load_model_sort()
                .filter(|u| models_enrich::SORTS.iter().any(|s| s.0 == Some(u.as_str())));
        }
        refresh_pickers(&app, &s.borrow());
        refresh_discovery(&app, &s.borrow());
    });

    // Default: start `inocode app-server --listen stdio://` as a child process.
    // INOCODE_WS_URL connects to an already running app-server over WebSocket instead;
    // clicking the connection status in the top bar switches between the two.
    let ws_url = std::env::var("INOCODE_WS_URL").ok();
    let cfg = Config {
        use_stdio: ws_url.is_none()
            && std::env::var("INOCODE_STDIO")
                .map(|v| v != "0")
                .unwrap_or(true),
        ws_url: ws_url.unwrap_or_else(|| "ws://127.0.0.1:8765".into()),
        stdio_program: std::env::var("INOCODE_BIN").unwrap_or_default(),
        host: hosts::current(),
    };

    // The state is only touched on the UI thread; events cross over via invoke_from_event_loop.
    let weak = app.as_weak();
    let handle = Rc::new(client::spawn(cfg, move |event| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = weak.upgrade().filter(|_| !hosts::stale(&event)) {
                TAB_HOST.with(|h| {
                    if let Some(host) = h.borrow().as_ref() {
                        tabs::event(&app, host, &event);
                    }
                });
                STATE.with(|s| events::apply(&app, s, event));
            }
        });
    }));
    // The first thread starts in the folder that was used last, not where the app was launched.
    if let Some(cwd) = gui_prefs::load_last_cwd() {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.settings.cwd = Some(cwd);
            handle.send(Command::SetSettings(Box::new(st.settings.clone())));
        });
    }
    let host = tabs::Host::new(handle.clone());
    tabs::install(&app, &host);
    mock_data::install(&app);
    TAB_HOST.with(|h| *h.borrow_mut() = Some(host));

    callbacks::register(&app, &handle);
    snapshot::install(&app);
    settings_page::init(&app);
    import_page::install(&app);
    refused_model::install(&app);
    model_limit::install(&app);
    schedule_page::install(&app);
    operations_page::install(&app);
    about_page::install(&app);
    model_field::install(&app);
    combos_page::install(&app);
    hosts::install(&app, &handle);
    #[cfg(not(target_os = "android"))]
    window_fit::install(&app);
    #[cfg(target_os = "android")]
    platform::install_back(&app);
    app.run().unwrap();
    // Closing the window: stop the client so the app-server child it started exits too.
    handle.shutdown();
}

/// Shows the screen in the language `code` and with its fonts.
pub(crate) fn show_language(app: &AppWindow, code: &str) {
    // Texts Rust wrote into the window before the switch stay in the old language; these
    // fixed ones are swapped, and the session list is asked for again.
    const SHOWN: [&str; 3] = ["接続済み", "(無題)", "新しいセッション"];
    let before: Vec<String> = SHOWN.iter().map(|t| i18n::tr(t)).collect();
    i18n::set_language(code);
    let state = app.global::<AppState>();
    for (text, old) in SHOWN.iter().zip(&before) {
        if state.get_status() == old.as_str() {
            state.set_status(i18n::tr(text).into());
        }
        if state.get_session_title() == old.as_str() {
            state.set_session_title(i18n::tr(text).into());
        }
    }
    sidebar::refresh();
    let theme = app.global::<Theme>();
    theme.set_font_sans(i18n::sans_font(code).into());
    theme.set_font_mono(i18n::mono_font().into());
    if !cfg!(any(windows, target_os = "macos")) {
        theme.set_font_serif("".into());
    }
}
