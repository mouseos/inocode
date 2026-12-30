//! The one settings page (gear, account menu, ≡ menu).
//!
//! Layout follows Claude Desktop (left list in groups, content on the right); the items and
//! what they do follow Codex Desktop (ref/docs/18-settings-official.md). Only items that work
//! here are shown. InoCode's own features are in their own group at the end.
//!
//! Official: config/read, config/value/write (sandbox_mode, model_verbosity,
//! model_reasoning_summary), memory/reset, modelProvider/list, hooks/list, skills/*,
//! mcpServerStatus/list, thread/list (archived), account/rateLimits/read, account/read,
//! account/login/start (apiKey), account/logout.

use crate::gui_prefs::{self, Prefs, Shortcut};
use crate::state::*;
use crate::*;
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq)]
enum S {
    Head,
    General,
    Config,
    Personal,
    Shortcuts,
    Archive,
    Account,
    Combos,
    Hooks,
    Remote,
    Phone,
    GitHub,
    Schedules,
    Operations,
    Plugins,
    Skills,
    Mcp,
    Inocode,
    Roles,
    Stats,
    Import,
    Language,
    About,
}

fn nav() -> Vec<(S, String)> {
    let mut nav = vec![
        (S::Head, crate::i18n::tr("環境設定")),
        (S::General, crate::i18n::tr("一般")),
        (S::Config, crate::i18n::tr("構成")),
        (S::Personal, crate::i18n::tr("パーソナライズ")),
        (S::Shortcuts, crate::i18n::tr("キーボードショートカット")),
        (S::Archive, crate::i18n::tr("アーカイブ済みチャット")),
        (S::Account, crate::i18n::tr("プロバイダー")),
        (S::Combos, crate::i18n::tr("コンボ")),
        (S::Head, crate::i18n::tr("このコンピューター")),
        (S::Hooks, crate::i18n::tr("フック")),
        (S::Remote, crate::i18n::tr("リモート接続")),
        (S::GitHub, crate::i18n::tr("GitHub 同期")),
        (S::Schedules, crate::i18n::tr("定期実行")),
        (S::Operations, crate::i18n::tr("操作の履歴")),
        (S::Head, crate::i18n::tr("連携")),
        (S::Plugins, crate::i18n::tr("プラグイン")),
        (S::Skills, crate::i18n::tr("スキル")),
        (S::Mcp, crate::i18n::tr("MCP サーバー")),
        (S::Head, "InoCode".to_string()),
        (S::Inocode, "InoCode".to_string()),
        (S::Roles, crate::i18n::tr("役割")),
        (S::Stats, crate::i18n::tr("統計")),
        (S::Import, crate::i18n::tr("履歴のインポート")),
        (S::Head, crate::i18n::tr("アプリ")),
        (S::Language, crate::i18n::tr("言語")),
        (S::About, crate::i18n::tr("このアプリについて")),
    ];
    if crate::platform::PHONE {
        let at = nav.iter().position(|(s, _)| *s == S::Hooks).unwrap_or(1);
        nav.insert(at, (S::Phone, crate::i18n::tr("このスマホ")));
        nav[at - 1].1 = crate::i18n::tr("このデバイス");
    }
    // The page only turns the sandbox on, and a phone has none.
    if crate::hosts::on_this_phone() {
        nav.retain(|(section, _)| *section != S::Config);
    }
    nav
}

fn glyph_of(s: S) -> &'static str {
    match s {
        S::General => "\u{e8b8}",
        S::Config => "\u{e429}",
        S::Personal => "\u{e7fd}",
        S::Shortcuts => "\u{e312}",
        S::Archive => "\u{e149}",
        S::Account => "\u{e875}",
        S::Combos => "\u{e53b}",
        S::Hooks => "\u{e86f}",
        S::Remote => "\u{e30a}",
        S::Phone => "\u{e325}",
        S::GitHub => "\u{e627}",
        S::Schedules => "\u{e8b5}",
        S::Operations => "\u{e889}",
        S::Plugins => "\u{e1bd}",
        S::Skills => "\u{e87b}",
        S::Mcp => "\u{e9f4}",
        S::Inocode => "\u{e1b1}",
        S::Roles => "\u{e7ef}",
        S::Stats => "\u{e4fc}",
        S::Import => "\u{e2c4}",
        S::Language => "\u{e894}",
        S::About => "\u{e88e}",
        _ => "",
    }
}

/// The list of sections on the left, kept to those whose name has `filter` in it.
fn show_nav(app: &AppWindow, filter: &str) {
    let q = filter.trim().to_lowercase();
    let all = nav();
    let mut items: Vec<NavItem> = Vec::new();
    let mut head: Option<NavItem> = None;
    for (i, (sec, label)) in all.iter().enumerate() {
        if *sec == S::Head {
            head = Some(NavItem {
                label: label.as_str().into(),
                heading: true,
                index: i as i32,
                glyph: "".into(),
            });
            continue;
        }
        if !q.is_empty() && !label.to_lowercase().contains(&q) {
            continue;
        }
        if let Some(h) = head.take() {
            items.push(h);
        }
        items.push(NavItem {
            label: label.as_str().into(),
            heading: false,
            index: i as i32,
            glyph: glyph_of(*sec).into(),
        });
    }
    app.global::<SettingsPageState>()
        .set_sections(ModelRc::from(Rc::new(VecModel::from(items))));
}

