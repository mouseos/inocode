//! 設定の「プラグイン」の、inocode のプラグインが説明書で宣言した設定(docs/plugin-spec.md、VS Code の
//! contributes.configuration と同じ分け方)。plugin/list の応答ごとに、入っているプラグインそれぞれの
//! plugins/settings/get を聞き、設定を持つものに「開く」の行を足す。開くと、その下に型に合わせた行を出す:
//! 文字は入力欄、enum のある文字は選択の欄(enumItemLabels の名前)、真偽はスイッチ、数は入力欄、
//! 配列は 1 行 1 つの複数行、秘密は伏せた入力欄(設定済みかどうかだけを見せる)。変えると plugins/settings/set。
//! 空にした値は消し、既定に戻す。

use crate::settings_page::{choice, plugins_shown, row, rpc, set_rows};
use crate::{AppState, AppWindow, SRow};
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::RefCell;

#[derive(Default)]
struct Data {
    /// The last answer of plugin/list.
    last: Option<Value>,
    /// The answers of plugins/settings/get of the plugins that declare settings, in the order listed.
    listings: Vec<(String, Value)>,
    /// The plugin whose settings are shown.
    open: Option<String>,
    /// The rows' plugin and setting, by the number in their id.
    fields: Vec<(String, Value)>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn status(app: &AppWindow, text: &str) {
    app.global::<AppState>().set_status(text.into());
    app.global::<AppState>().set_status_level(2);
}

/// The installed plugins of a plugin/list answer.
fn installed(v: &Value) -> Vec<String> {
    v.get("marketplaces")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|m| {
            m.get("plugins")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter(|p| p.get("installed").and_then(Value::as_bool) == Some(true))
        .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// The rows of the plugins page: the plugins' settings, then settings_plugins' rows. Asks each installed plugin
/// for its settings.
pub fn rows(v: &Value) -> Vec<SRow> {
    let ids = installed(v);
    D.with(|d| {
        let mut d = d.borrow_mut();
        d.last = Some(v.clone());
        d.listings.retain(|(id, _)| ids.contains(id));
    });
    for id in &ids {
        rpc(
            &format!("spage.plgopt.get:{id}"),
            "plugins/settings/get",
            json!({ "plugin": id }),
        );
    }
    compose(v)
}

fn compose(v: &Value) -> Vec<SRow> {
    let mut out = crate::settings_plugins::rows(v);
    let (listings, open) = D.with(|d| {
        let d = d.borrow();
        (d.listings.clone(), d.open.clone())
    });
    let mut fields: Vec<(String, Value)> = Vec::new();
    let mut extra: Vec<SRow> = Vec::new();
    if !listings.is_empty() {
        extra.push(row(
            "",
            &crate::i18n::tr("プラグインの設定"),
            "",
            "",
            6,
            false,
        ));
    }
    for (id, listing) in &listings {
        let settings = listing
            .get("settings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let shown = open.as_deref() == Some(id.as_str());
        extra.push(row(
            &format!("plgopt:{id}"),
            id,
            &crate::i18n::trf("{} 個の設定", &[&settings.len()]),
            &if shown {
                crate::i18n::tr("閉じる")
            } else {
                crate::i18n::tr("開く")
            },
            2,
            false,
        ));
        if !shown {
            continue;
        }
        for setting in settings {
            let at = fields.len();
            extra.extend(setting_rows(at, &setting));
            fields.push((id.clone(), setting));
        }
    }
    D.with(|d| d.borrow_mut().fields = fields);
    out.splice(0..0, extra);
    out
}

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The values of an `enum` setting and the names shown for them.
fn enum_of(setting: &Value) -> Option<(Vec<String>, Vec<String>)> {
    let list = |key: &str| -> Option<Vec<String>> {
        setting
            .get(key)?
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    let values = list("enum")?;
    let labels = list("enumItemLabels")
        .filter(|labels| labels.len() == values.len())
        .unwrap_or_else(|| values.clone());
    Some((values, labels))
}

fn add_line(desc: &mut String, line: &str) {
    if !desc.is_empty() {
        desc.push('\n');
    }
    desc.push_str(line);
}

/// The rows of one setting; `n` is its number in the ids.
fn setting_rows(n: usize, setting: &Value) -> Vec<SRow> {
    let text = |key: &str| setting.get(key).and_then(Value::as_str).unwrap_or("");
    let title = match text("title") {
        "" => text("key"),
        title => title,
    };
    let id = format!("plgset:{n}");
    let value = setting.get("value").unwrap_or(&Value::Null);
    let default = setting.get("default").unwrap_or(&Value::Null);
    let mut desc = text("description").to_string();
    if setting.get("sensitive") == Some(&Value::Bool(true)) {
        let set = setting.get("set") == Some(&Value::Bool(true));
        add_line(
            &mut desc,
            &if set {
                crate::i18n::tr("設定済み")
            } else {
                crate::i18n::tr("未設定")
            },
        );
        let mut rows = vec![row(
            &id,
            title,
            &desc,
            &if set {
                crate::i18n::tr("新しい値で置き換える")
            } else {
                crate::i18n::tr("値を入力して Enter")
            },
            9,
            false,
        )];
        if set {
            rows.push(row(
                &format!("plgclr:{n}"),
                "",
                "",
                &crate::i18n::tr("クリア"),
                2,
                false,
            ));
        }
        return rows;
    }
    if !default.is_null() {
        let shown = match (enum_of(setting), default.as_str()) {
            (Some((values, labels)), Some(d)) => values
                .iter()
                .position(|v| v == d)
                .map(|i| labels[i].clone())
                .unwrap_or_else(|| d.to_string()),
            _ => match default {
                Value::Array(items) => items.iter().map(text_of).collect::<Vec<_>>().join("、"),
                Value::Bool(on) => {
                    if *on {
                        crate::i18n::tr("オン")
                    } else {
                        crate::i18n::tr("オフ")
                    }
                }
                other => text_of(other),
            },
        };
        add_line(&mut desc, &crate::i18n::trf("既定: {}", &[&shown]));
    }
    if let Some((values, labels)) = enum_of(setting) {
        let current = value.as_str().or(default.as_str()).unwrap_or("");
        let label = values
            .iter()
            .position(|v| v == current)
            .map(|i| labels[i].clone())
            .unwrap_or_default();
        let mut r = choice(&id, title, &label, labels);
        r.desc = desc.into();
        return vec![r];
    }
    match text("type") {
        "boolean" => {
            let on = value.as_bool().or(default.as_bool()).unwrap_or(false);
            vec![row(&id, title, &desc, "", 1, on)]
        }
        "array" => {
            let lines = value
                .as_array()
                .map(|items| items.iter().map(text_of).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default();
            add_line(&mut desc, &crate::i18n::tr("1 行に 1 つ"));
            vec![row(&id, title, &desc, &lines, 8, false)]
        }
        _ => vec![row(&id, title, &desc, &text_of(value), 5, false)],
    }
}

/// What the person typed, as the setting's value; `Ok(None)` when it is empty (the value is removed).
fn typed_value(setting: &Value, text: &str) -> Result<Option<Value>, String> {
    let kind = setting
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("string");
    if kind == "array" {
        let items: Vec<Value> =
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(
                    |line| match setting.pointer("/items/type").and_then(Value::as_str) {
                        None | Some("string") => Value::String(line.to_string()),
                        Some(_) => serde_json::from_str(line)
                            .unwrap_or_else(|_| Value::String(line.into())),
                    },
                )
                .collect();
        return Ok((!items.is_empty()).then_some(Value::Array(items)));
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match kind {
        "integer" => text
            .parse::<i64>()
            .map(|n| Some(json!(n)))
            .map_err(|_| crate::i18n::tr("整数を入力してください")),
        "number" => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(|n| Some(Value::Number(n)))
            .ok_or_else(|| crate::i18n::tr("数値を入力してください")),
        _ => Ok(Some(Value::String(text.to_string()))),
    }
}

fn field(id: &str, prefix: &str) -> Option<(String, Value)> {
    let n = id.strip_prefix(prefix)?.parse::<usize>().ok()?;
    D.with(|d| d.borrow().fields.get(n).cloned())
}

fn save(plugin: &str, setting: &Value, value: Value) {
    let key = setting.get("key").and_then(Value::as_str).unwrap_or("");
    rpc(
        &format!("spage.plgopt.set:{plugin}"),
        "plugins/settings/set",
        json!({ "plugin": plugin, "key": key, "value": value }),
    );
}

/// Draw the page again from the last plugin/list, when it is open.
fn redraw(app: &AppWindow) {
    let last = D.with(|d| d.borrow().last.clone());
    if let Some(v) = last.filter(|_| plugins_shown(app)) {
        set_rows(app, compose(&v));
    }
}

/// The buttons' rows. True when the row was this page's.
pub fn action(app: &AppWindow, id: &str) -> bool {
    if let Some(picked) = id.strip_prefix("plgopt:") {
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.open = match d.open.as_deref() == Some(picked) {
                true => None,
                false => Some(picked.to_string()),
            };
        });
        redraw(app);
        return true;
    }
    if id.starts_with("plgclr:") {
        if let Some((plugin, setting)) = field(id, "plgclr:") {
            save(&plugin, &setting, Value::Null);
        }
        return true;
    }
    false
}

pub fn toggle(id: &str, on: bool) -> bool {
    let Some((plugin, setting)) = field(id, "plgset:") else {
        return false;
    };
    save(&plugin, &setting, json!(on));
    true
}

pub fn choose(id: &str, index: usize) -> bool {
    let Some((plugin, setting)) = field(id, "plgset:") else {
        return false;
    };
    if let Some(value) = enum_of(&setting).and_then(|(values, _)| values.get(index).cloned()) {
        save(&plugin, &setting, json!(value));
    }
    true
}

pub fn text(app: &AppWindow, id: &str, text: &str) -> bool {
    let Some((plugin, setting)) = field(id, "plgset:") else {
        return false;
    };
    match typed_value(&setting, text) {
        Ok(value) => save(&plugin, &setting, value.unwrap_or(Value::Null)),
        Err(why) => status(app, &why),
    }
    true
}

/// The answers of this page's requests. True when the request was this page's.
pub fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    if let Some(id) = tag.strip_prefix("spage.plgopt.get:") {
        let declares = result.as_ref().ok().filter(|v| {
            v.get("settings")
                .and_then(Value::as_array)
                .is_some_and(|settings| !settings.is_empty())
        });
        let order = D.with(|d| d.borrow().last.as_ref().map(installed).unwrap_or_default());
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.listings.retain(|(listed, _)| listed != id);
            if let Some(listing) = declares {
                d.listings.push((id.to_string(), listing.clone()));
                d.listings.sort_by_key(|(listed, _)| {
                    order.iter().position(|o| o == listed).unwrap_or(usize::MAX)
                });
            }
        });
        redraw(app);
        return true;
    }
    if let Some(id) = tag.strip_prefix("spage.plgopt.set:") {
        if let Err(e) = result {
            status(
                app,
                &crate::i18n::trf(
                    "設定を保存できませんでした: {}",
                    &[&crate::errmsg::short(e)],
                ),
            );
        }
        rpc(
            &format!("spage.plgopt.get:{id}"),
            "plugins/settings/get",
            json!({ "plugin": id }),
        );
        return true;
    }
    false
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    D.with(|d| *d.borrow_mut() = Data::default());
}

#[cfg(test)]
mod tests {
    use super::{enum_of, installed, typed_value};
    use serde_json::json;

    #[test]
    fn typed_text_becomes_a_value_of_the_settings_type() {
        let of = |setting, text| typed_value(&setting, text);
        assert_eq!(of(json!({"type": "string"}), " a "), Ok(Some(json!("a"))));
        assert_eq!(of(json!({"type": "string"}), ""), Ok(None));
        assert_eq!(of(json!({"type": "integer"}), "42"), Ok(Some(json!(42))));
        assert!(of(json!({"type": "integer"}), "4.5").is_err());
        assert_eq!(of(json!({"type": "number"}), "4.5"), Ok(Some(json!(4.5))));
        assert!(of(json!({"type": "number"}), "x").is_err());
        assert_eq!(
            of(
                json!({"type": "array", "items": {"type": "string"}}),
                "a.example\n\n b.example "
            ),
            Ok(Some(json!(["a.example", "b.example"])))
        );
        assert_eq!(
            of(
                json!({"type": "array", "items": {"type": "number"}}),
                "1\n2"
            ),
            Ok(Some(json!([1, 2])))
        );
        assert_eq!(of(json!({"type": "array"}), "\n"), Ok(None));
    }

    #[test]
    fn an_enum_is_shown_by_its_labels() {
        let setting = json!({"enum": ["google", "bing"], "enumItemLabels": ["Google", "Bing"]});
        assert_eq!(
            enum_of(&setting),
            Some((
                vec!["google".to_string(), "bing".to_string()],
                vec!["Google".to_string(), "Bing".to_string()]
            ))
        );
        let bare = json!({"enum": ["a"], "enumItemLabels": ["A", "B"]});
        assert_eq!(enum_of(&bare), Some((vec!["a".into()], vec!["a".into()])));
        assert_eq!(enum_of(&json!({"type": "string"})), None);
    }

    #[test]
    fn only_installed_plugins_are_asked_for_settings() {
        let list = json!({"marketplaces": [{"plugins": [
            {"id": "a@x", "installed": true},
            {"id": "b@x", "installed": false},
        ]}, {"plugins": [{"id": "c@y", "installed": true}]}]});
        assert_eq!(installed(&list), ["a@x", "c@y"]);
    }
}
