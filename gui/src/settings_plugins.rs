//! 設定の「プラグイン」: マーケットプレースごとのプラグインの一覧、インストール、アンインストール、
//! 有効・無効、マーケットプレースの追加・削除・更新。構造と文言は Codex Desktop の設定(plugins.card.*)に合わせる。
//!
//! plugin/list、plugin/preview、plugin/install、plugin/uninstall、marketplace/add|remove|upgrade、
//! config/value/write(plugins."<id>".enabled)。
//!
//! インストールは、まず plugins/preview で取ってきて、承認の要るもの(inocode のプラグイン)は
//! 中身を日本語の行で見せ、「承認してインストール」で入れる(docs/plugin-spec.md の Q10)。

use crate::settings_page::{refresh_plugins, row, rpc};
use crate::state::STATE;
use crate::{AppState, AppWindow, SRow};
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::RefCell;

#[derive(Clone)]
struct Item {
    id: String,
    name: String,
    marketplace: String,
    path: Option<String>,
}

#[derive(Default)]
struct Data {
    items: Vec<Item>,
    marketplaces: Vec<String>,
    source: String,
    busy: Vec<String>,
    /// 承認を待つプラグインの id と、plugins/preview の items。
    asking: Option<(String, Vec<Value>)>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn status(app: &AppWindow, text: &str, level: i32) {
    app.global::<AppState>().set_status(text.into());
    app.global::<AppState>().set_status_level(level);
}

/// plugin/list の引数
pub fn list_params() -> Value {
    let cwd = STATE.with(|st| st.borrow().active_cwd.clone());
    if cwd.is_empty() {
        json!({})
    } else {
        json!({ "cwds": [cwd] })
    }
}

/// 見出しごとのプラグイン(マーケットプレースと組)。おすすめを先頭にまとめ、元の一覧には重ねて出さない。
fn groups(list: &[Value]) -> Vec<(String, Vec<(&Value, &Value)>)> {
    let mut recommended = Vec::new();
    let mut groups = Vec::new();
    for m in list {
        let title = m
            .get("interface")
            .and_then(|i| i.get("displayName"))
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or(s(m, "name"));
        let (first, rest): (Vec<_>, Vec<_>) = m
            .get("plugins")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|p| (m, p))
            .partition(|(_, p)| p.get("recommended") == Some(&Value::Bool(true)));
        recommended.extend(first);
        groups.push((title.to_string(), rest));
    }
    if !recommended.is_empty() {
        groups.insert(0, (crate::i18n::tr("おすすめ"), recommended));
    }
    groups
}

