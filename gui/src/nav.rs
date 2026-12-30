//! Window navigation: the history behind the back / forward arrows, the sidebar toggle and the
//! application menu (the ≡ button).
//!
//! Claude Desktop: Back / Forward (arbRxbtBkP, PH29MShDiy), Toggle sidebar (The8hwLUFg), and
//! the Electron menu File / View / Window / Help (13-ux-mapping 1.14). Only entries that work
//! here are in the menu.

use crate::sidebar as menus;
use crate::*;

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Entry {
    Thread(String),
    Tab(i32),
    Settings(i32),
    /// A screen of the account section: (provider, account), empty strings for the levels above.
    Account(String, String),
    /// The models of a provider in the account section.
    Models(String),
    /// A combo of the combos section; "" is the one being added.
    Combo(String),
    /// A schedule by its id; "" is the one being added.
    Schedule(String),
    /// The settings of an installed plugin.
    Plugin(String),
    /// A page of the plugin store: (category, plugin), one of them empty.
    Store(String, String),
    /// The reset-credit history of an account (a modal over its screen): (provider, account).
    Modal(String, String),
}

#[derive(Default)]
pub(crate) struct History {
    entries: Vec<Entry>,
    idx: usize,
    /// Set while a back / forward step is being applied.
    navigating: bool,
    /// A thread the step asked the server to open; its ThreadActive must not be recorded again.
    expect: Option<String>,
}

impl History {
    pub(crate) fn visit(&mut self, e: Entry) -> bool {
        if self.navigating {
            return false;
        }
        if let Entry::Thread(id) = &e {
            if self.expect.as_deref() == Some(id) {
                self.expect = None;
                return false;
            }
        }
        if self.entries.get(self.idx) == Some(&e) {
            return false;
        }
        if !self.entries.is_empty() {
            self.entries.truncate(self.idx + 1);
        }
        self.entries.push(e);
        self.idx = self.entries.len() - 1;
        true
    }

    pub(crate) fn can_back(&self) -> bool {
        self.idx > 0
    }

    pub(crate) fn can_forward(&self) -> bool {
        self.idx + 1 < self.entries.len()
    }

    /// Move one step; the entry to show.
    pub(crate) fn step(&mut self, back: bool) -> Option<Entry> {
        if back && self.can_back() {
            self.idx -= 1;
        } else if !back && self.can_forward() {
            self.idx += 1;
        } else {
            return None;
        }
        self.entries.get(self.idx).cloned()
    }
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static HISTORY: RefCell<History> = RefCell::new(History::default());
    /// The history inside the settings dialog (items, levels, the modal); it does not touch HISTORY.
    static DIALOG: RefCell<History> = RefCell::new(History::default());
}

fn dialog_flags(app: &AppWindow) {
    let (b, f) = DIALOG.with(|h| {
        let h = h.borrow();
        (h.can_back(), h.can_forward())
    });
    let s = app.global::<SettingsPageState>();
    s.set_can_back(b);
    s.set_can_forward(f);
}

/// The dialog was opened: a history of its own starts.
pub(crate) fn dialog_reset(app: &AppWindow) {
    DIALOG.with(|h| *h.borrow_mut() = History::default());
    dialog_flags(app);
}

pub(crate) fn dialog_visit(app: &AppWindow, e: Entry) {
    if DIALOG.with(|h| h.borrow_mut().visit(e)) {
        dialog_flags(app);
    }
}

/// The step the dialog is at is the modal of the history.
pub(crate) fn dialog_at_modal() -> bool {
    DIALOG.with(|h| {
        matches!(
            h.borrow().entries.get(h.borrow().idx),
            Some(Entry::Modal(..))
        )
    })
}