fn index_of(s: S) -> i32 {
    nav().iter().position(|(x, _)| *x == s).unwrap_or(1) as i32
}

const SCHEMES: [&str; 3] = [
    crate::i18n::mark("システム"),
    crate::i18n::mark("ライト"),
    crate::i18n::mark("ダーク"),
];

/// A setting's key, its label and its choices (value, label).
type Setting = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// The settings that only the Responses API (OpenAI) reads: Claude's adapter drops text.verbosity
/// and reasoning.summary (codex-rs client.rs build_responses_request, codex-api wire.rs). They
/// are on the OpenAI provider's screen, not in the general list.
pub(crate) const OPENAI_SETTINGS: [Setting; 2] = [
    (
        "model_verbosity",
        crate::i18n::mark("出力の詳細度"),
        &[
            (crate::i18n::mark("低"), "low"),
            (crate::i18n::mark("中"), "medium"),
            (crate::i18n::mark("高"), "high"),
        ],
    ),
    (
        "model_reasoning_summary",
        crate::i18n::mark("推論の概要"),
        &[
            (crate::i18n::mark("自動"), "auto"),
            (crate::i18n::mark("簡潔"), "concise"),
            (crate::i18n::mark("詳細"), "detailed"),
            (crate::i18n::mark("なし"), "none"),
        ],
    ),
];

/// Codex: follow-up behavior (desktop.followUpQueueMode).
const FOLLOW_UP: [(&str, &str); 2] = [
    (crate::i18n::mark("キューに追加"), "queue"),
    (crate::i18n::mark("今すぐ反映"), "steer"),
];

#[derive(Default)]
struct Data {
    config: Value,
    section: usize,
    /// An API key typed for the pool, kept only until the answer arrives (fallback to the plain login).
    pending_key: Option<String>,
    /// Providers from inocode/providers/list: (id, name, auth kinds, account count).
    providers: Vec<(String, String, Vec<String>, i64)>,
    /// The sign-in in progress (Claude): its id, to complete it with the pasted code.
    login_id: Option<String>,
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static PREFS: RefCell<Prefs> = RefCell::new(Prefs::default());
    static DATA: RefCell<Data> = RefCell::new(Data::default());
    /// The folder whose AGENTS.md is on the page.
    static AGENTS: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// A command to the client (a new session, a message), for the screens of this page.
pub(crate) fn send(cmd: Command) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(cmd);
    }
}

pub(crate) fn rpc(tag: &str, method: &str, params: Value) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: tag.to_string(),
            method: method.to_string(),
            params,
        });
    }
}

pub(crate) fn row(id: &str, title: &str, desc: &str, value: &str, kind: i32, on: bool) -> SRow {
    SRow {
        id: id.into(),
        title: title.into(),
        desc: desc.into(),
        value: value.into(),
        kind,
        on,
        opts: ModelRc::from(Rc::new(VecModel::<SharedString>::default())),
        cur: 0,
        icon: Default::default(),
        badge: Default::default(),
    }
}

/// The same row with a description under its title.
fn described(mut r: SRow, desc: &str) -> SRow {
    r.desc = desc.into();
    r
}

pub(crate) fn choice(id: &str, title: &str, value: &str, opts: Vec<String>) -> SRow {
    let few = opts.len() <= 3 && opts.iter().map(|o| o.chars().count()).sum::<usize>() <= 12;
    let mut r = row(id, title, "", value, if few { 7 } else { 3 }, false);
    r.cur = opts.iter().position(|o| o == value).unwrap_or(0) as i32;
    r.opts = strings(opts);
    r
}

/// Reads the MCP page again when it is the one that is open.
pub(crate) fn refresh_mcp(app: &AppWindow) {
    if mcp_shown(app) {
        crate::settings_mcp::start();
    }
}

/// Whether the MCP servers page is the one open.
pub(crate) fn mcp_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::Mcp)
}

/// Whether the page of the GitHub repository is the one open.
pub(crate) fn github_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::GitHub)
}

/// Whether the page of the schedules is the one open.
pub(crate) fn schedules_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::Schedules)
}

/// Whether the page of the phone the window runs on is the one open.
pub(crate) fn phone_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::Phone)
}

/// Whether the page of remote access is the one open.
pub(crate) fn remote_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::Remote)
}

/// Another connection: whether this window started the server at its end.
pub(crate) fn own_server(app: &AppWindow, own: bool) {
    crate::settings_remote::own_server(own);
    if remote_shown(app) {
        crate::settings_remote::read();
    }
}

