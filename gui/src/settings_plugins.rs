//! プラグインが持ち込むもの(plugins/preview の items)を、人が読む見出しと中身にする。

use serde_json::Value;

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
pub(crate) fn shown_item(item: &Value) -> (String, String) {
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
