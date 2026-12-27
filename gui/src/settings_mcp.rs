//! 設定の「MCP サーバー」の中身: 一覧(状態・認証・ツールの数)、有効・無効、追加、アンインストール、
//! OAuth の認証。構造と文言は Codex Desktop の設定(settings.mcp.*)に合わせる。
//!
//! サーバー: mcpServerStatus/list、config/value/write(mcp_servers.<名前> と .enabled。null で消える)、
//! config/mcpServer/reload、mcpServer/oauth/login と通知 mcpServer/oauthLogin/completed、
//! 通知 mcpServer/startupStatus/updated。

use crate::settings_page::{open_url, refresh_mcp, row, rpc};
use crate::{AppState, AppWindow, SRow};
use serde_json::{json, Map, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Form {
    /// 0 STDIO, 1 ストリーミング可能な HTTP
    kind: usize,
    name: String,
    command: String,
    args: String,
    env: String,
    url: String,
    bearer: String,
}

#[derive(Default)]
struct Data {
    form: Form,
    /// サーバー名 -> 認証の開始中
    logging_in: Vec<String>,
    /// config.toml の mcp_servers.<名前>.enabled(書いていなければ有効)
    enabled: Vec<(String, bool)>,
    /// connectors/list の応答。None は読み込み中、Err は読めなかった理由。
    connectors: Option<Result<Vec<Value>, String>>,
    /// 公式の追加ページ(connectors/list の add)
    add_pages: Value,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn runtime_label(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "connected" => crate::i18n::tr("接続済み"),
        "starting" => crate::i18n::tr("起動中"),
        "notstarted" => crate::i18n::tr("未起動"),
        "authenticationrequired" => crate::i18n::tr("認証が必要"),
        "failed" => crate::i18n::tr("失敗"),
        "cancelled" => crate::i18n::tr("キャンセル済み"),
        "disabled" => crate::i18n::tr("無効"),
        _ => String::new(),
    }
}

fn auth_label(v: &str) -> String {
    match v.to_ascii_lowercase().as_str() {
        "oauth" => "OAuth".to_string(),
        "bearertoken" => "Bearer".to_string(),
        "notloggedin" => crate::i18n::tr("未ログイン"),
        _ => String::new(),
    }
}

fn strings(v: Vec<&str>) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        v.into_iter().map(SharedString::from).collect::<Vec<_>>(),
    )))
}