/// Whether the plugins page is the one open.
pub(crate) fn plugins_shown(app: &AppWindow) -> bool {
    let (open, section) = (
        app.global::<SettingsPageState>().get_open(),
        DATA.with(|d| d.borrow().section),
    );
    open && nav().get(section).map(|s| s.0) == Some(S::Plugins)
}

/// Opens the settings at the installed plugins.
pub(crate) fn open_plugins(app: &AppWindow) {
    begin_dialog(app);
    load(app, index_of(S::Plugins));
}

/// Opens the settings at the MCP servers.
pub(crate) fn open_mcp(app: &AppWindow) {
    begin_dialog(app);
    load(app, index_of(S::Mcp));
}

pub(crate) fn set_rows(app: &AppWindow, rows: Vec<SRow>) {
    let s = app.global::<SettingsPageState>();
    // A heading row (kind 6) starts the next group of the screen.
    let mut groups: Vec<SGroup> = Vec::new();
    let mut cur: Vec<SRow> = Vec::new();
    let mut title = SharedString::default();
    for r in rows.iter().cloned() {
        if r.kind == 6 {
            if !cur.is_empty() {
                groups.push(SGroup {
                    title: title.clone(),
                    rows: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))),
                });
            }
            title = r.title;
        } else {
            cur.push(r);
        }
    }
    if !cur.is_empty() {
        groups.push(SGroup {
            title,
            rows: ModelRc::from(Rc::new(VecModel::from(cur))),
        });
    }
    s.set_groups(ModelRc::from(Rc::new(VecModel::from(groups))));
    s.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    s.set_loading(false);
}

fn note(app: &AppWindow, text: &str) {
    app.global::<SettingsPageState>()
        .set_login_note(text.into());
}

/// Called once at start: restore the saved scheme, sidebar state and shortcuts.
pub(crate) fn init(app: &AppWindow) {
    let prefs = gui_prefs::load();
    gui_prefs::apply(app, &prefs);
    PREFS.with(|p| *p.borrow_mut() = prefs);
}

/// Once the server is ready: read the settings the GUI itself honours.
pub(crate) fn boot() {
    crate::about_page::boot();
    rpc(
        "spage.boot",
        "config/read",
        json!({ "includeLayers": false }),
    );
}

pub(crate) fn lookup<'a>(config: &'a Value, key: &str) -> Option<&'a Value> {
    let mut v = config;
    for part in key.split('.') {
        v = v.get(part)?;
    }
    Some(v).filter(|v| !v.is_null())
}

fn remember(update: impl FnOnce(&mut Prefs)) {
    PREFS.with(|p| {
        let mut p = p.borrow_mut();
        update(&mut p);
        gui_prefs::save(&p);
    });
}

pub(crate) fn set_sidebar_open(open: bool) {
    remember(|p| p.sidebar_open = open);
}

/// Show the account page (used by the sign-in entries).
pub(crate) fn show_accounts(app: &AppWindow) {
    load(app, index_of(S::Account));
}

/// Show the list of the combos.
pub(crate) fn show_combos(app: &AppWindow) {
    load(app, index_of(S::Combos));
}

/// Show the list of the schedules.
pub(crate) fn show_schedules(app: &AppWindow) {
    load(app, index_of(S::Schedules));
}

pub(crate) fn open(app: &AppWindow) {
    show_home(app);
}

/// Open the dialog; one that was closed starts a history of its own.
pub(crate) fn begin_dialog(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    if !s.get_open() {
        crate::nav::dialog_reset(app);
    }
    s.set_detail(true);
    s.set_open(true);
}

/// The list of the sections (the first screen of the settings).
pub(crate) fn show_home(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    begin_dialog(app);
    s.set_detail(false);
    let cur = s.get_section();
    load(app, if cur <= 0 { index_of(S::General) } else { cur });
}

/// The usage is on the providers' screens (the bars of each level).
pub(crate) fn open_usage(app: &AppWindow) {
    begin_dialog(app);
    load(app, index_of(S::Account));
}

/// Makes the list of sections and the open section again, in the screen's new language.
pub(crate) fn relabel(app: &AppWindow) {
    show_nav(app, "");
    load(app, app.global::<SettingsPageState>().get_section());
}

/// The version, license and update check (the ≡ menu's "バージョン情報").
pub(crate) fn open_about(app: &AppWindow) {
    begin_dialog(app);
    load(app, index_of(S::About));
}

/// Show a section without recording a history step (used by back / forward).
pub(crate) fn show_section(app: &AppWindow, section: i32) {
    load(app, section);
}

/// The project folder of the open thread: the engine reads its AGENTS.md.
fn agents_folder() -> Option<String> {
    crate::state::STATE.with(|s| {
        let st = s.borrow();
        st.threads
            .iter()
            .find(|t| t.id == st.active)
            .map(|t| t.cwd.clone())
            .filter(|c| !c.is_empty())
    })
}

/// Open a URL in the default browser (the sign-in page).
pub(crate) fn open_url(url: &str) {
    // The mock mode answers with a fake address: do not open it.
    if std::env::var("INOCODE_GUI_MOCK")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
    {
        return;
    }
    crate::platform::open(url);
}

