//! チームタブ: 社員(担当)、見積もり、測定の概要。
//! inocode/team/status と通知 inocode/team/updated、inocode/metrics/summary を使う。

use super::Host;
use crate::client::Event;
use crate::{AgentRow, AppWindow, MetricRow, TeamState, ThreadMetricRow};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

const TAG_STATUS: &str = "team.status";
const TAG_METRICS: &str = "team.metrics";
const TAG_HISTORY: &str = "team.history";

#[derive(Default)]
struct Data {
    thread_id: String,
    agents: Vec<Value>,
    /// who wrote to whom (thread ids) and how often, as the server counts them
    messages: Vec<Value>,
    /// The agents this thread started that the chat showed (collabAgentToolCall items): the
    /// roster of team/status does not list the sub-agents of a plain spawn.
    collab_agents: Vec<Value>,
    collab_messages: Vec<Value>,
    estimate: Option<Value>,
    /// thread id -> title, from Event::Threads (names for the per-thread table).
    titles: Vec<(String, String)>,
}

thread_local! {
    static DATA: RefCell<Data> = RefCell::new(Data::default());
}

/// "Euclid · gpt-5.6-luna · 高": the name the agent was given, its model and its reasoning level.
/// What the server did not send is left out; without a nickname the role name stands.
pub fn agent_title(a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
    let mut parts: Vec<String> = Vec::new();
    parts.push(if s("nickname").is_empty() {
        s("name").to_string()
    } else {
        s("nickname").to_string()
    });
    if !s("model").is_empty() {
        parts.push(s("model").to_string());
    }
    if !s("reasoningEffort").is_empty() {
        parts.push(crate::state::effort_label(s("reasoningEffort")));
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}

/// The name of an agent: the nickname, or the role name without one.
pub fn agent_label(a: &Value) -> String {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
    if s("nickname").is_empty() {
        s("name").to_string()
    } else {
        s("nickname").to_string()
    }
}

/// The agents of the roster, and those the chat showed that the roster does not have; the message
/// counts likewise.
fn merged(d: &Data) -> (Vec<Value>, Vec<Value>) {
    let mut agents = d.agents.clone();
    for a in &d.collab_agents {
        let id = a.get("id").and_then(Value::as_str).unwrap_or("");
        if !agents
            .iter()
            .any(|x| x.get("id").and_then(Value::as_str) == Some(id))
        {
            agents.push(a.clone());
        }
    }
    let key = |m: &Value| {
        (
            m.get("fromId").cloned().unwrap_or(Value::Null),
            m.get("toId").cloned().unwrap_or(Value::Null),
        )
    };
    let mut messages = d.messages.clone();
    for m in &d.collab_messages {
        if !messages.iter().any(|x| key(x) == key(m)) {
            messages.push(m.clone());
        }
    }
    (agents, messages)
}

/// What the graph is drawn from: the agents, the message counts, and the id of this (main) thread.
pub fn graph_input() -> (Vec<Value>, Vec<Value>, String) {
    DATA.with(|d| {
        let d = d.borrow();
        let (agents, messages) = merged(&d);
        (agents, messages, d.thread_id.clone())
    })
}

/// What a sub-agent's state in a collab item is, in the words of the roster.
fn collab_state(status: &str) -> &'static str {
    match status {
        "completed" | "shutdown" => "done",
        "errored" | "notFound" | "interrupted" => "blocked",
        _ => "running",
    }
}

/// The first words of what an agent was asked: its name when it has no other.
fn collab_name(prompt: &str) -> String {
    let t: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    t.chars().take(14).collect()
}

