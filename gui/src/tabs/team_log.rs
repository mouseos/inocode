//! チームタブの記録: 停滞と相談役(S4)、エージェント間メッセージ(S5)、圧縮と退避した出力(S6)。
//! inocode/advisor/events と通知 inocode/advisor/event、inocode/messages/list と通知 inocode/messages/appended、
//! inocode/compaction/state と通知 inocode/compaction/event、inocode/toolOutput/list|read、
//! inocode/metrics/markFalsePositive を使う。

use super::Host;
use crate::client::Event;
use crate::{AppWindow, LogRow, MetricRow, TeamState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

const TAG_ADVISOR: &str = "team.advisor";
const TAG_MESSAGES: &str = "team.messages";
const TAG_COMPACTION: &str = "team.compaction";
const TAG_OUTPUTS: &str = "team.outputs";
const TAG_OUTPUT_READ: &str = "team.output.read";
const TAG_FALSE_POSITIVE: &str = "team.falsePositive";

#[derive(Default)]
struct L {
    thread_id: String,
    advisor: Vec<Value>,
    messages: Vec<Value>,
    /// 0 = すべて、1.. = agents の並び
    filter: usize,
    outputs: Vec<Value>,
    /// 退避した出力の本文(id -> 読み込んだ本文)
    output_text: Vec<(String, String)>,
    open: HashSet<String>,
    /// 画面に出している行のキー(開閉とボタンの対象を引くため)
    advisor_keys: Vec<usize>,
    message_keys: Vec<usize>,
    output_ids: Vec<String>,
}

thread_local! {
    static L: RefCell<L> = RefCell::new(L::default());
}

// ------------------------------------------------------------------ pure helpers (tested)

/// 2026-11-11 の UTC "11-11 05:00"
pub fn time_label(ms: i64) -> String {
    let t = super::team::rfc3339(ms / 1000);
    format!("{} {}", &t[5..10], &t[11..16])
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn first_line(t: &str, max: usize) -> String {
    let line = t.lines().next().unwrap_or("");
    let cut: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        format!("{cut}…")
    } else {
        cut
    }
}

fn trigger_label(t: &str) -> String {
    match t {
        "same_failure" => crate::i18n::tr("同じ失敗"),
        "repeated_action" => crate::i18n::tr("同じ操作の繰り返し"),
        "alternation" => crate::i18n::tr("往復"),
        "no_progress" => crate::i18n::tr("進捗なし"),
        other => other.to_string(),
    }
}

/// 停滞と相談の 1 件 -> 行 (head, meta, detail, tone, action)
fn advisor_row(e: &Value, thread: &str) -> (String, String, String, i32, String) {
    let meta = format!(
        "{} · {}",
        time_label(e.get("tsMs").and_then(Value::as_i64).unwrap_or(0)),
        thread
    );
    match s(e, "kind") {
        "stall" => {
            let mut detail = String::new();
            if !s(e, "signature").is_empty() {
                detail.push_str(&crate::i18n::trf("署名: {}\n", &[&s(e, "signature")]));
            }
            let recent: Vec<&str> = e
                .get("recentActions")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if !recent.is_empty() {
                detail.push_str(&crate::i18n::tr("直近の操作:\n"));
                for r in recent {
                    detail.push_str(&format!("- {r}\n"));
                }
            }
            (
                crate::i18n::trf("停滞を検出: {}", &[&trigger_label(s(e, "trigger"))]),
                meta,
                detail.trim_end().to_string(),
                1,
                crate::i18n::tr("誤検知として記録"),
            )
        }
        "advice" => {
            let model = if s(e, "model").is_empty() {
                String::new()
            } else {
                format!(" · {}", s(e, "model"))
            };
            (
                crate::i18n::trf("アドバイザーの助言: {}", &[&first_line(s(e, "text"), 60)]),
                format!("{meta}{model}"),
                s(e, "text").to_string(),
                0,
                String::new(),
            )
        }
        _ => (
            crate::i18n::trf("アドバイザーの失敗: {}", &[&first_line(s(e, "text"), 60)]),
            meta,
            s(e, "text").to_string(),
            2,
            String::new(),
        ),
    }
}

fn message_kind_label(kind: &str) -> String {
    match kind {
        "ASK" => crate::i18n::tr("質問"),
        "ANSWER" => crate::i18n::tr("回答"),
        "BLOCKED" => crate::i18n::tr("ブロック"),
        "RESULT" => crate::i18n::tr("結果"),
        "HANDOFF" => crate::i18n::tr("引き継ぎ"),
        other => other.to_string(),
    }
}

fn field_label(key: &str) -> String {
    match key {
        "q" => crate::i18n::tr("質問"),
        "a" => crate::i18n::tr("回答"),
        "reason" => crate::i18n::tr("理由"),
        "summary" => crate::i18n::tr("要約"),
        "task" => crate::i18n::tr("作業"),
        "files" => crate::i18n::tr("ファイル"),
        "next" => crate::i18n::tr("次の作業"),
        "result" => crate::i18n::tr("結果"),
        other => other.to_string(),
    }
}

fn conf_label(c: &str) -> String {
    match c {
        "high" => crate::i18n::tr("高"),
        "med" | "medium" => crate::i18n::tr("中"),
        "low" => crate::i18n::tr("低"),
        other => other.to_string(),
    }
}

/// メッセージの返信の木: (行の番号, 深さ) の並び。返信は、その元(id が replyTo と同じで、
/// toThread が replyThread と同じメッセージ)の下に深さ 1 つ増やして置く。根は新しい順、
/// 木の中は時系列。元が無い返信は根として出す。
fn reply_order(messages: &[Value]) -> Vec<(usize, usize)> {
    let n = messages.len();
    let ts = |i: usize| messages[i].get("tsMs").and_then(Value::as_i64).unwrap_or(0);
    let parent_of = |i: usize| -> Option<usize> {
        let m = &messages[i];
        let to = s(m, "replyTo");
        if to.is_empty() {
            return None;
        }
        let thread = s(m, "replyThread");
        (0..n).find(|&j| {
            j != i
                && s(&messages[j], "id") == to
                && (thread.is_empty() || s(&messages[j], "toThread") == thread)
        })
    };
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots: Vec<usize> = Vec::new();
    for i in 0..n {
        match parent_of(i) {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    roots.sort_by_key(|&i| std::cmp::Reverse(ts(i)));
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(n);
    let mut seen = vec![false; n];
    // depth first; the children of a message in time order
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&r| (r, 0)).collect();
    while let Some((i, d)) = stack.pop() {
        if seen[i] {
            continue;
        }
        seen[i] = true;
        out.push((i, d));
        let mut kids = children[i].clone();
        kids.sort_by_key(|&k| ts(k));
        for k in kids.into_iter().rev() {
            stack.push((k, d + 1));
        }
    }
    // replies that answer each other in a circle are shown as they are
    for (i, seen) in seen.iter().enumerate().take(n) {
        if !seen {
            out.push((i, 0));
        }
    }
    out
}

/// 同じメッセージか(通知で届いたものと、一覧にあるもの)。
fn same_message(a: &Value, b: &Value) -> bool {
    let (ia, ib) = (s(a, "id"), s(b, "id"));
    if !ia.is_empty() && ia == ib && s(a, "toThread") == s(b, "toThread") {
        return true;
    }
    a.get("tsMs") == b.get("tsMs")
        && s(a, "from") == s(b, "from")
        && s(a, "to") == s(b, "to")
        && s(a, "text") == s(b, "text")
}

fn short_path(p: &str) -> &str {
    p.rsplit('/').find(|x| !x.is_empty()).unwrap_or(p)
}

fn is_conflict(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "refus", "reject", "declin", "disagree", "conflict", "拒否", "反対", "衝突",
    ]
    .iter()
    .any(|w| t.contains(w))
}

/// メッセージ 1 件 -> 行 (head, meta, detail, tone)。人間向けは見出し + 分解。逐語は開いたときの末尾。
/// depth: 返信の木の深さ(返信は字下げして「└」を付ける)。
fn message_row(m: &Value, depth: usize) -> (String, String, String, i32) {
    let parsed = m.get("parsed");
    let kind = parsed.map(|p| s(p, "kind")).unwrap_or("");
    let fields: Vec<(&str, &str)> = parsed
        .and_then(|p| p.get("fields"))
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|f| (s(f, "key"), s(f, "value"))).collect())
        .unwrap_or_default();
    let heading = ["q", "a", "reason", "summary", "task"]
        .iter()
        .find_map(|k| {
            fields
                .iter()
                .find(|(key, v)| key == k && !v.is_empty())
                .map(|(_, v)| *v)
        })
        .unwrap_or("");
    // 電文として読めないものは、サーバーが付けた 1 行の概要
    let heading = if heading.is_empty() {
        s(m, "summary")
    } else {
        heading
    };
    let label = if kind.is_empty() {
        crate::i18n::tr("メッセージ")
    } else {
        message_kind_label(kind)
    };
    let indent = if depth == 0 {
        String::new()
    } else {
        format!("{}└ ", "    ".repeat(depth - 1))
    };
    let head = if heading.is_empty() {
        format!("{indent}{label}")
    } else {
        format!("{indent}{label}: {heading}")
    };
    let wake = match s(m, "delivery") {
        "followup_task" => crate::i18n::tr("ターンを開始"),
        "send_message" => crate::i18n::tr("ターンを開始しない"),
        "spawn" => crate::i18n::tr("起動時"),
        "final" => crate::i18n::tr("最終結果"),
        other => other.to_string(),
    };
    let mut meta = format!(
        "{} · {} → {} · {}",
        time_label(m.get("tsMs").and_then(Value::as_i64).unwrap_or(0)),
        short_path(s(m, "from")),
        short_path(s(m, "to")),
        wake
    );
    if let Some(p) = parsed {
        if !s(p, "conf").is_empty() {
            meta.push_str(&crate::i18n::trf(
                " · 確度 {}",
                &[&conf_label(s(p, "conf"))],
            ));
        }
    }
    let mut detail = String::new();
    for (k, v) in &fields {
        detail.push_str(&format!("{}: {}\n", field_label(k), v));
    }
    if !detail.is_empty() {
        detail.push('\n');
    }
    detail.push_str(&crate::i18n::tr("逐語:\n"));
    detail.push_str(s(m, "text"));
    let tone = if kind == "BLOCKED" || is_conflict(s(m, "text")) {
        2
    } else {
        0
    };
    (head, meta, detail, tone)
}