pub(crate) fn provider_name(id: &str) -> String {
    DATA.with(|d| {
        d.borrow()
            .providers
            .iter()
            .find(|p| p.0 == id)
            .map(|p| p.1.clone())
    })
    .unwrap_or_else(|| match id {
        "claude" => "Claude".to_string(),
        "deepai" => "DeepAI".to_string(),
        "muse" => "Muse".to_string(),
        crate::combos_page::PROVIDER => crate::i18n::tr("コンボ"),
        "openai" | "" => "OpenAI".to_string(),
        other => other.to_string(),
    })
}

fn shortcut_rows() -> Vec<SRow> {
    let (pal, model) = PREFS.with(|p| {
        let p = p.borrow();
        (p.palette.label(), p.model.label())
    });
    vec![
        row(
            "key:palette",
            &crate::i18n::tr("コマンドパレットを開く"),
            "",
            &pal,
            4,
            false,
        ),
        row(
            "key:model",
            &crate::i18n::tr("モデルメニューを開く"),
            "",
            &model,
            4,
            false,
        ),
        row("", &crate::i18n::tr("送信"), "", "Enter", 0, false),
        row("", &crate::i18n::tr("改行"), "", "Shift+Enter", 0, false),
    ]
}

fn general_rows() -> Vec<SRow> {
    let scheme = PREFS.with(|p| p.borrow().scheme) as usize;
    let follow = if PREFS.with(|p| p.borrow().follow_steer) {
        "steer"
    } else {
        "queue"
    };
    let shown = FOLLOW_UP
        .iter()
        .find(|(_, w)| *w == follow)
        .map(|(s, _)| *s)
        .unwrap_or(FOLLOW_UP[0].0);
    vec![
        row("", &crate::i18n::tr("外観"), "", "", 6, false),
        described(
            choice(
                "scheme",
                &crate::i18n::tr("テーマ"),
                &crate::i18n::tr(SCHEMES[scheme.min(2)]),
                SCHEMES.iter().map(|s| crate::i18n::tr(s)).collect(),
            ),
            &crate::i18n::tr("ライト、ダーク、またはシステムの設定に合わせます。"),
        ),
        row("", &crate::i18n::tr("チャット"), "", "", 6, false),
        described(
            choice(
                "follow",
                &crate::i18n::tr("フォローアップの動作"),
                &crate::i18n::tr(shown),
                FOLLOW_UP.iter().map(|(s, _)| crate::i18n::tr(s)).collect(),
            ),
            &crate::i18n::tr("実行中に送ったメッセージを、キューに追加するか、すぐ反映するか。"),
        ),
    ]
}

fn config_rows(config: &Value) -> Vec<SRow> {
    // inocode-server has one sandbox switch (settings.json server.sandbox).
    let on = lookup(config, "sandbox_mode").and_then(Value::as_str) != Some("danger-full-access");
    vec![
        row("", &crate::i18n::tr("サンドボックス"), "", "", 6, false),
        row(
            "sandbox",
            &crate::i18n::tr("コマンドをサンドボックス内で実行する"),
            &crate::i18n::tr("オンのとき、AI が実行するコマンドは、プロジェクトのフォルダーと一時フォルダーにだけ書き込めます。"),
            "",
            1,
            on,
        ),
    ]
}

fn personal_rows() -> Vec<SRow> {
    vec![
        row("", &crate::i18n::tr("メモリ"), "", "", 6, false),
        row(
            "memory-reset",
            &crate::i18n::tr("InoCode のメモリをすべて削除"),
            "",
            &crate::i18n::tr("削除"),
            2,
            false,
        ),
    ]
}