/// 画面の行: サーバーの一覧と、追加のフォーム。v は mcpServerStatus/list の応答。
pub fn rows(v: &Value) -> Vec<SRow> {
    let mut out: Vec<SRow> = vec![row("", &crate::i18n::tr("サーバー"), "", "", 6, false)];
    let mut servers: Vec<&Value> = v
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    servers.sort_by(|a, b| s(a, "name").cmp(s(b, "name")));
    let logging = D.with(|d| d.borrow().logging_in.clone());
    if servers.is_empty() {
        out.push(row(
            "",
            &crate::i18n::tr("接続中の MCP サーバーはありません"),
            "",
            "",
            0,
            false,
        ));
    }
    for sv in servers {
        let name = s(sv, "name");
        let runtime = s(sv, "runtimeStatus");
        let auth = s(sv, "authStatus");
        let mut parts: Vec<String> = Vec::new();
        let r = runtime_label(runtime);
        if !r.is_empty() {
            parts.push(r.to_string());
        }
        let tools = sv
            .get("tools")
            .and_then(Value::as_object)
            .map(Map::len)
            .unwrap_or(0);
        if tools > 0 {
            parts.push(crate::i18n::trf("ツール {} 個", &[&tools]));
        }
        let a = auth_label(auth);
        if !a.is_empty() {
            parts.push(a.to_string());
        }
        if sv.get("toolsError").map(|e| e.is_string()).unwrap_or(false) {
            parts.push(crate::i18n::tr("ツールを取得できませんでした"));
        }
        // 有効かどうかは設定の値(スレッドの接続の状態は、スレッドが無いと null)
        let configured = D.with(|d| {
            d.borrow()
                .enabled
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, e)| *e)
        });
        let on = configured.unwrap_or(!runtime.eq_ignore_ascii_case("disabled"));
        out.push(row(
            &format!("mcpen:{name}"),
            name,
            &parts.join(" · "),
            "",
            1,
            on,
        ));
        let needs_login = auth.eq_ignore_ascii_case("notLoggedIn")
            || runtime.eq_ignore_ascii_case("authenticationRequired");
        if needs_login {
            let busy = logging.iter().any(|n| n == name);
            out.push(row(
                &format!("mcplogin:{name}"),
                "",
                "",
                &if busy {
                    crate::i18n::tr("開始中…")
                } else {
                    crate::i18n::tr("認証する")
                },
                2,
                false,
            ));
        }
        out.push(row(
            &format!("mcpdel:{name}"),
            "",
            "",
            &crate::i18n::tr("アンインストールする"),
            2,
            false,
        ));
    }

    out.extend(connector_rows());
    out.push(row(
        "",
        &crate::i18n::tr("サーバーを追加する"),
        "",
        "",
        6,
        false,
    ));
    let f = D.with(|d| {
        let d = d.borrow();
        (
            d.form.kind,
            d.form.name.clone(),
            d.form.command.clone(),
            d.form.args.clone(),
            d.form.env.clone(),
            d.form.url.clone(),
            d.form.bearer.clone(),
        )
    });
    let (kind, name, command, args, env, url, bearer) = f;
    let mut t = row(
        "mcpf:type",
        &crate::i18n::tr("種類"),
        "",
        &if kind == 0 {
            "STDIO".to_string()
        } else {
            crate::i18n::tr("ストリーミング可能な HTTP")
        },
        7,
        false,
    );
    t.opts = strings(vec![
        "STDIO",
        crate::i18n::tr("ストリーミング可能な HTTP").as_str(),
    ]);
    t.cur = kind as i32;
    out.push(t);
    out.push(row(
        "mcpf:name",
        &crate::i18n::tr("名前"),
        "",
        &name,
        5,
        false,
    ));
    if kind == 0 {
        out.push(row(
            "mcpf:command",
            &crate::i18n::tr("起動用コマンド"),
            "",
            &command,
            5,
            false,
        ));
        out.push(row(
            "mcpf:args",
            &crate::i18n::tr("引数"),
            "",
            &args,
            5,
            false,
        ));
        out.push(row(
            "mcpf:env",
            &crate::i18n::tr("環境変数"),
            "",
            &env,
            5,
            false,
        ));
    } else {
        out.push(row("mcpf:url", "URL", "", &url, 5, false));
        out.push(row(
            "mcpf:bearer",
            &crate::i18n::tr("Bearer トークン環境変数"),
            "",
            &bearer,
            5,
            false,
        ));
    }
    out.push(row(
        "mcp-add",
        "",
        "",
        &crate::i18n::tr("追加する"),
        2,
        false,
    ));
    out.push(row("", &crate::i18n::tr("設定"), "", "", 6, false));
    out.push(row(
        "mcp-reload",
        &crate::i18n::tr("設定を再読み込み"),
        "",
        &crate::i18n::tr("再読み込み"),
        2,
        false,
    ));
    out.push(row(
        "open-config",
        "config.toml",
        "",
        &crate::i18n::tr("ファイルを開く"),
        2,
        false,
    ));
    out
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 空白で区切る(引用符で囲んだ部分は 1 つ)。
fn split_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                has = true;
            }
            None if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            None => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 追加のフォームから、mcp_servers.<名前> に書く値を作る。足りないときは理由。
fn form_value() -> Result<(String, Value), String> {
    D.with(|d| {
        let d = d.borrow();
        let f = &d.form;
        let name = f.name.trim().to_string();
        if !valid_name(&name) {
            return Err(crate::i18n::tr(
                "名前は英数字、ハイフン、アンダースコアで入力してください",
            ));
        }
        if f.kind == 0 {
            let command = f.command.trim();
            if command.is_empty() {
                return Err(crate::i18n::tr("起動用コマンドを入力してください"));
            }
            let mut v = Map::new();
            v.insert("command".into(), json!(command));
            let args = split_words(&f.args);
            if !args.is_empty() {
                v.insert("args".into(), json!(args));
            }
            let mut env = Map::new();
            for w in split_words(&f.env) {
                match w.split_once('=') {
                    Some((k, val)) if !k.is_empty() => {
                        env.insert(k.to_string(), json!(val));
                    }
                    _ => {
                        return Err(crate::i18n::trf(
                            "環境変数は KEY=VALUE の形で入力してください: {}",
                            &[&w],
                        ))
                    }
                }
            }
            if !env.is_empty() {
                v.insert("env".into(), Value::Object(env));
            }
            Ok((name, Value::Object(v)))
        } else {
            let url = f.url.trim();
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err(crate::i18n::tr(
                    "URL は http:// または https:// で入力してください",
                ));
            }
            let mut v = Map::new();
            v.insert("url".into(), json!(url));
            if !f.bearer.trim().is_empty() {
                v.insert("bearer_token_env_var".into(), json!(f.bearer.trim()));
            }
            Ok((name, Value::Object(v)))
        }
    })
}

fn status(app: &AppWindow, text: &str, level: i32) {
    app.global::<AppState>().set_status(text.into());
    app.global::<AppState>().set_status_level(level);
}

fn write(key: &str, value: Value) {
    rpc(
        "spage.mcp.cfg",
        "config/value/write",
        json!({ "keyPath": key, "value": value, "mergeStrategy": "replace" }),
    );
}