/// A collabAgentToolCall item of the chat: a spawn is an agent started by the sender; the states it
/// carries are the states of agents; a message to an agent is a line from the sender.
fn apply_collab(d: &mut Data, item: &Value) {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    let sender = s("senderThreadId").to_string();
    let tool = s("tool");
    let ts = item
        .get("completedAtMs")
        .or_else(|| item.get("startedAtMs"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let receivers: Vec<String> = item
        .get("receiverThreadIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let upsert = |d: &mut Data, id: &str| -> usize {
        match d
            .collab_agents
            .iter()
            .position(|a| a.get("id").and_then(Value::as_str) == Some(id))
        {
            Some(i) => i,
            None => {
                d.collab_agents
                    .push(json!({ "id": id, "name": "", "state": "running", "parentId": sender }));
                d.collab_agents.len() - 1
            }
        }
    };
    if tool == "spawnAgent" {
        for rid in &receivers {
            let i = upsert(d, rid);
            let a = &mut d.collab_agents[i];
            a["parentId"] = json!(sender);
            if !s("prompt").is_empty() {
                a["name"] = json!(collab_name(s("prompt")));
            }
            for k in ["model", "reasoningEffort"] {
                if let Some(v) = item.get(k).filter(|v| v.is_string()) {
                    a[k] = v.clone();
                }
            }
        }
    } else if !receivers.is_empty() && !matches!(tool, "wait" | "closeAgent") {
        for rid in &receivers {
            upsert(d, rid);
            let from = json!(sender);
            let to = json!(rid);
            match d.collab_messages.iter_mut().find(|m| m.get("fromId") == Some(&from) && m.get("toId") == Some(&to)) {
                Some(m) => {
                    m["count"] = json!(m.get("count").and_then(Value::as_i64).unwrap_or(0) + 1);
                    m["lastTsMs"] = json!(ts);
                }
                None => d.collab_messages.push(json!({ "fromId": sender, "toId": rid, "count": 1, "lastTsMs": ts, "lastDelivery": "send_message" })),
            }
        }
    }
    if let Some(states) = item.get("agentsStates").and_then(Value::as_object) {
        for (tid, st) in states {
            let i = upsert(d, tid);
            d.collab_agents[i]["state"] = json!(collab_state(
                st.get("status").and_then(Value::as_str).unwrap_or("")
            ));
        }
    }
}

pub fn install(app: &AppWindow, host: &Host) {
    super::team_log::install(app, host);
    // lines that carried a message a while ago become still: the graph is drawn again now and then
    app.global::<TeamState>().on_graph_tick({
        let app = app.as_weak();
        move || {
            if let Some(app) = app.upgrade() {
                super::team_graph::render(&app);
            }
        }
    });
    let h = host.clone();
    app.global::<TeamState>().on_refresh(move || request(&h, 0));
    let h = host.clone();
    app.global::<TeamState>()
        .on_period_changed(move |i| request_metrics(&h, i));
}

pub fn opened(app: &AppWindow, host: &Host) {
    request(host, app.global::<TeamState>().get_period());
}

/// since (RFC 3339) and the history bucket for a period index.
fn period_params(period: i32, now: i64) -> (String, &'static str) {
    match period {
        1 => (rfc3339(now - 7 * 86400), "day"),
        2 => (rfc3339(now - 30 * 86400), "day"),
        3 => (rfc3339(0), "day"),
        _ => (rfc3339(now - 24 * 3600), "hour"),
    }
}

fn request_metrics(host: &Host, period: i32) {
    let (since, bucket) = period_params(period, now_secs());
    host.rpc(
        TAG_METRICS,
        "inocode/metrics/summary",
        json!({ "since": since }),
    );
    host.rpc(
        TAG_HISTORY,
        "inocode/metrics/history",
        json!({ "since": since, "bucket": bucket }),
    );
}

fn request(host: &Host, period: i32) {
    let thread_id = DATA.with(|d| d.borrow().thread_id.clone());
    if !thread_id.is_empty() {
        host.rpc(
            TAG_STATUS,
            "inocode/team/status",
            json!({ "threadId": thread_id }),
        );
    }
    request_metrics(host, period);
    super::team_log::request(host, &thread_id);
}

pub fn event(app: &AppWindow, host: &Host, event: &Event) {
    super::team_log::event(app, host, event);
    match event {
        Event::ThreadActive { id, .. } => {
            DATA.with(|d| {
                let mut d = d.borrow_mut();
                if d.thread_id != *id {
                    d.thread_id = id.clone();
                    d.agents.clear();
                    d.messages.clear();
                    d.collab_agents.clear();
                    d.collab_messages.clear();
                    d.estimate = None;
                }
            });
            render(app);
            // Only ask while the tab is showing.
            if app.global::<crate::Tabs>().get_current() == 1 {
                request(host, app.global::<TeamState>().get_period());
            }
        }
        Event::Threads(list) => {
            DATA.with(|d| {
                d.borrow_mut().titles = list
                    .iter()
                    .map(|t| (t.id.clone(), t.title.clone()))
                    .collect()
            });
        }
        // An item of the chat that tells of sub-agents (sent by the client's own session code).
        Event::Notify { method, params } if method == "gui/collabItem" => {
            DATA.with(|d| apply_collab(&mut d.borrow_mut(), params));
            render(app);
        }
        Event::Rpc { tag, result: Ok(v) } if tag == TAG_HISTORY => {
            set_history(app, v, app.global::<TeamState>().get_period());
        }
        Event::Rpc { tag, result } if tag == TAG_STATUS => match result {
            Ok(v) => {
                DATA.with(|d| {
                    let mut d = d.borrow_mut();
                    d.agents = v
                        .get("agents")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    d.messages = v
                        .get("messages")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    d.estimate = v.get("estimate").cloned();
                });
                app.global::<TeamState>().set_error("".into());
                render(app);
            }
            Err(e) => app.global::<TeamState>().set_error(e.as_str().into()),
        },
        Event::Rpc { tag, result } if tag == TAG_METRICS => match result {
            Ok(v) => set_metrics(app, v),
            Err(e) => app.global::<TeamState>().set_error(e.as_str().into()),
        },
        Event::Notify { method, params } if method == "inocode/team/updated" => {
            let for_this_thread = params
                .get("threadId")
                .and_then(Value::as_str)
                .map(|t| DATA.with(|d| d.borrow().thread_id == t))
                .unwrap_or(true);
            if !for_this_thread {
                // the roster of an agent that started others: the whole tree comes from status
                let thread_id = DATA.with(|d| d.borrow().thread_id.clone());
                if !thread_id.is_empty() {
                    host.rpc(
                        TAG_STATUS,
                        "inocode/team/status",
                        json!({ "threadId": thread_id }),
                    );
                }
                return;
            }
            DATA.with(|d| {
                let mut d = d.borrow_mut();
                // The notification carries only the agents that changed.
                if let Some(changed) = params.get("agents").and_then(Value::as_array) {
                    for a in changed {
                        let id = a.get("id").and_then(Value::as_str).unwrap_or("");
                        match d
                            .agents
                            .iter_mut()
                            .find(|x| x.get("id").and_then(Value::as_str) == Some(id))
                        {
                            Some(slot) => *slot = a.clone(),
                            None => d.agents.push(a.clone()),
                        }
                    }
                }
                if let Some(changed) = params.get("messages").and_then(Value::as_array) {
                    let key = |m: &Value| {
                        (
                            m.get("fromId").cloned().unwrap_or(Value::Null),
                            m.get("toId").cloned().unwrap_or(Value::Null),
                        )
                    };
                    for m in changed {
                        match d.messages.iter_mut().find(|x| key(x) == key(m)) {
                            Some(slot) => *slot = m.clone(),
                            None => d.messages.push(m.clone()),
                        }
                    }
                }
                if let Some(e) = params.get("estimate") {
                    d.estimate = Some(e.clone());
                }
            });
            render(app);
        }
        _ => {}
    }
}

fn payload(v: &Value) -> &Value {
    v.get("response").unwrap_or(v)
}

fn state_label(state: &str) -> String {
    match state {
        "running" => crate::i18n::tr("実行中"),
        "waiting" => crate::i18n::tr("待機中"),
        "blocked" => crate::i18n::tr("ブロック中"),
        "done" => crate::i18n::tr("完了"),
        other => other.to_string(),
    }
}

fn render(app: &AppWindow) {
    let ts = app.global::<TeamState>();
    DATA.with(|d| {
        let d = d.borrow();
        let now = now_secs();
        let (all_agents, _) = merged(&d);
        let rows: Vec<AgentRow> = all_agents
            .iter()
            .map(|a| {
                let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("");
                let paths = a
                    .get("ownedPaths")
                    .and_then(Value::as_array)
                    .map(|p| {
                        p.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("、")
                    })
                    .filter(|p| !p.is_empty())
                    .unwrap_or_default();
                let tokens = a
                    .get("tokens")
                    .and_then(Value::as_i64)
                    .map(|t| crate::i18n::trf("{} トークン", &[&group(t)]))
                    .unwrap_or_default();
                let started = parse_rfc3339(s("startedAt"))
                    .map(|t| ago(now - t))
                    .unwrap_or_default();
                AgentRow {
                    name: agent_title(a).into(),
                    paths: paths.into(),
                    state: s("state").into(),
                    state_label: state_label(s("state")).into(),
                    tokens: tokens.into(),
                    started: started.into(),
                }
            })
            .collect();
        // the grid takes them all; the lists take them by state
        let part = |f: &dyn Fn(&str) -> bool| -> ModelRc<AgentRow> {
            ModelRc::from(Rc::new(VecModel::from(
                rows.iter()
                    .filter(|r| f(r.state.as_str()))
                    .cloned()
                    .collect::<Vec<_>>(),
            )))
        };
        ts.set_attention(part(&|s| s == "blocked" || s == "waiting"));
        ts.set_active(part(&|s| s == "running"));
        ts.set_finished(part(&|s| s == "done"));
        let done = rows.iter().filter(|r| r.state == "done").count();
        ts.set_progress(
            if rows.is_empty() {
                String::new()
            } else {
                format!("{done}/{}", rows.len())
            }
            .into(),
        );
        ts.set_agents(ModelRc::from(Rc::new(VecModel::from(rows))));
        super::team_graph::render(app);
        match &d.estimate {
            Some(e) if estimate_says_something(e) => {
                let num = |k: &str| e.get(k).and_then(Value::as_f64);
                ts.set_has_estimate(true);
                ts.set_speedup(
                    num("speedup")
                        .map(|v| format!("×{v:.1}"))
                        .unwrap_or_default()
                        .into(),
                );
                ts.set_cost(
                    num("costMultiplier")
                        .map(|v| format!("×{v:.1}"))
                        .unwrap_or_default()
                        .into(),
                );
                let decision = match e.get("decision").and_then(Value::as_str) {
                    Some("multi") => crate::i18n::tr("複数"),
                    Some("single") => crate::i18n::tr("1 人"),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                ts.set_decision(decision.into());
                ts.set_reason(
                    reason_text(e.get("reason").and_then(Value::as_str).unwrap_or("")).into(),
                );
                let tasks: Vec<MetricRow> = e
                    .get("tasks")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().map(task_row).collect())
                    .unwrap_or_default();
                ts.set_tasks(ModelRc::from(Rc::new(VecModel::from(tasks))));
            }
            _ => {
                ts.set_has_estimate(false);
                ts.set_tasks(ModelRc::from(Rc::new(VecModel::from(
                    Vec::<MetricRow>::new(),
                ))));
            }
        }
    });
}

/// The estimate of a thread without a team is "single, x1.0, x1.0, no estimate yet": that says
/// nothing and is not shown.
fn estimate_says_something(e: &Value) -> bool {
    let num = |k: &str| e.get(k).and_then(Value::as_f64);
    let has_tasks = e
        .get("tasks")
        .and_then(Value::as_array)
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    has_tasks
        || num("speedup")
            .map(|v| (v - 1.0).abs() > 1e-6)
            .unwrap_or(false)
        || num("costMultiplier")
            .map(|v| (v - 1.0).abs() > 1e-6)
            .unwrap_or(false)
        || !reason_text(e.get("reason").and_then(Value::as_str).unwrap_or("")).is_empty()
}

/// The reason of the estimate in Japanese; a text the server wrote in English only is not shown.
fn reason_text(reason: &str) -> String {
    let r = reason.trim();
    if r.is_empty() || r.eq_ignore_ascii_case("no estimate yet") || r.is_ascii() {
        String::new()
    } else {
        r.to_string()
    }
}

fn task_row(t: &Value) -> MetricRow {
    let secs = t.get("estSeconds").and_then(Value::as_f64).unwrap_or(0.0) as i64;
    let paths = t
        .get("writePaths")
        .and_then(Value::as_array)
        .map(|p| {
            p.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("、")
        })
        .unwrap_or_default();
    let mut value = crate::i18n::trf("約 {}", &[&duration(secs)]);
    if !paths.is_empty() {
        value.push_str(&format!(" · {paths}"));
    }
    MetricRow {
        label: t.get("name").and_then(Value::as_str).unwrap_or("").into(),
        value: value.into(),
    }
}

fn counter_rows(c: &Value) -> Vec<MetricRow> {
    let n = |k: &str| c.get(k).and_then(Value::as_i64);
    let mut rows = Vec::new();
    let mut add = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            rows.push(MetricRow {
                label: label.into(),
                value: SharedString::from(value),
            });
        }
    };
    add(
        &crate::i18n::tr("経過時間"),
        n("wallClockMs").map(|ms| duration(ms / 1000)),
    );
    add(&crate::i18n::tr("入力トークン"), n("tokensIn").map(group));
    add(&crate::i18n::tr("出力トークン"), n("tokensOut").map(group));
    add(
        &crate::i18n::tr("wait_agent の呼び出し"),
        n("waitAgentCalls").map(|x| x.to_string()),
    );
    add(
        &crate::i18n::tr("確認の質問"),
        n("clarifications").map(|x| x.to_string()),
    );
    add(
        &crate::i18n::tr("停滞の検出"),
        n("stallsDetected").map(|x| x.to_string()),
    );
    add(
        &crate::i18n::tr("誤検知"),
        n("falsePositives").map(|x| x.to_string()),
    );
    rows
}