fn load(app: &AppWindow, section: i32) {
    let list = nav();
    let s = app.global::<SettingsPageState>();
    let mut idx = (section.max(0) as usize).min(list.len() - 1);
    if list[idx].0 == S::Head {
        idx += 1;
    }
    DATA.with(|d| d.borrow_mut().section = idx);
    crate::nav::dialog_visit(app, crate::nav::Entry::Settings(idx as i32));
    s.set_section(idx as i32);
    s.set_title(list[idx].1.as_str().into());
    s.set_recording_id("".into());
    s.set_login_note("".into());
    s.set_layout(0);
    set_rows(app, Vec::new());
    s.set_loading(true);
    match list[idx].0 {
        S::Head => {}
        S::General | S::Config => rpc(
            "spage.config",
            "config/read",
            json!({ "includeLayers": false }),
        ),
        S::Personal => {
            s.set_layout(4);
            reload_agents(app);
            rpc(
                "spage.config",
                "config/read",
                json!({ "includeLayers": false }),
            );
        }
        S::Shortcuts => set_rows(app, shortcut_rows()),
        S::Archive => rpc(
            "spage.archive",
            "thread/list",
            json!({ "limit": 50, "archived": true, "modelProviders": [] }),
        ),
        S::Account => {
            s.set_layout(2);
            s.set_loading(false);
            crate::accounts_page::open(app);
        }
        S::Combos => {
            s.set_layout(11);
            s.set_loading(false);
            crate::combos_page::open(app);
        }
        S::Hooks => {
            let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
            rpc("spage.hooks", "hooks/list", json!({ "cwds": [cwd] }));
        }
        S::Remote => crate::settings_remote::open(app),
        S::Phone => crate::settings_phone::open(app),
        S::GitHub => crate::settings_github::open(),
        S::Schedules => {
            s.set_layout(13);
            s.set_loading(false);
            crate::schedule_page::open(app);
        }
        S::Operations => {
            s.set_layout(14);
            s.set_loading(false);
            crate::operations_page::open(app);
        }
        S::Skills => {
            let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
            rpc("spage.skills", "skills/list", json!({ "cwds": [cwd] }));
        }
        S::Plugins => {
            s.set_layout(12);
            s.set_loading(false);
            crate::plugin_store::show_managed(app, "");
            crate::plugin_store::refresh(app);
        }
        S::Mcp => crate::settings_mcp::start(),
        S::Inocode => {
            s.set_layout(1);
            s.set_loading(false);
            app.global::<Tabs>().invoke_opened(2);
        }
        S::Roles => crate::settings_roles::open(),
        S::Stats => {
            s.set_layout(7);
            s.set_loading(false);
        }
        S::Import => {
            s.set_layout(8);
            s.set_loading(false);
            crate::import_page::open(app);
        }
        S::Language => {
            s.set_layout(10);
            s.set_loading(false);
            crate::about_page::open_languages(app);
        }
        S::About => {
            s.set_layout(9);
            s.set_loading(false);
            crate::about_page::open_about(app);
        }
    }
}

fn reload_agents(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    let folder = agents_folder();
    AGENTS.with(|a| *a.borrow_mut() = folder.clone());
    let Some(folder) = folder else {
        s.set_raw_text("".into());
        s.set_raw_ready(false);
        s.set_raw_note(
            crate::i18n::tr("会話を開くと、そのプロジェクトの AGENTS.md を編集できます").into(),
        );
        return;
    };
    if crate::hosts::remote() {
        // The folder's list tells a file that is not there from one that could not be read.
        s.set_raw_text("".into());
        s.set_raw_ready(false);
        s.set_raw_note(crate::hosts::join(&folder, "AGENTS.md").into());
        rpc(
            &format!("spage.agents.dir:{folder}"),
            "fs/readDirectory",
            json!({ "path": folder }),
        );
        return;
    }
    let path = std::path::Path::new(&folder).join("AGENTS.md");
    let read = std::fs::read_to_string(&path);
    s.set_raw_ready(!matches!(&read, Err(e) if e.kind() != std::io::ErrorKind::NotFound));
    match read {
        Ok(text) => {
            s.set_raw_text(text.into());
            s.set_raw_note(path.display().to_string().into());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            s.set_raw_text("".into());
            s.set_raw_note(crate::i18n::trf("{}(保存すると作成します)", &[&path.display()]).into());
        }
        Err(e) => {
            s.set_raw_text("".into());
            s.set_raw_note(
                crate::i18n::trf(
                    "{} を読み取れません: {}",
                    &[&path.display(), &crate::errmsg::short(&e.to_string())],
                )
                .into(),
            );
        }
    }
}

/// The answers about the AGENTS.md of a project on another machine.
fn on_far_agents(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(tag) = tag.strip_prefix("spage.agents.") else {
        return false;
    };
    let Some(folder) = AGENTS.with(|a| a.borrow().clone()) else {
        return true;
    };
    let path = crate::hosts::join(&folder, "AGENTS.md");
    let s = app.global::<SettingsPageState>();
    let failed = |e: &str| {
        crate::i18n::trf(
            "{} を読み取れません: {}",
            &[&path, &crate::errmsg::short(e)],
        )
    };
    match (tag.split_once(':'), result) {
        (Some(("dir", of)), Ok(v)) if of == folder => {
            let there = v["entries"]
                .as_array()
                .into_iter()
                .flatten()
                // Windows and macOS open agents.md under this name too.
                .any(|e| {
                    e["fileName"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case("AGENTS.md"))
                });
            if there {
                rpc(
                    &format!("spage.agents.file:{folder}"),
                    "fs/readFile",
                    json!({ "path": path }),
                );
            } else {
                s.set_raw_ready(true);
                s.set_raw_note(crate::i18n::trf("{}(保存すると作成します)", &[&path]).into());
            }
        }
        (Some(("file", of)), Ok(v)) if of == folder => {
            let data = v["dataBase64"].as_str().unwrap_or("");
            let text = crate::side_panel::b64::decode(data);
            s.set_raw_text(String::from_utf8_lossy(&text).into_owned().into());
            s.set_raw_ready(true);
        }
        (Some(("dir" | "file", of)), Err(e)) if of == folder => {
            s.set_raw_note(failed(e).into());
        }
        (Some(("save", of)), Ok(_)) if of == folder => {
            s.set_raw_note(crate::i18n::trf("{} に保存しました", &[&path]).into());
        }
        (Some(("save", _)), Err(e)) => s.set_raw_note(
            crate::i18n::trf("保存できませんでした: {}", &[&crate::errmsg::short(e)]).into(),
        ),
        _ => {}
    }
    true
}