/// ボタンの行。使ったら true。
pub fn action(app: &AppWindow, id: &str) -> bool {
    if id == "mcp-add" {
        match form_value() {
            Ok((name, value)) => rpc(
                "spage.mcp.add",
                "config/value/write",
                json!({ "keyPath": format!("mcp_servers.{name}"), "value": value, "mergeStrategy": "replace" }),
            ),
            Err(e) => status(app, &e, 2),
        }
        return true;
    }
    if let Some(account) = id.strip_prefix("mcpconnadd:") {
        let page = D.with(|d| s(&d.borrow().add_pages, account).to_string());
        if page.starts_with("https://") {
            open_url(&page);
        }
        return true;
    }
    if let Some(name) = id.strip_prefix("mcpdel:") {
        write(&format!("mcp_servers.{name}"), Value::Null);
        return true;
    }
    if let Some(name) = id.strip_prefix("mcplogin:") {
        D.with(|d| {
            let mut d = d.borrow_mut();
            if !d.logging_in.iter().any(|n| n == name) {
                d.logging_in.push(name.to_string());
            }
        });
        rpc(
            "spage.mcp.login",
            "mcpServer/oauth/login",
            json!({ "name": name }),
        );
        refresh_mcp(app);
        return true;
    }
    false
}

/// 「アカウントのコネクター」の節: Claude と ChatGPT のアカウントに追加したコネクターを、inocode の中だけで
/// 使うかどうか(mcp.json の connectors。アカウントの設定は変えない)。
fn connector_rows() -> Vec<SRow> {
    let mut out = vec![
        row("", &crate::i18n::tr("アカウントのコネクター"), "", "", 6, false),
        row(
            "",
            &crate::i18n::tr("オフにしたコネクターは inocode だけで使いません。公式アプリとアカウントの設定は変わりません。"),
            "",
            "",
            0,
            false,
        ),
    ];
    for (account, title) in [
        ("claude", crate::i18n::tr("Claude にコネクターを追加")),
        ("chatgpt", crate::i18n::tr("ChatGPT にアプリを追加")),
    ] {
        if D.with(|d| d.borrow().add_pages.get(account).is_some()) {
            out.push(row(
                &format!("mcpconnadd:{account}"),
                &title,
                &crate::i18n::tr("公式ページを開きます。追加したものはこの一覧に表示されます。"),
                &crate::i18n::tr("開く"),
                2,
                false,
            ));
        }
    }
    let listed = D.with(|d| d.borrow().connectors.clone());
    match listed {
        None => out.push(row("", &crate::i18n::tr("読み込み中…"), "", "", 0, false)),
        Some(Err(why)) => out.push(row(
            "",
            &crate::i18n::trf(
                "コネクターを読み込めませんでした: {}",
                &[&crate::errmsg::short(&why)],
            ),
            "",
            "",
            0,
            false,
        )),
        Some(Ok(list)) if list.is_empty() => out.push(row(
            "",
            &crate::i18n::tr("サインインしたアカウントのコネクターはありません"),
            "",
            "",
            0,
            false,
        )),
        Some(Ok(list)) => {
            for c in &list {
                let name = s(c, "name");
                let account = match s(c, "account") {
                    "claude" => "Claude".to_string(),
                    "chatgpt" => "ChatGPT".to_string(),
                    _ => crate::i18n::tr("オフにしたもの"),
                };
                let on = c.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                let mut r = row(&format!("mcpconn:{name}"), name, &account, "", 1, on);
                r.icon = crate::connector_icons::load(s(c, "icon_file"));
                r.badge = name
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default()
                    .into();
                out.push(r);
            }
        }
    }
    out
}

/// スイッチの行(有効・無効)。
pub fn toggle(id: &str, on: bool) -> bool {
    if let Some(name) = id.strip_prefix("mcpconn:") {
        rpc(
            "spage.mcp.connset",
            "connectors/set",
            json!({ "name": name, "enabled": on }),
        );
        return true;
    }
    let Some(name) = id.strip_prefix("mcpen:") else {
        return false;
    };
    rpc(
        "spage.mcp.cfg",
        "config/value/write",
        json!({ "keyPath": format!("mcp_servers.{name}.enabled"), "value": on, "mergeStrategy": "replace" }),
    );
    true
}

/// タイプの選択。
pub fn choose(app: &AppWindow, id: &str, index: usize) -> bool {
    if id != "mcpf:type" {
        return false;
    }
    D.with(|d| d.borrow_mut().form.kind = index.min(1));
    refresh_mcp(app);
    true
}

