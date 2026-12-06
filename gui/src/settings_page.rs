//! The one settings page (gear, account menu, ≡ menu).
//!
//! Layout follows Claude Desktop (left list in groups, content on the right); the items and
//! what they do follow Codex Desktop (ref/docs/18-settings-official.md). Only items that work
//! here are shown. InoCode's own features are in their own group at the end.
//!
//! Official: config/read, config/value/write (approval_policy, sandbox_mode, web_search,
//! model_verbosity, model_reasoning_summary, memories.*, desktop.followUpQueueMode, features.*),
//! experimentalFeature/list, memory/reset, modelProvider/list, hooks/list, skills/*,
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
    Hooks,
    Plugins,
    Skills,
    Mcp,
    Inocode,
    Roles,
    Allow,
    Language,
    Devices,
    Stats,
    Import,
}

fn nav() -> Vec<(S, &'static str)> {
    vec![
        (S::Head, "環境設定"),
        (S::General, "一般"),
        (S::Config, "構成"),
        (S::Personal, "パーソナライズ"),
        (S::Shortcuts, "キーボードショートカット"),
        (S::Archive, "アーカイブ済みチャット"),
        (S::Account, "プロバイダー"),
        (S::Head, "このコンピュータ"),
        (S::Hooks, "フック"),
        (S::Head, "連携"),
        (S::Plugins, "プラグイン"),
        (S::Skills, "スキル"),
        (S::Mcp, "MCP サーバー"),
        (S::Head, "InoCode"),
        (S::Inocode, "InoCode"),
        (S::Roles, "役"),
        (S::Allow, "許可の一覧"),
        (S::Language, "言語と翻訳"),
        (S::Devices, "カメラとマイク"),
        (S::Stats, "統計"),
        (S::Import, "履歴の取り込み"),
    ]
}

fn glyph_of(s: S) -> &'static str {
    match s {
        S::General => "\u{e8b8}",
        S::Config => "\u{e429}",
        S::Personal => "\u{e7fd}",
        S::Shortcuts => "\u{e312}",
        S::Archive => "\u{e149}",
        S::Account => "\u{e875}",
        S::Hooks => "\u{e86f}",
        S::Plugins => "\u{e1bd}",
        S::Skills => "\u{e87b}",
        S::Mcp => "\u{e9f4}",
        S::Inocode => "\u{e1b1}",
        S::Roles => "\u{e7ef}",
        S::Allow => "\u{e8e8}",
        S::Language => "\u{e894}",
        S::Devices => "\u{e3af}",
        S::Stats => "\u{e4fc}",
        S::Import => "\u{e2c4}",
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
            head = Some(NavItem { label: (*label).into(), heading: true, index: i as i32, glyph: "".into() });
            continue;
        }
        if !q.is_empty() && !label.to_lowercase().contains(&q) {
            continue;
        }
        if let Some(h) = head.take() {
            items.push(h);
        }
        items.push(NavItem { label: (*label).into(), heading: false, index: i as i32, glyph: glyph_of(*sec).into() });
    }
    app.global::<SettingsPageState>().set_sections(ModelRc::from(Rc::new(VecModel::from(items))));
}

fn index_of(s: S) -> i32 {
    nav().iter().position(|(x, _)| *x == s).unwrap_or(1) as i32
}

const SCHEMES: [&str; 3] = ["システム", "ライト", "ダーク"];

/// (config key, label, [(shown, written)]) of the "構成" page (Codex: Agent defaults).
const AGENT_DEFAULTS: [(&str, &str, &[(&str, &str)]); 3] = [
    ("approval_policy", "承認ポリシー", &[("未信頼", "untrusted"), ("リクエスト時", "on-request"), ("承認を求めない", "never")]),
    ("sandbox_mode", "サンドボックス設定", &[("読み取り専用", "read-only"), ("ワークスペース内での書き込み", "workspace-write"), ("フルアクセス", "danger-full-access")]),
    ("web_search", "ウェブ検索", &[("無効", "disabled"), ("キャッシュ済み", "cached"), ("インデックス済み", "indexed"), ("ライブ", "live")]),
];