fn message_agents(messages: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in messages {
        for k in ["from", "to"] {
            let a = s(m, k);
            if !a.is_empty() && !out.iter().any(|x| x == a) {
                out.push(a.to_string());
            }
        }
    }
    out
}

fn bytes_label(n: i64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn compaction_rows(v: &Value) -> (Vec<(String, String)>, bool) {
    let n = |k: &str| v.get(k).and_then(Value::as_i64);
    let tripped = v
        .get("breakerTripped")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut rows = Vec::new();
    rows.push((
        crate::i18n::tr("自動圧縮"),
        if tripped {
            crate::i18n::tr("停止中(/compact で再開)")
        } else {
            crate::i18n::tr("有効")
        },
    ));
    if let (Some(c), Some(m)) = (n("consecutiveFailures"), n("maxFailures")) {
        rows.push((crate::i18n::tr("連続失敗"), format!("{c} / {m}")));
    }
    if let Some(e) = v.get("lastEvent").filter(|e| e.is_object()) {
        let kind = match s(e, "kind") {
            "completed" => crate::i18n::tr("完了"),
            "failed" => crate::i18n::tr("失敗"),
            "breakerTripped" => crate::i18n::tr("遮断"),
            other => other.to_string(),
        };
        let auto = if e.get("auto").and_then(Value::as_bool).unwrap_or(false) {
            crate::i18n::tr("自動")
        } else {
            crate::i18n::tr("手動")
        };
        rows.push((
            crate::i18n::tr("直近の圧縮"),
            format!("{kind}({auto}) · {}", s(e, "reason")),
        ));
        let files = e
            .get("reattachedFiles")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let rules = e
            .get("pinnedRuleIds")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        rows.push((
            crate::i18n::tr("再添付したファイル"),
            crate::i18n::trf("{} 件", &[&files]),
        ));
        rows.push((
            crate::i18n::tr("再注入した禁止リスト"),
            crate::i18n::trf("{} 件", &[&rules]),
        ));
    }
    (rows, tripped)
}

// ------------------------------------------------------------------ rendering

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

fn render_advisor(app: &AppWindow) {
    L.with(|l| {
        let mut l = l.borrow_mut();
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        for (i, e) in l.advisor.iter().enumerate() {
            let (head, meta, detail, tone, action) =
                advisor_row(e, &super::team::thread_name(s(e, "threadId")));
            let key = format!(
                "a{}{}{}",
                e.get("tsMs").and_then(Value::as_i64).unwrap_or(0),
                s(e, "kind"),
                s(e, "threadId")
            );
            rows.push(LogRow {
                head: head.into(),
                meta: meta.into(),
                detail: detail.into(),
                tone,
                open: l.open.contains(&key),
                action_label: action.into(),
                action2_label: "".into(),
            });
            keys.push(i);
        }
        l.advisor_keys = keys;
        app.global::<TeamState>().set_advisor(model(rows));
    });
}

fn msg_key(m: &Value) -> String {
    format!(
        "m{}{}{}",
        m.get("tsMs").and_then(Value::as_i64).unwrap_or(0),
        s(m, "from"),
        s(m, "to")
    )
}

fn render_messages(app: &AppWindow) {
    L.with(|l| {
        let mut l = l.borrow_mut();
        let agents = message_agents(&l.messages);
        let filter = if l.filter <= agents.len() {
            l.filter
        } else {
            0
        };
        let mut labels = vec![crate::i18n::tr("すべて")];
        labels.extend(agents.iter().map(|a| short_path(a).to_string()));
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        for (i, depth) in reply_order(&l.messages) {
            let m = &l.messages[i];
            if filter > 0 {
                let a = &agents[filter - 1];
                if s(m, "from") != a && s(m, "to") != a {
                    continue;
                }
            }
            let (head, meta, detail, tone) = message_row(m, depth);
            // 受け取り側の履歴に載っているメッセージ(id がある)には、返信ができる
            let action = if s(m, "id").is_empty() {
                String::new()
            } else {
                crate::i18n::tr("返信")
            };
            rows.push(LogRow {
                head: head.into(),
                meta: meta.into(),
                detail: detail.into(),
                tone,
                open: l.open.contains(&msg_key(m)),
                action_label: action.into(),
                action2_label: "".into(),
            });
            keys.push(i);
        }
        l.message_keys = keys;
        let st = app.global::<TeamState>();
        st.set_message_agents(model(labels.into_iter().map(Into::into).collect()));
        st.set_message_filter(filter as i32);
        st.set_messages(model(rows));
    });
}

fn render_outputs(app: &AppWindow) {
    L.with(|l| {
        let mut l = l.borrow_mut();
        let mut rows = Vec::new();
        let mut ids = Vec::new();
        for o in &l.outputs {
            let id = s(o, "id").to_string();
            let bytes = o.get("bytes").and_then(Value::as_i64).unwrap_or(0);
            let tokens = o.get("approxTokens").and_then(Value::as_i64).unwrap_or(0);
            let tool = if s(o, "tool").is_empty() {
                crate::i18n::tr("出力")
            } else {
                s(o, "tool").to_string()
            };
            let thread = if s(o, "threadId").is_empty() {
                String::new()
            } else {
                format!(" · {}", super::team::thread_name(s(o, "threadId")))
            };
            let text = l
                .output_text
                .iter()
                .find(|(i, _)| *i == id)
                .map(|(_, t)| t.clone());
            rows.push(LogRow {
                head: crate::i18n::trf(
                    "{} · {} (約 {} トークン)",
                    &[&tool, &bytes_label(bytes), &tokens],
                )
                .into(),
                meta: format!(
                    "{}{thread}",
                    time_label(o.get("tsMs").and_then(Value::as_i64).unwrap_or(0))
                )
                .into(),
                detail: text
                    .unwrap_or_else(|| crate::i18n::tr("読み込み中…"))
                    .into(),
                tone: 0,
                open: l.open.contains(&format!("o{id}")),
                action_label: "".into(),
                action2_label: "".into(),
            });
            ids.push(id);
        }
        l.output_ids = ids;
        app.global::<TeamState>().set_outputs(model(rows));
    });
}

fn render_compaction(app: &AppWindow, v: &Value) {
    let (rows, tripped) = compaction_rows(v);
    let st = app.global::<TeamState>();
    st.set_compaction(model(
        rows.into_iter()
            .map(|(label, value)| MetricRow {
                label: label.into(),
                value: value.into(),
            })
            .collect(),
    ));
    st.set_breaker_tripped(tripped);
}

// ------------------------------------------------------------------ tab hooks (called from team.rs)

pub fn install(app: &AppWindow, host: &Host) {
    let st = app.global::<TeamState>();

    let weak = app.as_weak();
    st.on_advisor_toggled(move |i| {
        let Some(app) = weak.upgrade() else { return };
        toggle(|l| {
            l.advisor_keys
                .get(i as usize)
                .and_then(|&k| l.advisor.get(k))
                .map(|e| {
                    format!(
                        "a{}{}{}",
                        e.get("tsMs").and_then(Value::as_i64).unwrap_or(0),
                        s(e, "kind"),
                        s(e, "threadId")
                    )
                })
        });
        render_advisor(&app);
    });
    let h = host.clone();
    st.on_advisor_action(move |i| {
        let target = L.with(|l| {
            let l = l.borrow();
            l.advisor_keys
                .get(i as usize)
                .and_then(|&k| l.advisor.get(k))
                .map(|e| s(e, "threadId").to_string())
        });
        if let Some(thread) = target {
            h.rpc(
                TAG_FALSE_POSITIVE,
                "inocode/metrics/markFalsePositive",
                json!({ "threadId": thread, "source": "advisor" }),
            );
        }
    });
    let weak = app.as_weak();
    st.on_message_toggled(move |i| {
        let Some(app) = weak.upgrade() else { return };
        toggle(|l| {
            l.message_keys
                .get(i as usize)
                .and_then(|&k| l.messages.get(k))
                .map(msg_key)
        });
        render_messages(&app);
    });
    let weak = app.as_weak();
    st.on_message_action(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let target = L.with(|l| {
            let l = l.borrow();
            l.message_keys
                .get(i as usize)
                .and_then(|&k| l.messages.get(k))
                .map(|m| {
                    let text = if s(m, "summary").is_empty() {
                        s(m, "text")
                    } else {
                        s(m, "summary")
                    };
                    // 番号は受け取り側の履歴のもの: その履歴のスレッドを添える
                    (
                        s(m, "id").to_string(),
                        crate::reply::hint_of(text),
                        s(m, "toThread").to_string(),
                    )
                })
        });
        if let Some((id, hint, thread)) = target.filter(|(id, _, _)| !id.is_empty()) {
            crate::reply::add_chip(&app, &id, &hint, &thread);
            app.global::<crate::AppState>()
                .set_status(crate::i18n::tr("返信に追加しました (チャットで送信)").into());
        }
    });
    let weak = app.as_weak();
    st.on_message_filter_changed(move |i| {
        let Some(app) = weak.upgrade() else { return };
        L.with(|l| l.borrow_mut().filter = i.max(0) as usize);
        render_messages(&app);
    });
    let (weak, h) = (app.as_weak(), host.clone());
    st.on_output_toggled(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let id = L.with(|l| l.borrow().output_ids.get(i as usize).cloned());
        let Some(id) = id else { return };
        let (opened, loaded) = L.with(|l| {
            let mut l = l.borrow_mut();
            let key = format!("o{id}");
            let opened = if l.open.remove(&key) {
                false
            } else {
                l.open.insert(key)
            };
            (opened, l.output_text.iter().any(|(i, _)| *i == id))
        });
        if opened && !loaded {
            h.rpc(
                TAG_OUTPUT_READ,
                "inocode/toolOutput/read",
                json!({ "id": id, "limit": 20000 }),
            );
        }
        render_outputs(&app);
    });
}

