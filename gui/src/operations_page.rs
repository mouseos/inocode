//! The section of what was done and who allowed it (docs/evidence/operation-history.md).
//! ui/operations_page.slint.

use crate::i18n::{tr, trf};
use crate::settings_page::rpc;
use crate::state::{strings, STATE};
use crate::{AppWindow, OperationRow, OperationsState};
use chrono::{DateTime, Datelike, Local, TimeZone};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

const PAGE: usize = 100;

thread_local! {
    static SHOWN: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// "今日", "昨日" or the date.
pub(crate) fn day_label(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        tr("今日")
    } else if Some(day) == today.pred_opt() {
        tr("昨日")
    } else if day.year() == today.year() {
        trf("{}月{}日", &[&day.month(), &day.day()])
    } else {
        trf("{}年{}月{}日", &[&day.year(), &day.month(), &day.day()])
    }
}

pub(crate) fn mode_name(mode: &str) -> String {
    match mode {
        "on-request" => tr("承認を依頼"),
        "auto" => tr("代わりに承認"),
        "full" => tr("フルアクセス"),
        "ask" => tr("変更のたびに確認"),
        "default" => tr("既定"),
        other => other.into(),
    }
}

fn what(v: &Value) -> String {
    let target = v["target"].as_str().unwrap_or_default();
    let line = target.split_whitespace().collect::<Vec<_>>().join(" ");
    let (name, target) = match v["tool"].as_str().unwrap_or_default() {
        "shell" => (tr("コマンド"), line),
        "read" => (tr("ファイルの読み取り"), line),
        "edit" | "edits" | "write" => (tr("ファイルの編集"), line),
        "fetch" => (tr("ウェブページの取得"), line),
        "search" => (tr("ウェブ検索"), line),
        "schedule" => (tr("定期実行"), line),
        "approval_mode" => (tr("承認方法の変更"), mode_name(target)),
        "allowed_models" => (tr("使うモデルの変更"), models(target)),
        other => (other.to_string(), line),
    };
    match target.is_empty() {
        true => name,
        false => format!("{name} · {target}"),
    }
}

/// The list of `allowed_models` in words.
fn models(target: &str) -> String {
    let Ok(Value::Array(all)) = serde_json::from_str::<Value>(target) else {
        return tr("制限なし");
    };
    let name = |one: &Value| {
        let provider = crate::client::gui_provider(one["provider"].as_str().unwrap_or_default());
        let provider = crate::settings_page::provider_name(&provider);
        match one["model"].as_str() {
            Some(model) => format!("{provider}/{model}"),
            None => provider,
        }
    };
    all.iter().map(name).collect::<Vec<_>>().join(", ")
}

/// Who decided, and what goes under it: where the person was, or the mode that asks nobody.
fn decided(v: &Value, far: bool) -> (String, String) {
    let refused = v["outcome"] == "refused";
    let who = match (v["by"].as_str().unwrap_or_default(), refused) {
        ("person", _) if matches!(v["tool"].as_str(), Some("approval_mode" | "allowed_models")) => {
            tr("自分が変更")
        }
        ("person", false) => tr("自分が許可"),
        ("person", true) => tr("自分が拒否"),
        ("earlier", _) => tr("以前の許可を適用"),
        ("reviewer", false) => tr("自動審査が許可"),
        ("reviewer", true) => tr("自動審査が拒否"),
        ("hook", false) => tr("フックが許可"),
        ("hook", true) => tr("フックが拒否"),
        ("rule", false) => tr("ルールで許可"),
        ("rule", true) => tr("ルールで拒否"),
        ("mode", _) => tr("確認なし"),
        _ => tr("許可がないため中止"),
    };
    let place = match v["place"]["kind"].as_str() {
        Some("remote") => trf(
            "リモート {}",
            &[&v["place"]["address"].as_str().unwrap_or_default()],
        ),
        // The computer the server runs on, which is not the one of the window then.
        Some(_) if far => tr("接続先の PC"),
        Some(_) => tr("この PC"),
        None if v["by"] == "mode" => trf(
            "{}モード",
            &[&mode_name(v["reason"].as_str().unwrap_or_default())],
        ),
        None => String::new(),
    };
    (who, place.trim().to_string())
}

fn rows(all: &[Value], now: DateTime<Local>, far: bool) -> Vec<OperationRow> {
    let mut last = String::new();
    all.iter()
        .filter_map(|v| {
            let at = local(v["at"].as_i64()?)?;
            let day = day_label(at, now);
            let first = day != last;
            last = day.clone();
            let title = match v["title"].as_str() {
                None => tr("削除したチャット"),
                Some("") => tr("(無題)"),
                Some(title) => title.to_string(),
            };
            let chat = match v["project"].as_str().map(crate::hosts::folder_name) {
                Some(folder) if !folder.is_empty() => format!("{title} · {folder}"),
                _ => title,
            };
            let (who, place) = decided(v, far);
            let mut what = what(v);
            if v["outcome"] == "failed" {
                what = format!("{what} · {}", tr("失敗"));
            }
            Some(OperationRow {
                day: if first { day } else { String::new() }.into(),
                time: at.format("%H:%M").to_string().into(),
                what: what.into(),
                chat: chat.into(),
                who: who.into(),
                place: place.into(),
                refused: v["outcome"] == "refused",
            })
        })
        .collect()
}