pub(super) fn thread_name(id: &str) -> String {
    DATA.with(|d| {
        d.borrow()
            .titles
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, t)| t.clone())
            .filter(|t| !t.is_empty())
    })
    .unwrap_or_else(|| id.to_string())
}

fn thread_rows(v: &Value) -> Vec<ThreadMetricRow> {
    v.get("perThread")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|t| {
                    let c = t.get("counters").unwrap_or(&Value::Null);
                    let n = |k: &str| c.get(k).and_then(Value::as_i64).unwrap_or(0);
                    ThreadMetricRow {
                        name: thread_name(t.get("threadId").and_then(Value::as_str).unwrap_or(""))
                            .into(),
                        wall: duration(n("wallClockMs") / 1000).into(),
                        tokens: format!("{} / {}", group(n("tokensIn")), group(n("tokensOut")))
                            .into(),
                        waits: n("waitAgentCalls").to_string().into(),
                        asks: n("clarifications").to_string().into(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn set_metrics(app: &AppWindow, v: &Value) {
    let v = payload(v);
    let rows = counter_rows(v.get("counters").unwrap_or(&Value::Null));
    let ts = app.global::<TeamState>();
    ts.set_metrics(ModelRc::from(Rc::new(VecModel::from(rows))));
    ts.set_thread_metrics(ModelRc::from(Rc::new(VecModel::from(thread_rows(v)))));
}

/// "11-11 05:00" (UTC) for an hour bucket, "11-11" for a day bucket.
fn bucket_label(ms: i64, daily: bool) -> String {
    let t = rfc3339(ms / 1000);
    if daily {
        t[5..10].to_string()
    } else {
        format!("{} {}:00", &t[5..10], &t[11..13])
    }
}

fn history_rows(v: &Value, period: i32) -> Vec<MetricRow> {
    let daily = period != 0;
    let mut out: Vec<MetricRow> = payload(v)
        .get("buckets")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|b| {
                    let c = b.get("counters").unwrap_or(&Value::Null);
                    let n = |k: &str| c.get(k).and_then(Value::as_i64).unwrap_or(0);
                    let value = crate::i18n::trf(
                        "経過 {} · 入力 {} · 出力 {} · 停滞 {}",
                        &[
                            &duration(n("wallClockMs") / 1000),
                            &group(n("tokensIn")),
                            &group(n("tokensOut")),
                            &n("stallsDetected"),
                        ],
                    );
                    MetricRow {
                        label: bucket_label(
                            b.get("startMs").and_then(Value::as_i64).unwrap_or(0),
                            daily,
                        )
                        .into(),
                        value: value.into(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    out.reverse();
    out
}

fn set_history(app: &AppWindow, v: &Value, period: i32) {
    app.global::<TeamState>()
        .set_history(ModelRc::from(Rc::new(VecModel::from(history_rows(
            v, period,
        )))));
}

fn group(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn duration(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        crate::i18n::trf("{} 時間 {} 分", &[&h, &m])
    } else if m > 0 {
        crate::i18n::trf("{} 分 {} 秒", &[&m, &s])
    } else {
        crate::i18n::trf("{} 秒", &[&s])
    }
}

fn ago(secs: i64) -> String {
    if secs < 0 {
        return String::new();
    }
    if secs < 60 {
        crate::i18n::tr("たった今開始")
    } else if secs < 3600 {
        crate::i18n::trf("{} 分前に開始", &[&(secs / 60)])
    } else if secs < 86400 {
        crate::i18n::trf("{} 時間前に開始", &[&(secs / 3600)])
    } else {
        crate::i18n::trf("{} 日前に開始", &[&(secs / 86400)])
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// "2026-11-11T01:10:00Z" (UTC, optional fraction) -> epoch seconds.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec)
}

pub(super) fn rfc3339(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let r = t.rem_euclid(86400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        r / 3600,
        r % 3600 / 60,
        r % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_roundtrip() {
        let t = parse_rfc3339("2026-11-11T01:10:00Z").unwrap();
        assert_eq!(rfc3339(t), "2026-11-11T01:10:00Z");
        assert_eq!(parse_rfc3339("1970-01-01T00:00:10Z"), Some(10));
    }

    #[test]
    fn number_format() {
        assert_eq!(group(412330), "412,330");
        assert_eq!(group(12), "12");
        assert_eq!(duration(3640), "1 時間 0 分");
    }

    fn fixture(name: &str) -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/contract")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn period_since_and_bucket() {
        assert_eq!(
            period_params(0, 90_000),
            ("1970-01-01T01:00:00Z".to_string(), "hour")
        );
        assert_eq!(period_params(1, 8 * 86400).1, "day");
        assert_eq!(period_params(3, 5).0, "1970-01-01T00:00:00Z");
    }

    #[test]
    fn summary_rows_include_stalls_and_threads() {
        let f = fixture("metrics-summary.json");
        let rows = counter_rows(payload(&f).get("counters").unwrap());
        assert!(rows
            .iter()
            .any(|r| r.label == "停滞の検出" && r.value == "2"));
        assert_eq!(thread_rows(payload(&f)).len(), 2);
    }

    #[test]
    fn history_is_newest_first_with_stalls() {
        let rows = history_rows(&fixture("metrics-history.json"), 0);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].value.contains("停滞 2"));
        assert!(rows[0].label.ends_with(":00"));
    }

    #[test]
    fn task_row_shows_seconds_and_paths() {
        let r = task_row(&json!({ "name": "GUI", "estSeconds": 600, "writePaths": ["a/", "b/"] }));
        assert_eq!(r.value, "約 10 分 0 秒 · a/、b/");
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    DATA.with(|d| *d.borrow_mut() = Data::default());
    render(app);
}