pub(crate) fn write_config(key: &str, value: Value) {
    rpc(
        "spage.cfg.write",
        "config/value/write",
        json!({ "keyPath": key, "value": value, "mergeStrategy": "replace" }),
    );
}

pub(crate) fn upsert_config(key: &str, value: Value) {
    rpc(
        "spage.cfg.write",
        "config/value/write",
        json!({ "keyPath": key, "value": value, "mergeStrategy": "upsert" }),
    );
}

pub(crate) fn slug(name: &str) -> String {
    let s: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "custom".to_string()
    } else {
        s
    }
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let st = app.global::<SettingsPageState>();
    show_nav(app, "");
    let weak = app.as_weak();
    st.on_nav_search_changed(move |t| {
        if let Some(app) = weak.upgrade() {
            show_nav(&app, &t);
        }
    });

    let weak = app.as_weak();
    st.on_go_back(move || {
        if let Some(app) = weak.upgrade() {
            crate::nav::dialog_go(&app, true);
        }
    });
    let weak = app.as_weak();
    st.on_go_forward(move || {
        if let Some(app) = weak.upgrade() {
            crate::nav::dialog_go(&app, false);
        }
    });
    let weak = app.as_weak();
    st.on_open_page(move || {
        if let Some(app) = weak.upgrade() {
            open(&app);
        }
    });
    let weak = app.as_weak();
    st.on_open_section(move |i| {
        if let Some(app) = weak.upgrade() {
            begin_dialog(&app);
            load(&app, i);
        }
    });
    let weak = app.as_weak();
    st.on_open_providers(move || {
        if let Some(app) = weak.upgrade() {
            crate::accounts_page::begin(&app, "");
        }
    });
    let weak = app.as_weak();
    st.on_select(move |i| {
        if let Some(app) = weak.upgrade() {
            load(&app, i);
        }
    });
    let weak = app.as_weak();
    st.on_row_action(move |id| {
        let Some(app) = weak.upgrade() else { return };
        match id.as_str() {
            "mcp-reload" => rpc("spage.mcp.reload", "config/mcpServer/reload", json!({})),
            a if crate::settings_remote::action(&app, a) => {}
            a if crate::settings_github::action(&app, a) => {}
            a if crate::settings_mcp::action(&app, a) => {}
            a if crate::plugin_store::action(&app, a) => {}
            a if crate::settings_plugin_options::action(a) => {}
            "memory-reset" => crate::sidebar::ask_request(
                &app,
                "spage.memory.reset",
                "memory/reset",
                &crate::i18n::tr("InoCode のメモリをすべて削除しますか？"),
                &crate::i18n::tr("保存されているメモリを消去します。この操作は元に戻せません。"),
                &crate::i18n::tr("削除"),
            ),
            "logout" => {
                rpc("chat.logout", "account/logout", Value::Null);
                app.global::<SettingsPageState>().set_open(false);
            }
            a if a.starts_with("unarchive:") => rpc(
                "spage.unarchive",
                "thread/unarchive",
                json!({ "threadId": &a[10..] }),
            ),
            a if a.starts_with("prov-default:") => write_config("model_provider", json!(&a[13..])),
            _ => {}
        }
    });
    let weak = app.as_weak();
    st.on_row_toggle(move |id, on| {
        let Some(app) = weak.upgrade() else { return };
        if crate::settings_remote::toggle(&app, id.as_str(), on)
            || crate::settings_phone::toggle(&app, id.as_str())
            || crate::settings_github::toggle(&app, id.as_str(), on)
            || crate::settings_mcp::toggle(id.as_str(), on)
            || crate::settings_plugin_options::toggle(id.as_str(), on)
        {
            return;
        }
        if let Some(path) = id.strip_prefix("skill:") {
            rpc(
                "spage.skill.write",
                "skills/config/write",
                json!({ "path": path, "enabled": on }),
            );
        } else if id == "sandbox" {
            write_config(
                "sandbox_mode",
                json!(if on {
                    "workspace-write"
                } else {
                    "danger-full-access"
                }),
            );
        }
    });
    let weak = app.as_weak();
    st.on_row_choose(move |id, index| {
        let Some(app) = weak.upgrade() else { return };
        let index = index as usize;
        if crate::settings_mcp::choose(&app, id.as_str(), index)
            || crate::settings_github::choose(&app, id.as_str(), index)
        {
            return;
        }
        if crate::settings_plugin_options::choose(id.as_str(), index) {
            return;
        }
        if id == "scheme" {
            remember(|p| p.scheme = index.min(2) as i32);
            let prefs = PREFS.with(|p| p.borrow().clone());
            gui_prefs::apply(&app, &prefs);
            load(&app, index_of(S::General));
        } else if id == "follow" {
            if let Some((_, wire)) = FOLLOW_UP.get(index) {
                let steer = *wire == "steer";
                crate::prompts::set_follow_steer(steer);
                remember(|p| p.follow_steer = steer);
            }
        }
    });
    let weak = app.as_weak();
    st.on_row_text(move |id, text| {
        let Some(app) = weak.upgrade() else { return };
        let _ = crate::settings_remote::text(&app, id.as_str(), text.as_str())
            || crate::settings_github::text(&app, id.as_str(), text.as_str())
            || crate::settings_mcp::text(id.as_str(), text.as_str())
            || crate::settings_plugin_options::text(&app, id.as_str(), text.as_str());
    });
    let weak = app.as_weak();
    st.on_record(move |id, key, ctrl, shift, alt| {
        let Some(app) = weak.upgrade() else { return };
        let sc = Shortcut {
            key: key.to_string(),
            ctrl,
            shift,
            alt,
        };
        match id.as_str() {
            "key:palette" => remember(|p| p.palette = sc),
            "key:model" => remember(|p| p.model = sc),
            _ => return,
        }
        let prefs = PREFS.with(|p| p.borrow().clone());
        gui_prefs::apply(&app, &prefs);
        set_rows(&app, shortcut_rows());
    });
    let weak = app.as_weak();
    st.on_save_raw(move || {
        let Some(app) = weak.upgrade() else { return };
        let s = app.global::<SettingsPageState>();
        if !s.get_raw_ready() {
            return;
        }
        // The file that was read, whichever session is open by now.
        let Some(folder) = AGENTS.with(|a| a.borrow().clone()) else {
            return;
        };
        if crate::hosts::remote() {
            rpc(
                &format!("spage.agents.save:{folder}"),
                "fs/writeFile",
                json!({ "path": crate::hosts::join(&folder, "AGENTS.md"), "text": s.get_raw_text().as_str() }),
            );
            return;
        }
        let path = std::path::Path::new(&folder).join("AGENTS.md");
        match std::fs::write(&path, s.get_raw_text().as_str()) {
            Ok(()) => s.set_raw_note(crate::i18n::trf("{} に保存しました", &[&path.display()]).into()),
            Err(e) => s.set_raw_note(
                crate::i18n::trf(
                    "保存できませんでした: {}",
                    &[&crate::errmsg::short(&e.to_string())],
                )
                .into(),
            ),
        }
    });
    let weak = app.as_weak();
    st.on_reload_raw(move || {
        if let Some(app) = weak.upgrade() {
            reload_agents(&app);
        }
    });
    let weak = app.as_weak();
    st.on_switch_transport(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<AppState>().invoke_switch_transport();
        }
    });
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if !tag.starts_with("spage.") {
        return;
    }
    if on_far_agents(app, tag, result)
        || crate::settings_remote::on_rpc(app, tag, result)
        || crate::settings_github::on_rpc(app, tag, result)
        || crate::import_page::on_rpc(app, tag, result)
        || crate::settings_roles::on_rpc(app, tag, result)
        || crate::combos_page::on_rpc(app, tag, result)
        || crate::schedule_page::on_rpc(app, tag, result)
        || crate::operations_page::on_rpc(app, tag, result)
        || crate::settings_mcp::on_rpc(app, tag, result)
        || crate::settings_plugin_options::on_rpc(app, tag, result)
    {
        return;
    }
    let v = match result {
        Ok(v) => v,
        Err(e) => {
            match tag {
                "spage.addkey" => {
                    // The pool is not available: use the plain API-key login.
                    if let Some(key) = DATA.with(|d| d.borrow_mut().pending_key.take()) {
                        rpc(
                            "spage.login.key",
                            "account/login/start",
                            json!({ "type": "apiKey", "apiKey": key }),
                        );
                    }
                }
                "spage.login.key"
                | "spage.addkey.other"
                | "spage.claude.start"
                | "spage.claude.complete" => note(
                    app,
                    &crate::i18n::trf("できませんでした: {}", &[&crate::errmsg::short(e)]),
                ),
                t if t.ends_with(".write") || t == "spage.memory.reset" => {
                    app.global::<AppState>().set_status(
                        crate::i18n::trf(
                            "設定を変更できませんでした: {}",
                            &[&crate::errmsg::short(e)],
                        )
                        .into(),
                    );
                    app.global::<AppState>().set_status_level(2);
                    note(
                        app,
                        &crate::i18n::trf("変更できませんでした: {}", &[&crate::errmsg::short(e)]),
                    );
                }
                "spage.account" | "spage.boot" => {}
                _ => set_rows(
                    app,
                    vec![row(
                        "",
                        &crate::i18n::tr("読み込めませんでした"),
                        "",
                        &crate::errmsg::short(e),
                        0,
                        false,
                    )],
                ),
            }
            return;
        }
    };
    let list = nav();
    let current = DATA.with(|d| d.borrow().section);
    let here = list.get(current).map(|s| s.0);
    match tag {
        "spage.boot" => {
            let config = v.get("config").cloned().unwrap_or(Value::Null);
            DATA.with(|d| d.borrow_mut().config = config);
        }
        "spage.config" => {
            let config = v.get("config").cloned().unwrap_or(Value::Null);
            DATA.with(|d| d.borrow_mut().config = config.clone());
            match here {
                Some(S::General) => set_rows(app, general_rows()),
                Some(S::Config) => set_rows(app, config_rows(&config)),
                Some(S::Personal) => set_rows(app, personal_rows()),
                _ => {}
            }
        }
        "spage.cfg.write" => {
            note(app, "");
            crate::accounts_page::reload_endpoints();
            if !matches!(here, Some(S::Account)) {
                rpc(
                    "spage.config",
                    "config/read",
                    json!({ "includeLayers": false }),
                );
            }
        }
        "spage.claude.start" => {
            let id = v.get("loginId").and_then(Value::as_str).map(str::to_string);
            DATA.with(|d| d.borrow_mut().login_id = id);
            if let Some(url) = v.get("authUrl").and_then(Value::as_str) {
                open_url(url);
            }
            let entry = v.get("codeEntry").and_then(Value::as_bool).unwrap_or(false);
            app.global::<SettingsPageState>().set_code_open(entry);
            note(
                app,
                &if entry {
                    crate::i18n::tr("ブラウザーでログインし、表示されたコードを貼り付けてください")
                } else {
                    crate::i18n::tr("ブラウザーでログインしてください")
                },
            );
        }
        "spage.claude.complete" => note(app, &crate::i18n::tr("確認しました。完了を待っています…")),
        "spage.addkey.other" => note(app, &crate::i18n::tr("API キーを追加しました")),
        "spage.login.key" | "spage.addkey" => {
            DATA.with(|d| d.borrow_mut().pending_key = None);
            note(app, &crate::i18n::tr("API キーを登録しました"));
        }
        "spage.memory.reset" => load(app, current as i32),
        "spage.hooks" => {
            let mut rows = Vec::new();
            for entry in v
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for h in entry
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let ev = h.get("eventName").and_then(Value::as_str).unwrap_or("");
                    let what = h
                        .get("command")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| {
                            h.get("handlerType")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    let trust = h.get("trustStatus").and_then(Value::as_str).unwrap_or("");
                    rows.push(row("", ev, &what, trust, 0, false));
                }
            }
            if rows.is_empty() {
                rows.push(row(
                    "",
                    &crate::i18n::tr("フックはありません"),
                    "",
                    "",
                    0,
                    false,
                ));
            }
            set_rows(app, rows);
        }
        "spage.mcp" => set_rows(app, crate::settings_mcp::rows(v)),
        "spage.mcp.reload" => load(app, current as i32),
        "spage.skills" => {
            let mut rows = Vec::new();
            for entry in v
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for s in entry
                    .get("skills")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let path = s.get("path").and_then(Value::as_str).unwrap_or("");
                    rows.push(row(
                        &format!("skill:{path}"),
                        s.get("name").and_then(Value::as_str).unwrap_or(""),
                        s.get("description").and_then(Value::as_str).unwrap_or(""),
                        "",
                        1,
                        s.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    ));
                }
            }
            set_rows(app, rows);
        }
        "spage.archive" => {
            let list = client::parse_threads(v);
            let rows: Vec<SRow> = list
                .iter()
                .map(|t| {
                    row(
                        &format!("unarchive:{}", t.id),
                        &t.title,
                        &t.cwd,
                        &crate::i18n::tr("アーカイブを解除"),
                        2,
                        false,
                    )
                })
                .collect();
            set_rows(
                app,
                if rows.is_empty() {
                    vec![row(
                        "",
                        &crate::i18n::tr("アーカイブ済みのセッションはありません"),
                        "",
                        "",
                        0,
                        false,
                    )]
                } else {
                    rows
                },
            );
        }
        "spage.unarchive" => {
            load(app, current as i32);
            crate::sidebar::refresh();
        }
        "spage.account" => {
            let (logged_in, label) = client::parse_account(v);
            if matches!(here, Some(S::Account)) {
                let mut rows = vec![row("", &crate::i18n::tr("プラン"), "", &label, 0, false)];
                if logged_in {
                    let logout = crate::i18n::tr("ログアウト");
                    rows.push(row("logout", &logout, "", &logout, 2, false));
                }
                set_rows(app, rows);
            }
        }
        _ => {}
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    app.global::<SettingsPageState>().set_open(false);
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        let section = d.section;
        *d = Data {
            section,
            ..Data::default()
        };
    });
    app.global::<SettingsPageState>().set_raw_text("".into());
    app.global::<SettingsPageState>().set_raw_ready(false);
    AGENTS.with(|a| *a.borrow_mut() = None);
    set_rows(app, Vec::new());
    crate::settings_remote::machine_changed();
    crate::settings_github::machine_changed();
    crate::schedule_page::machine_changed();
    crate::settings_mcp::machine_changed();
    crate::settings_plugin_options::machine_changed();
    crate::settings_roles::machine_changed();
}