fn active() -> Option<i64> {
    STATE.with(|s| s.borrow().active.parse().ok())
}

pub(crate) fn open(app: &AppWindow) {
    let g = app.global::<OperationsState>();
    let mut scopes = vec![tr("すべてのチャット")];
    if active().is_some() {
        scopes.push(tr("現在のチャット"));
    }
    g.set_scopes(strings(scopes));
    g.set_scope(0);
    read(app);
}

fn read(app: &AppWindow) {
    SHOWN.with(|s| s.borrow_mut().clear());
    let g = app.global::<OperationsState>();
    g.set_rows(ModelRc::default());
    g.set_note("".into());
    g.set_more(false);
    ask(app, Value::Null);
}

fn ask(app: &AppWindow, before: Value) {
    let g = app.global::<OperationsState>();
    g.set_loading(true);
    let thread = active().filter(|_| g.get_scope() == 1);
    rpc(
        &format!("spage.operations.{}:{before}", g.get_scope()),
        "inocode/operations/list",
        json!({ "thread_id": thread, "before": before, "limit": PAGE }),
    );
}

fn last_id() -> Value {
    SHOWN.with(|s| s.borrow().last().map_or(Value::Null, |v| v["id"].clone()))
}

pub(crate) fn install(app: &AppWindow) {
    let g = app.global::<OperationsState>();
    let weak = app.as_weak();
    g.on_choose(move |i| {
        let Some(app) = weak.upgrade() else { return };
        app.global::<OperationsState>().set_scope(i);
        read(&app);
    });
    let weak = app.as_weak();
    g.on_load_more(move || {
        if let Some(app) = weak.upgrade() {
            ask(&app, last_id());
        }
    });
}

/// The answers of this section. False when `tag` is not one of its.
pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(asked) = tag.strip_prefix("spage.operations.") else {
        return false;
    };
    let g = app.global::<OperationsState>();
    // The answer to what was shown before.
    if asked != format!("{}:{}", g.get_scope(), last_id()) {
        return true;
    }
    g.set_loading(false);
    match result {
        Ok(v) => {
            let more = v["operations"].as_array().cloned().unwrap_or_default();
            g.set_more(more.len() == PAGE);
            let rows = SHOWN.with(|s| {
                let mut s = s.borrow_mut();
                s.extend(more);
                rows(&s, Local::now(), crate::hosts::remote())
            });
            g.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        }
        Err(e) => g.set_note(crate::errmsg::short(e).into()),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_who_allowed_it_and_from_where() {
        let now = Local.with_ymd_and_hms(2026, 12, 30, 16, 0, 0).unwrap();
        let at = |hours: i64| (now - chrono::TimeDelta::hours(hours)).timestamp_millis();
        let all = [
            json!({"id": 4, "at": at(1), "title": "T", "project": null, "tool": "shell",
                   "target": "npm\npublish", "outcome": "done", "by": "person",
                   "place": {"kind": "remote", "address": "192.0.2.7"}}),
            json!({"id": 3, "at": at(2), "title": null, "project": null, "tool": "read",
                   "target": ".env", "outcome": "refused", "by": "person",
                   "place": {"kind": "local"}}),
            json!({"id": 2, "at": at(24), "title": "", "project": null, "tool": "edit",
                   "target": "a.rs", "outcome": "failed", "by": "mode", "reason": "on-request",
                   "place": null}),
            json!({"id": 1, "at": at(24 * 20), "title": "T", "project": null,
                   "tool": "allowed_models", "target": "[{\"provider\":\"p\",\"model\":\"m\"}]",
                   "outcome": "done", "by": "person", "place": {"kind": "local"}}),
        ];
        let rows = rows(&all, now, false);
        let days: Vec<&str> = rows.iter().map(|r| r.day.as_str()).collect();
        assert_eq!(days, ["今日", "", "昨日", "12月10日"]);
        assert_eq!(rows[0].what, "コマンド · npm publish");
        assert_eq!(
            (rows[0].who.as_str(), rows[0].place.as_str()),
            ("自分が許可", "リモート 192.0.2.7")
        );
        assert!(rows[1].refused);
        assert_eq!(rows[1].chat, "削除したチャット");
        assert_eq!(
            (rows[1].who.as_str(), rows[1].place.as_str()),
            ("自分が拒否", "この PC")
        );
        assert_eq!(rows[2].what, "ファイルの編集 · a.rs · 失敗");
        assert_eq!(
            (rows[2].who.as_str(), rows[2].place.as_str()),
            ("確認なし", "承認を依頼モード")
        );
        assert_eq!(rows[3].what, "使うモデルの変更 · p/m");
        assert_eq!(rows[3].who, "自分が変更");
        assert_eq!(decided(&all[1], true).1, "接続先の PC");
    }
}