pub(crate) fn dialog_go(app: &AppWindow, back: bool) {
    let Some(e) = DIALOG.with(|h| {
        let mut h = h.borrow_mut();
        let e = h.step(back);
        if e.is_some() {
            h.navigating = true;
        }
        e
    }) else {
        return;
    };
    match &e {
        Entry::Settings(section) => {
            crate::accounts_page::close_history_modal(app);
            crate::settings_page::show_section(app, (*section).max(0));
        }
        Entry::Account(provider, account) => {
            crate::accounts_page::close_history_modal(app);
            crate::accounts_page::show_at(app, provider, account);
        }
        Entry::Models(provider) => {
            crate::accounts_page::close_history_modal(app);
            crate::accounts_page::show_models_at(app, provider);
        }
        Entry::Combo(name) => {
            crate::accounts_page::close_history_modal(app);
            crate::combos_page::show_at(app, name);
        }
        Entry::Schedule(id) => {
            crate::accounts_page::close_history_modal(app);
            crate::schedule_page::show_at(app, id);
        }
        Entry::Plugin(id) => {
            crate::settings_page::open_plugins(app);
            crate::plugin_store::show_managed(app, id);
        }
        Entry::Modal(provider, account) => {
            crate::accounts_page::show_at(app, provider, account);
            crate::accounts_page::open_history_modal(app, account);
        }
        _ => {}
    }
    DIALOG.with(|h| h.borrow_mut().navigating = false);
    dialog_flags(app);
}

fn flags(app: &AppWindow) {
    let (b, f) = HISTORY.with(|h| {
        let h = h.borrow();
        (h.can_back(), h.can_forward())
    });
    app.global::<NavState>().set_can_back(b);
    app.global::<NavState>().set_can_forward(f);
}

pub(crate) fn visit(app: &AppWindow, e: Entry) {
    if HISTORY.with(|h| h.borrow_mut().visit(e)) {
        flags(app);
    }
}

fn go(app: &AppWindow, back: bool) {
    let Some(e) = HISTORY.with(|h| {
        let mut h = h.borrow_mut();
        let e = h.step(back);
        if e.is_some() {
            h.navigating = true;
        }
        e
    }) else {
        return;
    };
    let s = app.global::<SettingsPageState>();
    match &e {
        Entry::Thread(id) => {
            s.set_open(false);
            app.global::<Tabs>().set_current(0);
            HISTORY.with(|h| h.borrow_mut().expect = Some(id.clone()));
            if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
                h.send(Command::OpenThread(id.clone()));
            }
        }
        Entry::Tab(i) => {
            s.set_open(false);
            app.global::<Tabs>().invoke_select(*i);
        }
        Entry::Store(category, plugin) => {
            s.set_open(false);
            crate::plugin_store::show_at(app, category, plugin);
        }
        Entry::Modal(..)
        | Entry::Models(_)
        | Entry::Combo(_)
        | Entry::Schedule(_)
        | Entry::Plugin(_) => {}
        Entry::Account(provider, account) => {
            app.global::<Tabs>().set_current(0);
            s.set_open(true);
            crate::accounts_page::show_at(app, provider, account);
        }
        Entry::Settings(section) if *section < 0 => {
            app.global::<Tabs>().set_current(0);
            crate::settings_page::show_home(app);
        }
        Entry::Settings(section) => {
            app.global::<Tabs>().set_current(0);
            s.set_open(true);
            crate::settings_page::show_section(app, *section);
        }
    }
    HISTORY.with(|h| h.borrow_mut().navigating = false);
    flags(app);
}