/// 画面の行。v は plugin/list の応答。
pub fn rows(v: &Value) -> Vec<SRow> {
    let mut out: Vec<SRow> = Vec::new();
    let mut items: Vec<Item> = Vec::new();
    let mut marketplaces: Vec<String> = Vec::new();
    let busy = D.with(|d| d.borrow().busy.clone());
    let asking = D.with(|d| d.borrow().asking.clone());
    let list = v
        .get("marketplaces")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for m in &list {
        marketplaces.push(s(m, "name").to_string());
    }
    for (title, plugins) in groups(&list) {
        out.push(row("", &title, "", "", 6, false));
        for (m, p) in plugins {
            let mname = s(m, "name");
            let path = m.get("path").and_then(Value::as_str).map(str::to_string);
            let idx = items.len();
            let name = s(p, "name");
            let id = s(p, "id");
            items.push(Item {
                id: id.to_string(),
                name: name.to_string(),
                marketplace: mname.to_string(),
                path,
            });
            let iface = p.get("interface");
            let shown = iface
                .and_then(|i| i.get("displayName"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .unwrap_or(name);
            let desc = iface
                .and_then(|i| i.get("shortDescription"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let installed = p.get("installed").and_then(Value::as_bool).unwrap_or(false);
            let working = busy.iter().any(|b| b == id);
            if installed {
                let enabled = p.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                out.push(row(&format!("plgen:{idx}"), shown, desc, "", 1, enabled));
                out.push(row(
                    &format!("plgdel:{idx}"),
                    "",
                    "",
                    &if working {
                        crate::i18n::tr("アンインストール中")
                    } else {
                        crate::i18n::tr("アンインストール")
                    },
                    2,
                    false,
                ));
            } else {
                let disabled = s(p, "availability")
                    .to_ascii_lowercase()
                    .contains("unavailable")
                    || p.get("disabledReason")
                        .map(|r| r.is_string())
                        .unwrap_or(false);
                let label = if working {
                    crate::i18n::tr("インストール中")
                } else if disabled {
                    crate::i18n::tr("利用できません")
                } else {
                    crate::i18n::tr("インストール")
                };
                out.push(row(
                    &format!("plginst:{idx}"),
                    shown,
                    desc,
                    &label,
                    2,
                    false,
                ));
                if let Some((_, items)) = asking.as_ref().filter(|(asked, _)| asked == id) {
                    out.push(row(
                        "",
                        &crate::i18n::tr("インストール前に確認してください"),
                        "",
                        "",
                        0,
                        false,
                    ));
                    for (title, detail) in items.iter().map(shown_item) {
                        out.push(row("", &title, &detail, "", 0, false));
                    }
                    out.push(row(
                        &format!("plgok:{idx}"),
                        "",
                        "",
                        &crate::i18n::tr("承認してインストール"),
                        2,
                        false,
                    ));
                    out.push(row(
                        &format!("plgno:{idx}"),
                        "",
                        "",
                        &crate::i18n::tr("キャンセル"),
                        2,
                        false,
                    ));
                }
            }
        }
    }
    if items.is_empty() {
        out.insert(
            0,
            row(
                "",
                &crate::i18n::tr("インストールできるプラグインはありません"),
                "",
                "",
                0,
                false,
            ),
        );
    }
    for e in v
        .get("marketplaceLoadErrors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        out.push(row(
            "",
            &crate::i18n::trf("{} を読み込めませんでした", &[&s(e, "marketplaceName")]),
            s(e, "message"),
            "",
            0,
            false,
        ));
    }
    out.push(row(
        "",
        &crate::i18n::tr("マーケットプレース"),
        "",
        "",
        6,
        false,
    ));
    for (i, m) in marketplaces.iter().enumerate() {
        out.push(row(
            &format!("plgmdel:{i}"),
            m,
            "",
            &crate::i18n::tr("削除"),
            2,
            false,
        ));
    }
    let src = D.with(|d| d.borrow().source.clone());
    out.push(row(
        "plgf:source",
        &crate::i18n::tr("ソース(Git のリポジトリかフォルダー)"),
        "",
        &src,
        5,
        false,
    ));
    out.push(row("plg-madd", "", "", &crate::i18n::tr("追加"), 2, false));
    out.push(row(
        "plg-mup",
        "",
        "",
        &crate::i18n::tr("すべて更新"),
        2,
        false,
    ));
    D.with(|d| {
        let mut d = d.borrow_mut();
        d.items = items;
        d.marketplaces = marketplaces;
    });
    out
}

fn op(tag: &str, method: &str, params: Value) {
    rpc(tag, method, params);
}

fn names(item: &Value, key: &str) -> String {
    item.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|name| {
            if name == "*" {
                crate::i18n::tr("すべて")
            } else {
                name.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// 宣言された通信先・ファイル・プログラムを読める形に。知らない形は JSON のまま。
fn declared(what: &str, value: &Value) -> String {
    match what {
        "network" if value.get("hosts").is_some() => names(value, "hosts"),
        "files" => ["read", "write"]
            .into_iter()
            .filter(|key| value.get(key).is_some())
            .map(|key| {
                let label = if key == "read" {
                    crate::i18n::tr("読み取り")
                } else {
                    crate::i18n::tr("書き込み")
                };
                format!("{label}:{}", names(value, key))
            })
            .collect::<Vec<_>>()
            .join(" / "),
        "process" if value.get("exec").is_some() => value["exec"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|exec| {
                std::iter::once(exec.get("command").and_then(Value::as_str).unwrap_or(""))
                    .chain(
                        exec.get("args")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str),
                    )
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect::<Vec<_>>()
            .join("、"),
        _ => value.to_string(),
    }
}

/// plugins/preview の items の 1 つを、見出しと中身の行に。
fn shown_item(item: &Value) -> (String, String) {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
    let pair = |title: &str, detail: String| (title.to_string(), detail);
    match text("kind") {
        "server" => {
            let mut shown = match (item.get("command"), item.get("host")) {
                (Some(_), _) => pair(
                    &crate::i18n::tr("実行するプログラム(サンドボックス外)"),
                    text("command").to_string(),
                ),
                (None, Some(_)) => pair(&crate::i18n::tr("接続先"), text("host").to_string()),
                (None, None) => pair(
                    &crate::i18n::tr("MCP サーバー"),
                    crate::i18n::trf("{}: コマンドも接続先も指定されていません", &[&text("name")]),
                ),
            };
            if item.get("variables").is_some() {
                shown.1.push_str(&crate::i18n::trf(
                    "\n使用する環境変数: {}(mcp.json の pluginVariables に指定した場合のみ渡す)",
                    &[&names(item, "variables")],
                ));
            }
            shown
        }
        "unused" => pair(
            &crate::i18n::tr("InoCode では使用しない項目"),
            names(item, "parts"),
        ),
        "version" => pair(&crate::i18n::tr("バージョン"), text("version").to_string()),
        "permission" => pair(
            &match text("permission") {
                "browser" => crate::i18n::tr("権限: ブラウザーの操作とページの読み取り"),
                "provider" => crate::i18n::tr("権限: 会話全体と API キーの受け取り"),
                _ => crate::i18n::tr("権限: バックグラウンドプロセスの実行"),
            },
            String::new(),
        ),
        "hooks" => pair(
            &crate::i18n::tr("権限: 次のタイミングでの停止と介入"),
            names(item, "events"),
        ),
        "declares" => pair(
            &match text("what") {
                "network" => crate::i18n::tr("通信先"),
                "files" => crate::i18n::tr("ファイル"),
                _ => crate::i18n::tr("起動するプログラム"),
            },
            declared(text("what"), item.get("value").unwrap_or(&Value::Null)),
        ),
        "not_enforced" => pair(
            &crate::i18n::tr("※ 通信・ファイル・プログラムの宣言は強制されません"),
            crate::i18n::tr("このプラグインのプログラムは、あなたと同じことができます"),
        ),
        "parts" => pair(
            &match text("what") {
                "views" => crate::i18n::tr("画面"),
                "commands" => crate::i18n::tr("コマンド"),
                "keybindings" => crate::i18n::tr("キー割り当て"),
                _ => crate::i18n::tr("バックグラウンドプロセス"),
            },
            names(item, "names"),
        ),
        "programs" => pair(
            &crate::i18n::tr("ダウンロードするプログラム"),
            format!("{}\nSHA-256 {}", text("url"), text("sha256")),
        ),
        "runnable" => pair(
            &crate::i18n::tr("スキル内の実行可能ファイル"),
            names(item, "files"),
        ),
        _ => pair(
            &crate::i18n::tr("インストール済みバージョンからの変更点"),
            names(item, "parts"),
        ),
    }
}

/// インストールの引数。plugin/preview も同じ。
fn install_params(it: &Item) -> Value {
    let mut params = json!({ "pluginName": it.name });
    match &it.path {
        Some(p) => params["marketplacePath"] = json!(p),
        None => params["remoteMarketplaceName"] = json!(it.marketplace),
    }
    params
}

/// ボタンの行。使ったら true。
pub fn action(app: &AppWindow, id: &str) -> bool {
    let item = |s: &str| {
        s.parse::<usize>()
            .ok()
            .and_then(|i| D.with(|d| d.borrow().items.get(i).cloned()))
    };
    if let Some(i) = id.strip_prefix("plginst:") {
        let Some(it) = item(i) else { return true };
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.asking = None;
            d.busy.push(it.id.clone());
        });
        op("spage.plg.preview", "plugin/preview", install_params(&it));
        refresh_plugins(app);
        return true;
    }
    if let Some(i) = id.strip_prefix("plgok:") {
        let Some(it) = item(i) else { return true };
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.asking = None;
            d.busy.push(it.id.clone());
        });
        op("spage.plg.install", "plugin/install", install_params(&it));
        refresh_plugins(app);
        return true;
    }
    if id.starts_with("plgno:") {
        D.with(|d| d.borrow_mut().asking = None);
        refresh_plugins(app);
        return true;
    }
    if let Some(i) = id.strip_prefix("plgdel:") {
        let Some(it) = item(i) else { return true };
        D.with(|d| d.borrow_mut().busy.push(it.id.clone()));
        op(
            "spage.plg.uninstall",
            "plugin/uninstall",
            json!({ "pluginId": it.id }),
        );
        refresh_plugins(app);
        return true;
    }
    if let Some(i) = id.strip_prefix("plgmdel:") {
        if let Some(name) = i
            .parse::<usize>()
            .ok()
            .and_then(|i| D.with(|d| d.borrow().marketplaces.get(i).cloned()))
        {
            op(
                "spage.plg.op",
                "marketplace/remove",
                json!({ "marketplaceName": name }),
            );
        }
        return true;
    }
    match id {
        "plg-madd" => {
            let source = D.with(|d| d.borrow().source.trim().to_string());
            if source.is_empty() {
                status(app, &crate::i18n::tr("ソースを入力してください"), 2);
            } else {
                op(
                    "spage.plg.madd",
                    "marketplace/add",
                    json!({ "source": source }),
                );
            }
            true
        }
        "plg-mup" => {
            op("spage.plg.op", "marketplace/upgrade", json!({}));
            true
        }
        _ => false,
    }
}

/// スイッチの行(有効・無効)。
pub fn toggle(id: &str, on: bool) -> bool {
    let Some(i) = id.strip_prefix("plgen:") else {
        return false;
    };
    let Some(it) = i
        .parse::<usize>()
        .ok()
        .and_then(|i| D.with(|d| d.borrow().items.get(i).cloned()))
    else {
        return true;
    };
    // the id may hold dots: it is one quoted part of the key path
    let quoted = it.id.replace('\\', "\\\\").replace('"', "\\\"");
    rpc(
        "spage.plg.cfg",
        "config/value/write",
        json!({ "keyPath": format!("plugins.\"{quoted}\".enabled"), "value": on, "mergeStrategy": "replace" }),
    );
    true
}

pub fn text(id: &str, value: &str) -> bool {
    if id != "plgf:source" {
        return false;
    }
    D.with(|d| d.borrow_mut().source = value.to_string());
    true
}

/// この画面の RPC の応答。使ったら true。
pub fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let fail =
        |what: &str, e: &str| status(app, &format!("{what}: {}", crate::errmsg::short(e)), 2);
    match tag {
        "spage.plg.preview" => {
            let id = result
                .as_ref()
                .ok()
                .and_then(|v| v.get("plugin"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let approve = result
                .as_ref()
                .ok()
                .and_then(|v| v.get("approve"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let installing = D.with(|d| {
                let mut d = d.borrow_mut();
                let it = id
                    .as_ref()
                    .and_then(|id| d.items.iter().find(|it| &it.id == id).cloned());
                match (result, it) {
                    (Ok(v), Some(it)) if approve => {
                        d.busy.retain(|b| b != &it.id);
                        let items = v
                            .get("items")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        d.asking = Some((it.id, items));
                        None
                    }
                    // 承認の要らないものは、見せたものをそのまま入れる
                    (Ok(_), Some(it)) => Some(it),
                    _ => {
                        d.busy.clear();
                        None
                    }
                }
            });
            match (result, installing) {
                (Err(e), _) => fail(&crate::i18n::tr("プラグインを取得できませんでした"), e),
                (Ok(_), Some(it)) => op("spage.plg.install", "plugin/install", install_params(&it)),
                _ => {}
            }
            refresh_plugins(app);
            true
        }
        "spage.plg.install" | "spage.plg.uninstall" => {
            D.with(|d| d.borrow_mut().busy.clear());
            match result {
                Ok(_) => {}
                Err(e) => fail(
                    &if tag == "spage.plg.install" {
                        crate::i18n::tr("プラグインをインストールできませんでした")
                    } else {
                        crate::i18n::tr("プラグインをアンインストールできませんでした")
                    },
                    e,
                ),
            }
            refresh_plugins(app);
            true
        }
        "spage.plg.madd" | "spage.plg.op" | "spage.plg.cfg" => {
            match result {
                Ok(_) => {
                    if tag == "spage.plg.madd" {
                        D.with(|d| d.borrow_mut().source.clear());
                    }
                }
                Err(e) => fail(
                    &match tag {
                        "spage.plg.madd" => {
                            crate::i18n::tr("マーケットプレースを追加できませんでした")
                        }
                        "spage.plg.cfg" => crate::i18n::tr("プラグインを更新できませんでした"),
                        _ => crate::i18n::tr("マーケットプレースを更新できませんでした"),
                    },
                    e,
                ),
            }
            refresh_plugins(app);
            true
        }
        _ => false,
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    D.with(|d| *d.borrow_mut() = Data::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommended_plugins_come_first_and_once() {
        let plugin = |id: &str, recommended: bool| json!({"id": id, "name": id, "installed": false, "recommended": recommended});
        let list = [
            json!({"name": "theirs", "plugins": [plugin("a", false)]}),
            json!({"name": "own", "plugins": [plugin("b", false), plugin("c", true)]}),
        ];
        let shown: Vec<(String, Vec<(&str, &str)>)> = groups(&list)
            .into_iter()
            .map(|(title, plugins)| {
                let ids = plugins.iter().map(|(m, p)| (s(m, "name"), s(p, "id")));
                (title, ids.collect())
            })
            .collect();
        assert_eq!(
            shown,
            [
                (crate::i18n::tr("おすすめ"), vec![("own", "c")]),
                ("theirs".to_string(), vec![("theirs", "a")]),
                ("own".to_string(), vec![("own", "b")]),
            ]
        );
        assert_eq!(groups(&list[..1]).len(), 1);
    }
}