/// The settings that only the Responses API (OpenAI) reads: Claude's adapter drops text.verbosity
/// and reasoning.summary (codex-rs client.rs build_responses_request, codex-api wire.rs). They
/// are on the OpenAI provider's screen, not in the general list.
pub(crate) const OPENAI_SETTINGS: [(&str, &str, &[(&str, &str)]); 2] = [
    ("model_verbosity", "出力の詳細度", &[("低", "low"), ("中", "medium"), ("高", "high")]),
    ("model_reasoning_summary", "推論の概要", &[("自動", "auto"), ("簡潔", "concise"), ("詳細", "detailed"), ("なし", "none")]),
];

/// Codex: follow-up behavior (desktop.followUpQueueMode).
const FOLLOW_UP: [(&str, &str); 2] = [("キューに追加", "queue"), ("今すぐ反映", "steer")];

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
}

/// A command to the client (a new session, a message), for the screens of this page.
pub(crate) fn send(cmd: Command) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(cmd);
    }
}

pub(crate) fn rpc(tag: &str, method: &str, params: Value) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc { tag: tag.to_string(), method: method.to_string(), params });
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
    }
}

/// The same row with a description under its title.
fn described(mut r: SRow, desc: &str) -> SRow {
    r.desc = desc.into();
    r
}

fn choice(id: &str, title: &str, value: &str, opts: Vec<String>) -> SRow {
    let few = opts.len() <= 3 && opts.iter().map(|o| o.chars().count()).sum::<usize>() <= 12;
    let mut r = row(id, title, "", value, if few { 7 } else { 3 }, false);
    r.cur = opts.iter().position(|o| o == value).unwrap_or(0) as i32;
    r.opts = strings(opts);
    r
}

/// Reads the MCP page again when it is the one that is open.
pub(crate) fn refresh_mcp(app: &AppWindow) {
    let (open, section) = (app.global::<SettingsPageState>().get_open(), DATA.with(|d| d.borrow().section));
    if open && nav().get(section).map(|s| s.0) == Some(S::Mcp) {
        crate::settings_mcp::start();
    }
}

/// Reads the plugins again when that page is open.
pub(crate) fn refresh_plugins(app: &AppWindow) {
    let (open, section) = (app.global::<SettingsPageState>().get_open(), DATA.with(|d| d.borrow().section));
    if open && nav().get(section).map(|s| s.0) == Some(S::Plugins) {
        rpc("spage.plugins", "plugin/list", crate::settings_plugins::list_params());
    }
}

fn set_rows(app: &AppWindow, rows: Vec<SRow>) {
    let s = app.global::<SettingsPageState>();
    // A heading row (kind 6) starts the next group of the screen.
    let mut groups: Vec<SGroup> = Vec::new();
    let mut cur: Vec<SRow> = Vec::new();
    let mut title = SharedString::default();
    for r in rows.iter().cloned() {
        if r.kind == 6 {
            if !cur.is_empty() {
                groups.push(SGroup { title: title.clone(), rows: ModelRc::from(Rc::new(VecModel::from(std::mem::take(&mut cur)))) });
            }
            title = r.title;
        } else {
            cur.push(r);
        }
    }
    if !cur.is_empty() {
        groups.push(SGroup { title, rows: ModelRc::from(Rc::new(VecModel::from(cur))) });
    }
    s.set_groups(ModelRc::from(Rc::new(VecModel::from(groups))));
    s.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    s.set_loading(false);
}

fn note(app: &AppWindow, text: &str) {
    app.global::<SettingsPageState>().set_login_note(text.into());
}

/// Called once at start: restore the saved scheme, sidebar state and shortcuts.
pub(crate) fn init(app: &AppWindow) {
    let prefs = gui_prefs::load();
    gui_prefs::apply(app, &prefs);
    PREFS.with(|p| *p.borrow_mut() = prefs);
}