fn toggle_sidebar(app: &AppWindow) {
    let open = !app.get_sidebar_open();
    app.set_sidebar_open(open);
    // Over a narrow window the list is opened for a moment; that is not how the window is kept.
    if !app.get_compact() {
        crate::settings_page::set_sidebar_open(open);
    }
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let weak = app.as_weak();
    app.global::<NavState>().on_back(move || {
        if let Some(app) = weak.upgrade() {
            go(&app, true);
        }
    });
    let weak = app.as_weak();
    app.global::<NavState>().on_forward(move || {
        if let Some(app) = weak.upgrade() {
            go(&app, false);
        }
    });
    let weak = app.as_weak();
    app.global::<NavState>().on_toggle_sidebar(move || {
        if let Some(app) = weak.upgrade() {
            toggle_sidebar(&app);
        }
    });
    let weak = app.as_weak();
    app.global::<SettingsPageState>().on_forget(move || {
        if let Some(app) = weak.upgrade() {
            dialog_reset(&app);
        }
    });
    let weak = app.as_weak();
    app.global::<NavState>().on_visited_tab(move |i| {
        if let Some(app) = weak.upgrade() {
            visit(&app, Entry::Tab(i));
        }
    });
}

/// The ≡ menu. Group names are disabled rows.
pub(crate) fn app_menu(app: &AppWindow) -> Vec<MenuItem> {
    let it = menus::simple_item;
    let head = |label: &str| {
        let mut m = it("", label, "");
        m.disabled = true;
        m
    };
    let mut items = vec![
        head(&crate::i18n::tr("ファイル")),
        it("app:new", &crate::i18n::tr("新規セッション"), ""),
        it("app:palette", &crate::i18n::tr("コマンドパレット"), ""),
        it("app:settings", &crate::i18n::tr("設定"), ""),
    ];
    // A phone has no windows to size, and its system ends the apps.
    if !crate::platform::PHONE {
        items.push(it("app:quit", &crate::i18n::tr("終了"), ""));
    }
    items.extend([
        menus::separator(),
        head(&crate::i18n::tr("表示")),
        it(
            "app:sidebar",
            &crate::i18n::tr("サイドバーの表示切り替え"),
            "",
        ),
        it("app:panel", &crate::i18n::tr("右パネルの表示切り替え"), ""),
    ]);
    if !crate::platform::PHONE {
        let fullscreen = if app.window().is_fullscreen() {
            crate::i18n::tr("全画面表示を終了")
        } else {
            crate::i18n::tr("全画面表示")
        };
        let maximized = if app.window().is_maximized() {
            crate::i18n::tr("元のサイズに戻す")
        } else {
            crate::i18n::tr("最大化")
        };
        items.extend([
            it("app:fullscreen", &fullscreen, ""),
            menus::separator(),
            head(&crate::i18n::tr("ウィンドウ")),
            it("app:min", &crate::i18n::tr("最小化"), ""),
            it("app:max", &maximized, ""),
        ]);
    }
    items.extend([
        menus::separator(),
        head(&crate::i18n::tr("ヘルプ")),
        it("app:about", &crate::i18n::tr("バージョン情報"), ""),
    ]);
    items
}

/// Menu actions of the ≡ menu. Returns true when the action was ours.
pub(crate) fn menu_pick(app: &AppWindow, action: &str) -> bool {
    let Some(a) = action.strip_prefix("app:") else {
        return false;
    };
    match a {
        "new" => app.global::<AppState>().invoke_new_chat(),
        "palette" => app.global::<PaletteState>().set_open(true),
        "settings" => crate::settings_page::open(app),
        "quit" => {
            let _ = slint::quit_event_loop();
        }
        "sidebar" => toggle_sidebar(app),
        "panel" => app.set_panel_open(!app.get_panel_open()),
        "fullscreen" => app.window().set_fullscreen(!app.window().is_fullscreen()),
        "min" => app.window().set_minimized(true),
        "max" => app.window().set_maximized(!app.window().is_maximized()),
        "about" => crate::settings_page::open_about(app),
        t if t.starts_with("tab:") => {
            let i: i32 = t[4..].parse().unwrap_or(0);
            app.global::<SettingsPageState>().set_open(false);
            app.global::<Tabs>().invoke_select(i);
        }
        _ => return false,
    }
    true
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    HISTORY.with(|h| *h.borrow_mut() = History::default());
    flags(app);
}