fn toggle(key_of: impl Fn(&L) -> Option<String>) {
    L.with(|l| {
        let mut l = l.borrow_mut();
        if let Some(key) = key_of(&l) {
            if !l.open.remove(&key) {
                l.open.insert(key);
            }
        }
    });
}

pub fn request(host: &Host, thread_id: &str) {
    L.with(|l| l.borrow_mut().thread_id = thread_id.to_string());
    host.rpc(
        TAG_ADVISOR,
        "inocode/advisor/events",
        json!({ "limit": 50 }),
    );
    host.rpc(
        TAG_OUTPUTS,
        "inocode/toolOutput/list",
        json!({ "limit": 50 }),
    );
    if !thread_id.is_empty() {
        host.rpc(
            TAG_MESSAGES,
            "inocode/messages/list",
            json!({ "threadId": thread_id, "limit": 200 }),
        );
        host.rpc(
            TAG_COMPACTION,
            "inocode/compaction/state",
            json!({ "threadId": thread_id }),
        );
    }
}

fn payload(v: &Value) -> &Value {
    v.get("response").unwrap_or(v)
}

fn items(v: &Value, key: &str) -> Vec<Value> {
    payload(v)
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub fn event(app: &AppWindow, host: &Host, event: &Event) {
    match event {
        Event::ThreadActive { id, .. } => {
            L.with(|l| {
                let mut l = l.borrow_mut();
                if l.thread_id != *id {
                    l.messages.clear();
                    l.filter = 0;
                }
            });
            render_messages(app);
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_ADVISOR => {
            let mut list = items(v, "events");
            list.sort_by_key(|e| {
                std::cmp::Reverse(e.get("tsMs").and_then(Value::as_i64).unwrap_or(0))
            });
            L.with(|l| l.borrow_mut().advisor = list);
            render_advisor(app);
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_MESSAGES => {
            let mut list = items(v, "messages");
            list.sort_by_key(|m| m.get("tsMs").and_then(Value::as_i64).unwrap_or(0));
            L.with(|l| l.borrow_mut().messages = list);
            render_messages(app);
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_COMPACTION => {
            render_compaction(app, payload(v));
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_OUTPUTS => {
            let mut list = items(v, "items");
            list.sort_by_key(|o| {
                std::cmp::Reverse(o.get("tsMs").and_then(Value::as_i64).unwrap_or(0))
            });
            L.with(|l| l.borrow_mut().outputs = list);
            render_outputs(app);
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_OUTPUT_READ => {
            let p = payload(v);
            let mut text = s(p, "text").to_string();
            if p.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
                text.push_str(&crate::i18n::tr("\n…(続きがあります)"));
            }
            L.with(|l| {
                l.borrow_mut()
                    .output_text
                    .push((s(p, "id").to_string(), text))
            });
            render_outputs(app);
        }
        Event::Rpc {
            tag,
            result: Err(e),
        } if tag == TAG_OUTPUT_READ || tag == TAG_FALSE_POSITIVE => {
            app.global::<TeamState>().set_error(e.as_str().into());
        }
        Event::Notify { method, params } if method == "inocode/advisor/event" => {
            L.with(|l| l.borrow_mut().advisor.insert(0, params.clone()));
            render_advisor(app);
        }
        Event::Notify { method, params } if method == "inocode/messages/appended" => {
            let (mine, tid) = L.with(|l| {
                let l = l.borrow();
                (l.thread_id == s(params, "threadId"), l.thread_id.clone())
            });
            if mine {
                if let Some(m) = params.get("message") {
                    // 同じメッセージを 2 度並べない
                    L.with(|l| {
                        let mut l = l.borrow_mut();
                        if !l.messages.iter().any(|x| same_message(x, m)) {
                            l.messages.push(m.clone());
                        }
                    });
                    render_messages(app);
                    // 通知の id は、まだ無いことが多い: 一覧を読み直すと付く
                    host.rpc(
                        TAG_MESSAGES,
                        "inocode/messages/list",
                        json!({ "threadId": tid, "limit": 200 }),
                    );
                }
            }
        }
        Event::Notify { method, params } if method == "inocode/compaction/event" => {
            let (tid, mine) = L.with(|l| {
                let l = l.borrow();
                (l.thread_id.clone(), l.thread_id == s(params, "threadId"))
            });
            if mine {
                host.rpc(
                    TAG_COMPACTION,
                    "inocode/compaction/state",
                    json!({ "threadId": tid }),
                );
            }
        }
        _ => {}
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    L.with(|l| *l.borrow_mut() = L::default());
    render_advisor(app);
    render_messages(app);
    render_outputs(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/contract")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn advisor_events_become_rows() {
        let list = items(&fixture("advisor-events.json"), "events");
        let advice = advisor_row(&list[0], "T");
        assert!(advice.0.starts_with("アドバイザーの助言"));
        let stall = advisor_row(&list[1], "T");
        assert_eq!(stall.0, "停滞を検出: 同じ失敗");
        assert!(stall.2.contains("署名: cargo test") && stall.2.contains("- cargo test"));
        assert_eq!(stall.4, "誤検知として記録");
        let err = advisor_row(&list[2], "T");
        assert_eq!(err.3, 2);
    }

    #[test]
    fn messages_show_summary_first_and_verbatim_inside() {
        let list = items(&fixture("messages-list.json"), "messages");
        let (head, meta, detail, tone) = message_row(&list[0], 0);
        assert_eq!(head, "結果: done");
        assert!(meta.contains("ターンを開始") && meta.contains("確度 高"));
        assert!(detail.contains("要約: done") && detail.ends_with("RESULT summary=done conf:high"));
        assert_eq!(tone, 0);
        let blocked = message_row(&list[2], 0);
        assert_eq!(blocked.3, 2, "BLOCKED stands out");
        // 電文として読めないものは、サーバーの概要が見出し。返信は字下げして「└」
        let plain = message_row(&list[3], 0);
        assert_eq!(plain.0, "メッセージ: free text without a kind");
        assert_eq!(
            message_row(&list[3], 1).0,
            "└ メッセージ: free text without a kind"
        );
        assert_eq!(
            message_row(&list[3], 2).0,
            "    └ メッセージ: free text without a kind"
        );
        assert!(plain.2.starts_with("逐語:"));
        assert_eq!(message_agents(&list).len(), 4);
    }

    #[test]
    fn replies_are_nested_under_the_message_they_answer() {
        let m = |ts: i64, id: &str, reply_to: &str, reply_thread: &str, to_thread: &str| {
            json!({ "tsMs": ts, "from": "/root", "to": "/root/a", "text": format!("t{ts}"), "id": if id.is_empty() { Value::Null } else { json!(id) },
                    "replyTo": if reply_to.is_empty() { Value::Null } else { json!(reply_to) }, "replyThread": reply_thread, "toThread": to_thread })
        };
        let list = vec![
            m(10, "#1.@1", "", "", "thr-a"),               // 0: a root
            m(20, "#2.@1", "#1.@1", "thr-a", "thr-b"),     // 1: answers 0
            m(30, "#3.@1", "#2.@1", "thr-b", "thr-a"),     // 2: answers 1
            m(25, "", "#1.@1", "thr-a", "thr-b"), // 3: answers 0, later than 1? no: earlier than 2
            m(40, "#4.@1", "", "", "thr-a"),      // 4: a newer root
            m(50, "", "#9.@9", "thr-x", ""),      // 5: its original is not there: a root
            m(15, "#1.@2", "#1.@1", "thr-other", "thr-b"), // 6: same number, another thread: not a reply to 0
        ];
        let order = reply_order(&list);
        // roots: newest first (5, 4, 6, 0); under 0 in time order: 1 (20) with its answer 2, then 3 (25)
        assert_eq!(
            order,
            vec![(5, 0), (4, 0), (6, 0), (0, 0), (1, 1), (2, 2), (3, 1)]
        );
        // every message once, also with a circle
        let circle = vec![
            m(1, "#1.@1", "#2.@1", "t", "t"),
            m(2, "#2.@1", "#1.@1", "t", "t"),
        ];
        assert_eq!(reply_order(&circle).len(), 2);
        assert!(reply_order(&[]).is_empty());
    }

    #[test]
    fn a_message_that_came_by_notice_is_not_listed_twice() {
        let a = json!({ "tsMs": 1, "from": "/a", "to": "/b", "text": "x", "id": null });
        let b = json!({ "tsMs": 1, "from": "/a", "to": "/b", "text": "x", "id": "#3.@1", "toThread": "t" });
        assert!(same_message(&a, &b));
        let c = json!({ "tsMs": 2, "from": "/a", "to": "/b", "text": "x" });
        assert!(!same_message(&a, &c));
        let d = json!({ "tsMs": 9, "from": "/a", "to": "/b", "text": "other", "id": "#3.@1", "toThread": "t" });
        assert!(same_message(&b, &d), "the same id in the same thread");
    }

    #[test]
    fn compaction_breaker_is_shown() {
        let (rows, tripped) = compaction_rows(payload(&fixture("compaction-state.json")));
        assert!(!tripped);
        assert!(rows.iter().any(|(k, v)| k == "連続失敗" && v == "1 / 3"));
        let (rows, tripped) = compaction_rows(
            &json!({ "consecutiveFailures": 3, "maxFailures": 3, "breakerTripped": true }),
        );
        assert!(tripped && rows[0].1.contains("停止中"));
    }

    #[test]
    fn byte_labels() {
        assert_eq!(bytes_label(182340), "178.1 KB");
        assert_eq!(bytes_label(12), "12 B");
    }
}