/// Once the server is ready: read the settings the GUI itself honours.
pub(crate) fn boot() {
    rpc("spage.boot", "config/read", json!({ "includeLayers": false }));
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

pub(crate) fn open(app: &AppWindow) {
    show_home(app);
}

/// Open the dialog; one that was closed starts a history of its own.
fn begin_dialog(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    if !s.get_open() {
        crate::nav::dialog_reset(app);
    }
    s.set_open(true);
}

/// The list of the sections (the first screen of the settings).
pub(crate) fn show_home(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    begin_dialog(app);
    let cur = s.get_section();
    load(app, if cur <= 0 { index_of(S::General) } else { cur });
}

/// The usage is on the providers' screens (the bars of each level).
pub(crate) fn open_usage(app: &AppWindow) {
    begin_dialog(app);
    load(app, index_of(S::Account));
}

/// Show a section without recording a history step (used by back / forward).
pub(crate) fn show_section(app: &AppWindow, section: i32) {
    load(app, section);
}

fn config_dir() -> std::path::PathBuf {
    std::env::var_os("INOCODE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| std::path::PathBuf::from(h).join(".inocode")))
        .unwrap_or_default()
}

fn agents_path() -> std::path::PathBuf {
    config_dir().join("AGENTS.md")
}

fn open_file(path: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd").args(["/C", "start", ""]).arg(path).creation_flags(0x0800_0000).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// Open a URL in the default browser (the sign-in page).
pub(crate) fn open_url(url: &str) {
    // The mock mode answers with a fake address: do not open it.
    if std::env::var("INOCODE_GUI_MOCK").map(|v| !v.is_empty() && v != "0").unwrap_or(false) {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).creation_flags(0x0800_0000).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

pub(crate) fn provider_name(id: &str) -> String {
    DATA.with(|d| d.borrow().providers.iter().find(|p| p.0 == id).map(|p| p.1.clone()))
        .unwrap_or_else(|| match id {
            "claude" => "Claude".to_string(),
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
        row("key:palette", "コマンドパレットを開く", "", &pal, 4, false),
        row("key:model", "モデルメニューを開く", "", &model, 4, false),
        row("", "送信", "", "Enter", 0, false),
        row("", "改行", "", "Shift+Enter", 0, false),
    ]
}

fn general_rows(config: &Value) -> Vec<SRow> {
    let scheme = PREFS.with(|p| p.borrow().scheme) as usize;
    let follow = lookup(config, "desktop.followUpQueueMode").and_then(Value::as_str).unwrap_or("queue");
    let shown = FOLLOW_UP.iter().find(|(_, w)| *w == follow).map(|(s, _)| *s).unwrap_or(FOLLOW_UP[0].0);
    vec![
        row("", "外観", "", "", 6, false),
        described(choice("scheme", "テーマ", SCHEMES[scheme.min(2)], SCHEMES.iter().map(|s| s.to_string()).collect()), "ライト、ダーク、またはシステムの設定に合わせます。"),
        row("", "チャット", "", "", 6, false),
        described(
            choice("follow", "フォローアップの動作", shown, FOLLOW_UP.iter().map(|(s, _)| s.to_string()).collect()),
            "実行中に送ったメッセージを、キューに追加するか、すぐ反映するか。",
        ),
    ]
}

fn config_rows(config: &Value) -> Vec<SRow> {
    let default_row = |key: &str| {
        let (key, label, opts) = AGENT_DEFAULTS.iter().find(|(k, _, _)| *k == key).copied().unwrap();
        let wire = lookup(config, key).and_then(Value::as_str).unwrap_or("");
        let shown = opts.iter().find(|(_, w)| *w == wire).map(|(s, _)| *s).unwrap_or("");
        let desc = match key {
            "approval_policy" => "ツールやコマンドを実行する前に、承認を求める条件。",
            "sandbox_mode" => "コマンドを実行するときの、ファイルへのアクセスの範囲。",
            "web_search" => "モデルがウェブ検索ツールを使う方法。",
            _ => "",
        };
        described(choice(&format!("cfg:{key}"), label, shown, opts.iter().map(|(s, _)| s.to_string()).collect()), desc)
    };
    let net = lookup(config, "sandbox_workspace_write.network_access").and_then(Value::as_bool).unwrap_or(false);
    vec![
        row("open-config", "config.toml", "", "ファイルを開く", 2, false),
        row("", "承認とサンドボックス", "", "", 6, false),
        default_row("approval_policy"),
        default_row("sandbox_mode"),
        row("cfgb:sandbox_workspace_write.network_access", "ネットワークアクセスを許可", "ワークスペース内での書き込みのとき、コマンドがネットワークを使えるようにします。", "", 1, net),
        row("", "ツール", "", "", 6, false),
        default_row("web_search"),
    ]
}

fn personal_rows(config: &Value) -> Vec<SRow> {
    let b = |k: &str, d: bool| lookup(config, k).and_then(Value::as_bool).unwrap_or(d);
    vec![
        row("", "メモリ", "", "", 6, false),
        row("cfgb:memories.use_memories", "InoCode のメモリを有効にする", "過去のチャットから作ったメモリを、新しいチャットで使います。", "", 1, b("memories.use_memories", false)),
        row("cfgb:memories.generate_memories", "メモリを生成する", "チャットの内容から、メモリを作ります。", "", 1, b("memories.generate_memories", false)),
        // The config key says the opposite: disable_on_external_context.
        row("cfgi:memories.disable_on_external_context", "ツールを使ったチャットからのメモリ生成を許可", "", "", 1, !b("memories.disable_on_external_context", false)),
        row("memory-reset", "InoCode のメモリをすべて削除", "", "削除", 2, false),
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
    s.set_title(list[idx].1.into());
    s.set_recording_id("".into());
    s.set_login_note("".into());
    s.set_layout(0);
    set_rows(app, Vec::new());
    s.set_loading(true);
    match list[idx].0 {
        S::Head => {}
        S::General | S::Config => rpc("spage.config", "config/read", json!({ "includeLayers": false })),
        S::Personal => {
            s.set_layout(4);
            reload_agents(app);
            rpc("spage.config", "config/read", json!({ "includeLayers": false }));
        }
        S::Shortcuts => set_rows(app, shortcut_rows()),
        S::Archive => rpc("spage.archive", "thread/list", json!({ "limit": 50, "archived": true, "modelProviders": [] })),
        S::Account => {
            s.set_layout(2);
            s.set_loading(false);
            crate::accounts_page::open(app);
        }
        S::Hooks => {
            let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
            rpc("spage.hooks", "hooks/list", json!({ "cwds": [cwd] }));
        }
        S::Skills => {
            let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
            rpc("spage.skills", "skills/list", json!({ "cwds": [cwd] }));
        }
        S::Plugins => rpc("spage.plugins", "plugin/list", crate::settings_plugins::list_params()),
        S::Mcp => crate::settings_mcp::start(),
        S::Inocode => {
            s.set_layout(1);
            s.set_loading(false);
            app.global::<Tabs>().invoke_opened(3);
        }
        S::Roles => set_rows(app, crate::settings_mock::roles_rows()),
        S::Allow => set_rows(app, crate::settings_mock::allow_rows()),
        S::Language => set_rows(app, crate::settings_mock::language_rows()),
        S::Devices => set_rows(app, crate::settings_mock::device_rows()),
        S::Stats => {
            s.set_layout(7);
            s.set_loading(false);
        }
        S::Import => {
            s.set_layout(8);
            s.set_loading(false);
            crate::import_page::open(app);
        }
    }
}

fn reload_agents(app: &AppWindow) {
    let s = app.global::<SettingsPageState>();
    let path = agents_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            s.set_raw_text(text.into());
            s.set_raw_note(path.display().to_string().into());
        }
        Err(_) => {
            s.set_raw_text("".into());
            s.set_raw_note(format!("{}(保存すると作成します)", path.display()).into());
        }
    }
}

pub(crate) fn write_config(key: &str, value: Value) {
    rpc("spage.cfg.write", "config/value/write", json!({ "keyPath": key, "value": value, "mergeStrategy": "replace" }));
}

pub(crate) fn upsert_config(key: &str, value: Value) {
    rpc("spage.cfg.write", "config/value/write", json!({ "keyPath": key, "value": value, "mergeStrategy": "upsert" }));
}

pub(crate) fn slug(name: &str) -> String {
    let s: String = name.trim().to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "custom".to_string() } else { s }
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
            "open-config" => open_file(&config_dir().join("config.toml")),
            "mcp-reload" => rpc("spage.mcp.reload", "config/mcpServer/reload", json!({})),
            a if crate::settings_mcp::action(&app, a) => {}
            a if crate::settings_plugins::action(&app, a) => {}
            "memory-reset" => crate::sidebar::ask_request(
                &app,
                "spage.memory.reset",
                "memory/reset",
                "InoCode のメモリをすべて削除しますか？",
                "保存されているメモリを消去します。この操作は元に戻せません。",
                "削除",
            ),
            "logout" => {
                rpc("chat.logout", "account/logout", Value::Null);
                app.global::<SettingsPageState>().set_open(false);
            }
            a if a.starts_with("unarchive:") => rpc("spage.unarchive", "thread/unarchive", json!({ "threadId": &a[10..] })),
            a if a.starts_with("prov-default:") => write_config("model_provider", json!(&a[13..])),
            _ => {}
        }
    });
    st.on_row_toggle(|id, on| {
        if crate::settings_mock::toggle(id.as_str(), on) || crate::settings_mcp::toggle(id.as_str(), on) || crate::settings_plugins::toggle(id.as_str(), on) {
            return;
        }
        if let Some(path) = id.strip_prefix("skill:") {
            rpc("spage.skill.write", "skills/config/write", json!({ "path": path, "enabled": on }));
        } else if let Some(name) = id.strip_prefix("feat:") {
            write_config(&format!("features.{name}"), json!(on));
        } else if let Some(key) = id.strip_prefix("cfgb:") {
            write_config(key, json!(on));
        } else if let Some(key) = id.strip_prefix("cfgi:") {
            write_config(key, json!(!on));
        }
    });
    let weak = app.as_weak();
    st.on_row_choose(move |id, index| {
        let Some(app) = weak.upgrade() else { return };
        let index = index as usize;
        if crate::settings_mcp::choose(&app, id.as_str(), index) {
            return;
        }
        if crate::settings_mock::choose(id.as_str(), index) {
            load(&app, DATA.with(|d| d.borrow().section) as i32);
            return;
        }
        if id == "scheme" {
            remember(|p| p.scheme = index.min(2) as i32);
            let prefs = PREFS.with(|p| p.borrow().clone());
            gui_prefs::apply(&app, &prefs);
            load(&app, index_of(S::General));
        } else if id == "follow" {
            if let Some((_, wire)) = FOLLOW_UP.get(index) {
                crate::prompts::set_follow_steer(*wire == "steer");
                write_config("desktop.followUpQueueMode", json!(wire));
            }
        } else if let Some(key) = id.strip_prefix("cfg:") {
            if let Some((_, _, opts)) = AGENT_DEFAULTS.iter().find(|(k, _, _)| *k == key) {
                if let Some((_, wire)) = opts.get(index) {
                    write_config(key, json!(wire));
                }
            }
        }
    });
    st.on_row_text(|id, text| {
        let _ = crate::settings_mcp::text(id.as_str(), text.as_str()) || crate::settings_plugins::text(id.as_str(), text.as_str());
    });
    let weak = app.as_weak();
    st.on_record(move |id, key, ctrl, shift, alt| {
        let Some(app) = weak.upgrade() else { return };
        let sc = Shortcut { key: key.to_string(), ctrl, shift, alt };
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
        let path = agents_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::write(&path, s.get_raw_text().as_str()) {
            Ok(()) => s.set_raw_note(format!("{} に保存しました", path.display()).into()),
            Err(e) => s.set_raw_note(format!("保存できませんでした: {}", crate::errmsg::short(&e.to_string())).into()),
        }
    });
    let weak = app.as_weak();
    st.on_reload_raw(move || {
        if let Some(app) = weak.upgrade() {
            reload_agents(&app);
        }
    });
    st.on_open_config_file(|| open_file(&config_dir().join("config.toml")));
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
    if crate::import_page::on_rpc(app, tag, result)
        || crate::settings_mcp::on_rpc(app, tag, result)
        || crate::settings_plugins::on_rpc(app, tag, result)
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
                        rpc("spage.login.key", "account/login/start", json!({ "type": "apiKey", "apiKey": key }));
                    }
                }
                "spage.login.key" | "spage.addkey.other" | "spage.claude.start" | "spage.claude.complete" => {
                    note(app, &format!("できませんでした: {}", crate::errmsg::short(e)))
                }
                t if t.ends_with(".write") || t == "spage.memory.reset" => {
                    app.global::<AppState>().set_status(format!("設定を変更できませんでした: {}", crate::errmsg::short(e)).into());
                    app.global::<AppState>().set_status_level(2);
                    note(app, &format!("変更できませんでした: {}", crate::errmsg::short(e)));
                }
                "spage.account" | "spage.boot" | "spage.feat" => {}
                _ => set_rows(app, vec![row("", "読み込めませんでした", "", &crate::errmsg::short(e), 0, false)]),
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
            let steer = lookup(&config, "desktop.followUpQueueMode").and_then(Value::as_str) == Some("steer");
            crate::prompts::set_follow_steer(steer);
            DATA.with(|d| d.borrow_mut().config = config);
        }
        "spage.config" => {
            let config = v.get("config").cloned().unwrap_or(Value::Null);
            DATA.with(|d| d.borrow_mut().config = config.clone());
            match here {
                Some(S::General) => {
                    set_rows(app, general_rows(&config));
                    // The beta features follow once the list arrives.
                    rpc("spage.feat", "experimentalFeature/list", json!({ "limit": 100 }));
                }
                Some(S::Config) => set_rows(app, config_rows(&config)),
                Some(S::Personal) => set_rows(app, personal_rows(&config)),
                _ => {}
            }
        }
        "spage.feat" => {
            if !matches!(here, Some(S::General)) {
                return;
            }
            let config = DATA.with(|d| d.borrow().config.clone());
            let mut rows = general_rows(&config);
            let mut any = false;
            for f in v.get("data").and_then(Value::as_array).into_iter().flatten() {
                if f.get("stage").and_then(Value::as_str) != Some("beta") {
                    continue;
                }
                let name = f.get("name").and_then(Value::as_str).unwrap_or("");
                let title = f.get("displayName").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or(name);
                let desc = f.get("description").and_then(Value::as_str).unwrap_or("");
                rows.push(row(&format!("feat:{name}"), title, desc, "", 1, f.get("enabled").and_then(Value::as_bool).unwrap_or(false)));
                any = true;
            }
            if !any {
                rows.push(row("", "実験機能(ベータ版)", "", "ベータ版の実験機能はありません", 0, false));
            }
            set_rows(app, rows);
        }
        "spage.cfg.write" => {
            note(app, "");
            crate::accounts_page::reload_endpoints();
            if !matches!(here, Some(S::Account)) {
                rpc("spage.config", "config/read", json!({ "includeLayers": false }));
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
            note(app, if entry { "ブラウザでログインし、表示されたコードを貼り付けてください" } else { "ブラウザでログインしてください" });
        }
        "spage.claude.complete" => note(app, "確認しました。完了を待っています…"),
        "spage.addkey.other" => note(app, "API キーを追加しました"),
        "spage.login.key" | "spage.addkey" => {
            DATA.with(|d| d.borrow_mut().pending_key = None);
            note(app, "API キーを登録しました");
        }
        "spage.memory.reset" => load(app, current as i32),
        "spage.hooks" => {
            let mut rows = Vec::new();
            for entry in v.get("data").and_then(Value::as_array).into_iter().flatten() {
                for h in entry.get("hooks").and_then(Value::as_array).into_iter().flatten() {
                    let ev = h.get("eventName").and_then(Value::as_str).unwrap_or("");
                    let what = h
                        .get("command")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| h.get("handlerType").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_default();
                    let trust = h.get("trustStatus").and_then(Value::as_str).unwrap_or("");
                    rows.push(row("", ev, &what, trust, 0, false));
                }
            }
            if rows.is_empty() {
                rows.push(row("", "フックはありません", "", "", 0, false));
            }
            set_rows(app, rows);
        }
        "spage.mcp" => set_rows(app, crate::settings_mcp::rows(v)),
        "spage.plugins" => set_rows(app, crate::settings_plugins::rows(v)),
        "spage.mcp.reload" => load(app, current as i32),
        "spage.skills" => {
            let mut rows = Vec::new();
            for entry in v.get("data").and_then(Value::as_array).into_iter().flatten() {
                for s in entry.get("skills").and_then(Value::as_array).into_iter().flatten() {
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
                .map(|t| row(&format!("unarchive:{}", t.id), &t.title, &t.cwd, "アーカイブを解除", 2, false))
                .collect();
            set_rows(app, if rows.is_empty() { vec![row("", "アーカイブ済みのセッションはありません", "", "", 0, false)] } else { rows });
        }
        "spage.unarchive" => {
            load(app, current as i32);
            crate::sidebar::refresh();
        }
        "spage.account" => {
            let (logged_in, label) = client::parse_account(v);
            if matches!(here, Some(S::Account)) {
                let mut rows = vec![row("", "プラン", "", &label, 0, false)];
                if logged_in {
                    rows.push(row("logout", "ログアウト", "", "ログアウト", 2, false));
                }
                set_rows(app, rows);
            }
        }
        _ => {}
    }
}