/// 入力欄の文字(入力のたびに行は作り直さない)。
pub fn text(id: &str, value: &str) -> bool {
    let Some(field) = id.strip_prefix("mcpf:") else {
        return false;
    };
    D.with(|d| {
        let mut d = d.borrow_mut();
        let f = &mut d.form;
        match field {
            "name" => f.name = value.to_string(),
            "command" => f.command = value.to_string(),
            "args" => f.args = value.to_string(),
            "env" => f.env = value.to_string(),
            "url" => f.url = value.to_string(),
            "bearer" => f.bearer = value.to_string(),
            _ => {}
        }
    });
    true
}

/// 画面を開く・読み直す: 設定(有効か)を読んでから、サーバーの一覧を引く。コネクターの一覧も読み直す。
pub fn start() {
    D.with(|d| d.borrow_mut().connectors = None);
    rpc("spage.mcp.conn", "connectors/list", json!({}));
    rpc(
        "spage.mcp.conf",
        "config/read",
        json!({ "includeLayers": false }),
    );
}

/// この画面の RPC の応答。使ったら true。
pub fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    match tag {
        "spage.mcp.conf" => {
            if let Ok(v) = result {
                let servers = v
                    .get("config")
                    .and_then(|c| c.get("mcp_servers"))
                    .and_then(Value::as_object);
                let list: Vec<(String, bool)> = servers
                    .map(|m| {
                        m.iter()
                            .map(|(n, c)| {
                                (
                                    n.clone(),
                                    c.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                D.with(|d| d.borrow_mut().enabled = list);
            }
            rpc("spage.mcp", "mcpServerStatus/list", json!({}));
            let _ = app;
            true
        }
        "spage.mcp.cfg" | "spage.mcp.add" => {
            match result {
                Ok(_) => {
                    // an added server leaves the form empty; the list is read again after the reload
                    if tag == "spage.mcp.add" {
                        clear_form();
                    }
                    rpc("spage.mcp.reload", "config/mcpServer/reload", json!({}));
                }
                Err(e) => status(
                    app,
                    &crate::i18n::trf(
                        "MCP サーバーを保存できませんでした: {}",
                        &[&crate::errmsg::short(e)],
                    ),
                    2,
                ),
            }
            true
        }
        "spage.mcp.conn" => {
            let listed = result.as_ref().map(|v| {
                v.get("connectors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            });
            if let Ok(list) = &listed {
                crate::connector_icons::learn(list);
            }
            let pages = result
                .as_ref()
                .ok()
                .and_then(|v| v.get("add"))
                .cloned()
                .unwrap_or_default();
            D.with(|d| {
                let mut d = d.borrow_mut();
                d.connectors = Some(listed.map_err(Clone::clone));
                d.add_pages = pages;
            });
            if crate::settings_page::mcp_shown(app) {
                rpc("spage.mcp", "mcpServerStatus/list", json!({}));
            }
            true
        }
        "spage.mcp.connset" => {
            match result {
                Ok(_) => rpc("spage.mcp.conn", "connectors/list", json!({})),
                Err(e) => status(
                    app,
                    &crate::i18n::trf(
                        "コネクターを切り替えられませんでした: {}",
                        &[&crate::errmsg::short(e)],
                    ),
                    2,
                ),
            }
            true
        }
        "spage.mcp.login" => {
            match result {
                Ok(v) => {
                    let url = s(v, "authorizationUrl");
                    if url.starts_with("http://") || url.starts_with("https://") {
                        open_url(url);
                    }
                }
                Err(e) => {
                    D.with(|d| d.borrow_mut().logging_in.clear());
                    status(
                        app,
                        &crate::i18n::trf(
                            "認証を開始できませんでした: {}",
                            &[&crate::errmsg::short(e)],
                        ),
                        2,
                    );
                    refresh_mcp(app);
                }
            }
            true
        }
        _ => false,
    }
}

/// 通知: 起動の状態、OAuth の完了。
pub fn on_notify(app: &AppWindow, method: &str, params: &Value) {
    match method {
        "mcpServer/startupStatus/updated" => refresh_mcp(app),
        "mcpServer/oauthLogin/completed" => {
            let name = s(params, "name").to_string();
            D.with(|d| d.borrow_mut().logging_in.retain(|n| *n != name));
            if !params
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let why = s(params, "error");
                status(
                    app,
                    &crate::i18n::trf(
                        "{} の認証に失敗しました{}",
                        &[
                            &name,
                            &if why.is_empty() {
                                String::new()
                            } else {
                                format!(": {why}")
                            },
                        ],
                    ),
                    2,
                );
            }
            rpc("spage.mcp.reload", "config/mcpServer/reload", json!({}));
        }
        _ => {}
    }
}

/// 追加の後、フォームを空にする(書き込みが成功したとき)。
pub fn clear_form() {
    D.with(|d| d.borrow_mut().form = Form::default());
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    D.with(|d| *d.borrow_mut() = Data::default());
}
