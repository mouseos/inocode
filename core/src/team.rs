//! What the team screen shows of the work in threads: the members a
//! thread delegated to and what passed between them, counters of the work,
//! the colleague's signs and advice, large tool outputs kept apart,
//! compactions, rule stops, and the numbers of messages. Design:
//! docs/evidence/stats.md.

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::conversation::{AssistantPart, Body, Speaker};
use crate::store::{store_error, SessionId, Store, StoredMessage};
use crate::ErrorInfo;

pub(crate) const ADVISOR: &str = "advisor";
const COMPACTION: &str = "compaction";
const FALSE_POSITIVE: &str = "false_positive";
const CLARIFICATION: &str = "clarification";
/// Characters of a message's first line its summary keeps.
const SUMMARY_CHARS: usize = 80;
/// Characters of a task an agent's name keeps.
const NAME_CHARS: usize = 40;

/// The thread a request names: `thread_id` (a number) or `threadId` (a
/// number or its text, as the GUI sends it).
pub(crate) fn thread_param(params: &Value) -> Result<SessionId, ErrorInfo> {
    let value = params.get("thread_id").or_else(|| params.get("threadId"));
    value
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str()?.trim().parse().ok())
        })
        .filter(|thread| *thread > 0)
        .map(SessionId)
        .ok_or_else(|| ErrorInfo::new("invalid_params", "requires a \"threadId\""))
}

/// `limit`, `default` when absent, at most 1,000.
pub(crate) fn limit(params: &Value, default: usize) -> Result<usize, ErrorInfo> {
    match params.get("limit") {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=1_000).contains(limit))
            .map(|limit| limit as usize)
            .ok_or_else(|| ErrorInfo::new("invalid_params", "\"limit\" must be from 1 to 1000")),
    }
}

/// An RFC 3339 time in milliseconds since the epoch.
fn since_param(params: &Value) -> Result<i64, ErrorInfo> {
    match params.get("since") {
        None | Some(Value::Null) => Ok(0),
        Some(Value::String(text)) => chrono::DateTime::parse_from_rfc3339(text.trim())
            .map(|time| time.timestamp_millis())
            .map_err(|_| ErrorInfo::new("invalid_params", "\"since\" must be an RFC 3339 time")),
        Some(_) => Err(ErrorInfo::new(
            "invalid_params",
            "\"since\" must be an RFC 3339 time",
        )),
    }
}

fn rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// One thread a member worked in on a delegated task.
#[derive(Debug, Clone)]
struct Delegation {
    thread: SessionId,
    parent: SessionId,
    member: String,
    task: String,
    created: i64,
}

/// One kept event: when, of which thread, and what it carries.
#[derive(Debug, Clone)]
struct Event {
    at: i64,
    session: Option<i64>,
    data: Value,
}

impl Store {
    /// Keeps an event of `kind` for the team screen.
    pub(crate) async fn record_team_event(
        &self,
        session: Option<SessionId>,
        kind: &'static str,
        data: Value,
    ) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "INSERT INTO team_events(at, session_id, kind, data) VALUES (?1, ?2, ?3, ?4)",
                params![
                    crate::store::now(),
                    session.map(|session| session.0),
                    kind,
                    data.to_string()
                ],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }

    /// The events of `kind` since `since`, of `session` alone when given,
    /// the latest first.
    async fn team_events(
        &self,
        kind: &'static str,
        since: i64,
        session: Option<SessionId>,
        limit: usize,
    ) -> Result<Vec<Event>, ErrorInfo> {
        self.read(Duration::from_secs(10), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT at, session_id, data FROM team_events
                     WHERE kind = ?1 AND at >= ?2 AND (?3 IS NULL OR session_id = ?3)
                     ORDER BY at DESC, id DESC LIMIT ?4",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(
                    params![kind, since, session.map(|session| session.0), limit as i64],
                    |row| {
                        let data: String = row.get(2)?;
                        Ok(Event {
                            at: row.get(0)?,
                            session: row.get(1)?,
                            data: serde_json::from_str(&data).unwrap_or(Value::Null),
                        })
                    },
                )
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// The threads delegated to from `root`, and from those, and so on,
    /// oldest first.
    async fn delegation_tree(&self, root: SessionId) -> Result<Vec<Delegation>, ErrorInfo> {
        let mut found = Vec::new();
        let mut parents = vec![root];
        while let Some(parent) = parents.pop() {
            if found.len() > 10_000 {
                break;
            }
            for (thread, member, task, created) in self.delegations(parent).await? {
                parents.push(thread);
                found.push(Delegation {
                    thread,
                    parent,
                    member,
                    task,
                    created,
                });
            }
        }
        found.sort_by_key(|delegation| (delegation.created, delegation.thread.0));
        Ok(found)
    }

    /// The thread whose delegations led to `thread`: itself when it was not
    /// delegated to.
    pub(crate) async fn delegation_root(&self, thread: SessionId) -> Result<SessionId, ErrorInfo> {
        let mut at = thread;
        for _ in 0..64 {
            let parent = self
                .read(Duration::from_secs(5), move |db| {
                    db.query_row(
                        "SELECT parent FROM delegations WHERE session_id = ?1",
                        [at.0],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(store_error)
                })
                .await?;
            match parent {
                Some(parent) => at = SessionId(parent),
                None => break,
            }
        }
        Ok(at)
    }

    /// The delegations made since `since`, as `(parent, created)`.
    async fn delegations_since(&self, since: i64) -> Result<Vec<(i64, i64)>, ErrorInfo> {
        self.read(Duration::from_secs(10), move |db| {
            let mut statement = db
                .prepare_cached("SELECT parent, created FROM delegations WHERE created >= ?1")
                .map_err(store_error)?;
            let rows = statement
                .query_map([since], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// The latest tool results kept apart in `blobs`: thread, seq, time,
    /// the message and the size of the result.
    async fn kept_outputs(
        &self,
        limit: usize,
    ) -> Result<Vec<(i64, i64, i64, String, i64)>, ErrorInfo> {
        self.read(Duration::from_secs(10), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT m.session_id, m.seq, m.created, m.body, length(b.data)
                     FROM messages m
                     JOIN blobs b ON b.hash = json_extract(m.body, '$.body.content_blob')
                     WHERE m.role = 'tool_result' AND m.body LIKE '%\"content_blob\"%'
                     ORDER BY m.created DESC, m.id DESC LIMIT ?1",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map([limit as i64], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// Every message of `session`, oldest first.
    async fn all_messages(&self, session: SessionId) -> Result<Vec<StoredMessage>, ErrorInfo> {
        self.since(session, i64::MIN, 1_000_000).await
    }
}

/// The text of a message as the person reads it.
fn text_of(body: &Body) -> String {
    match body {
        Body::User { parts, .. } => parts.join("\n"),
        Body::Assistant { parts, .. } => parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        Body::ToolResult { content, .. } => content.clone(),
    }
}

fn role_of(body: &Body) -> &'static str {
    match body {
        Body::User { .. } => "user",
        Body::Assistant { .. } => "assistant",
        Body::ToolResult { .. } => "tool",
    }
}

fn summary(text: &str) -> String {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .chars()
        .take(SUMMARY_CHARS)
        .collect()
}

/// `text` cut to `max` characters, and whether it was.
fn cut(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (text[..end].to_string(), true),
        None => (text.to_string(), false),
    }
}

/// The member's last answer in `thread` and when, once its work ended.
async fn final_words(store: &Store, thread: SessionId) -> Result<Option<(i64, String)>, ErrorInfo> {
    let page = store.page(thread, None, 20).await?;
    Ok(page
        .iter()
        .rev()
        .find_map(|stored| match &stored.message.body {
            Body::Assistant { .. } => {
                let text = text_of(&stored.message.body);
                (!text.trim().is_empty()).then(|| (stored.created, text))
            }
            _ => None,
        }))
}

/// The messages between `root` and the members its delegations reached, in
/// time order: each task as `spawn`, each member's report as `final`. Names
/// are paths from `/root` through the members.
async fn mail(
    store: &Store,
    root: SessionId,
    tree: &[Delegation],
    running: &(dyn Fn(SessionId) -> bool + Sync),
) -> Result<Vec<Value>, ErrorInfo> {
    let mut paths: BTreeMap<i64, String> = BTreeMap::from([(root.0, "/root".to_string())]);
    let mut out = Vec::new();
    for delegation in tree {
        let from = paths
            .get(&delegation.parent.0)
            .cloned()
            .unwrap_or_else(|| "/root".to_string());
        let to = format!("{from}/{}", delegation.member);
        paths.insert(delegation.thread.0, to.clone());
        let line = |at: i64,
                    from: &str,
                    to: &str,
                    ids: (SessionId, SessionId),
                    delivery: &str,
                    text: &str| {
            json!({
                "tsMs": at,
                "threadId": root.0.to_string(),
                "from": from,
                "to": to,
                "fromId": ids.0 .0.to_string(),
                "toId": ids.1 .0.to_string(),
                "delivery": delivery,
                "text": text,
                "summary": summary(text),
                "id": null,
                "replyTo": null,
            })
        };
        out.push(line(
            delegation.created,
            &from,
            &to,
            (delegation.parent, delegation.thread),
            "spawn",
            &delegation.task,
        ));
        if !running(delegation.thread) {
            if let Some((at, text)) = final_words(store, delegation.thread).await? {
                out.push(line(
                    at,
                    &to,
                    &from,
                    (delegation.thread, delegation.parent),
                    "final",
                    &text,
                ));
            }
        }
    }
    out.sort_by_key(|message| message["tsMs"].as_i64().unwrap_or(0));
    Ok(out)
}

/// What the roster shows of the member that worked in `delegation.thread`.
async fn agent(store: &Store, delegation: &Delegation, running: bool) -> Result<Value, ErrorInfo> {
    let settings: Value = store
        .thread_settings(delegation.thread)
        .await?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let usage = store.session_usage(delegation.thread).await?;
    let name: String = summary(&delegation.task).chars().take(NAME_CHARS).collect();
    Ok(json!({
        "id": delegation.thread.0.to_string(),
        "name": name,
        "nickname": delegation.member,
        "model": settings["model"],
        "reasoningEffort": settings["effort"],
        "ownedPaths": [],
        "tokens": usage.input + usage.output,
        "startedAt": rfc3339(delegation.created),
        "state": if running { "running" } else { "done" },
        "parentId": delegation.parent.0.to_string(),
    }))
}

/// The count of messages per sender and receiver, as the roster draws them.
fn message_counts(mail: &[Value]) -> Vec<Value> {
    let mut counts: BTreeMap<(String, String), (u64, i64, String)> = BTreeMap::new();
    for message in mail {
        let key = (
            message["fromId"].as_str().unwrap_or_default().to_string(),
            message["toId"].as_str().unwrap_or_default().to_string(),
        );
        let slot = counts.entry(key).or_insert((0, 0, String::new()));
        slot.0 += 1;
        let at = message["tsMs"].as_i64().unwrap_or(0);
        if at >= slot.1 {
            slot.1 = at;
            slot.2 = message["delivery"].as_str().unwrap_or_default().to_string();
        }
    }
    counts
        .into_iter()
        .map(|((from, to), (count, at, delivery))| {
            json!({ "fromId": from, "toId": to, "count": count, "lastTsMs": at, "lastDelivery": delivery })
        })
        .collect()
}

/// After the member of `thread` started (`running`) or ended its work:
/// tells those watching the thread its delegations began from.
pub(crate) async fn delegation_changed(store: &Store, thread: SessionId, running: bool) {
    let told: Result<(), ErrorInfo> = async {
        let root = store.delegation_root(thread).await?;
        let tree = store.delegation_tree(root).await?;
        let Some(delegation) = tree.iter().find(|delegation| delegation.thread == thread) else {
            return Ok(());
        };
        let mail = mail(store, root, &tree, &|of| of == thread && running).await?;
        let agent = agent(store, delegation, running).await?;
        let activity = store.activity();
        let latest = mail
            .iter()
            .rev()
            .find(|message| {
                let sent = if running { "spawn" } else { "final" };
                message["delivery"] == sent
                    && (message["toId"] == thread.0.to_string()
                        || message["fromId"] == thread.0.to_string())
            })
            .cloned();
        if let Some(message) = latest {
            let _ = activity.send((
                root,
                crate::Activity::Notice(
                    "messages_appended",
                    json!({ "threadId": root.0.to_string(), "message": message }),
                ),
            ));
        }
        let _ = activity.send((
            root,
            crate::Activity::Notice(
                "team_updated",
                json!({
                    "threadId": root.0.to_string(),
                    "agents": [agent],
                    "messages": message_counts(&mail),
                }),
            ),
        ));
        Ok(())
    }
    .await;
    if let Err(error) = told {
        eprintln!(
            "inocode: the team screen was not told of a delegation: {}",
            error.message
        );
    }
}

/// A rule stopped the call `call_id` of `tool` on `target` in `thread`:
/// tells those watching it, once per rule.
pub(crate) async fn guard_fired(
    store: &Store,
    thread: SessionId,
    call_id: &str,
    tool: &str,
    target: &str,
    rules: &[crate::store::NoteId],
) {
    for rule in rules {
        let (title, reason) = match store.note(*rule).await {
            Ok(Some(note)) => (note.title, summary(&note.body)),
            _ => (format!("rule {}", rule.0), String::new()),
        };
        let _ = store.activity().send((
            thread,
            crate::Activity::Notice(
                "guard_fired",
                json!({
                    "tsMs": crate::store::now(),
                    "threadId": thread.0.to_string(),
                    "toolUseId": call_id,
                    "tool": tool,
                    "target": target,
                    "severity": "block",
                    "result": "blocked",
                    "state": "stopped",
                    "ruleId": rule.0.to_string(),
                    "ruleTitle": title,
                    "reason": reason,
                    "scope": "project",
                }),
            ),
        ));
    }
}

/// Keeps an event of the colleague (`kind` `stall`, `advice` or `error`)
/// when `record`, and tells those watching `thread`.
pub(crate) async fn advisor_event(
    store: &Store,
    thread: SessionId,
    mut event: Value,
    record: bool,
) {
    let kept = match record {
        true => {
            store
                .record_team_event(Some(thread), ADVISOR, event.clone())
                .await
        }
        false => Ok(()),
    };
    if let Err(error) = kept {
        eprintln!(
            "inocode: the colleague's event was not kept: {}",
            error.message
        );
    }
    event["tsMs"] = json!(crate::store::now());
    event["threadId"] = json!(thread.0.to_string());
    let _ = store
        .activity()
        .send((thread, crate::Activity::Notice("advisor_event", event)));
}

/// The failed compactions in a row of `thread`, as its latest kept
/// compaction says.
pub(crate) async fn compaction_failures(store: &Store, thread: SessionId) -> u64 {
    store
        .team_events(COMPACTION, 0, Some(thread), 1)
        .await
        .ok()
        .and_then(|mut events| events.pop())
        .and_then(|event| event.data["consecutiveFailures"].as_u64())
        .unwrap_or(0)
}

/// Keeps a compaction of `thread` that `completed` or failed when
/// `record`, and tells those watching it.
pub(crate) async fn compaction_event(
    store: &Store,
    thread: SessionId,
    completed: bool,
    auto: bool,
    reason: &str,
    record: bool,
) {
    let earlier = compaction_failures(store, thread).await;
    let event = json!({
        "kind": if completed { "completed" } else { "failed" },
        "auto": auto,
        "reason": reason,
        "reattachedFiles": [],
        "pinnedRuleIds": [],
        "consecutiveFailures": if completed { 0 } else { earlier + 1 },
    });
    let kept = match record {
        true => {
            store
                .record_team_event(Some(thread), COMPACTION, event.clone())
                .await
        }
        false => Ok(()),
    };
    if let Err(error) = kept {
        eprintln!("inocode: the compaction was not kept: {}", error.message);
    }
    let mut told = event;
    told["threadId"] = json!(thread.0.to_string());
    let _ = store
        .activity()
        .send((thread, crate::Activity::Notice("compaction_event", told)));
}

/// Keeps that a turn of `thread` put `count` questions to the person,
/// when `record`.
pub(crate) async fn clarifications(store: &Store, thread: SessionId, count: usize, record: bool) {
    if count == 0 || !record {
        return;
    }
    if let Err(error) = store
        .record_team_event(Some(thread), CLARIFICATION, json!({ "count": count }))
        .await
    {
        eprintln!("inocode: the questions were not counted: {}", error.message);
    }
}

/// The counters of the team screen.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Counters {
    wall_clock_ms: i64,
    tokens_in: i64,
    tokens_out: i64,
    wait_agent_calls: i64,
    clarifications: i64,
    false_positives: i64,
    stalls_detected: i64,
}

impl Counters {
    fn add(&mut self, other: &Self) {
        self.wall_clock_ms += other.wall_clock_ms;
        self.tokens_in += other.tokens_in;
        self.tokens_out += other.tokens_out;
        self.wait_agent_calls += other.wait_agent_calls;
        self.clarifications += other.clarifications;
        self.false_positives += other.false_positives;
        self.stalls_detected += other.stalls_detected;
    }

    fn value(&self) -> Value {
        json!({
            "wallClockMs": self.wall_clock_ms,
            "tokensIn": self.tokens_in,
            "tokensOut": self.tokens_out,
            "waitAgentCalls": self.wait_agent_calls,
            "clarifications": self.clarifications,
            "falsePositives": self.false_positives,
            "stallsDetected": self.stalls_detected,
        })
    }
}

/// What was counted since `since`: when, of which thread, and how much.
async fn counted(
    store: &Store,
    since: i64,
) -> Result<Vec<(i64, Option<i64>, Counters)>, ErrorInfo> {
    let mut out = Vec::new();
    let rows = store.request_rows(since, None).await?;
    let mut threads: Vec<i64> = Vec::new();
    for row in &rows {
        let Some(session) = row.session else { continue };
        if !threads.contains(&session) {
            threads.push(session);
        }
        out.push((
            row.at,
            Some(session),
            Counters {
                tokens_in: row.input.unwrap_or(0),
                tokens_out: row.output.unwrap_or(0),
                ..Counters::default()
            },
        ));
    }
    for thread in threads {
        let session = SessionId(thread);
        let starts = store.person_messages(session).await?;
        let own = store.request_rows(since, Some(session)).await?;
        for turn in crate::stats::turns(&starts, &own) {
            let started = turn["startedAt"].as_i64().unwrap_or(0) * 1000;
            if let Some(duration) = turn["durationMs"].as_i64().filter(|_| started >= since) {
                out.push((
                    started,
                    Some(thread),
                    Counters {
                        wall_clock_ms: duration.max(0),
                        ..Counters::default()
                    },
                ));
            }
        }
    }
    for (parent, created) in store.delegations_since(since).await? {
        out.push((
            created,
            Some(parent),
            Counters {
                wait_agent_calls: 1,
                ..Counters::default()
            },
        ));
    }
    for (kind, slot) in [(CLARIFICATION, 0usize), (FALSE_POSITIVE, 1), (ADVISOR, 2)] {
        for event in store
            .team_events(kind, since, None, usize::MAX >> 1)
            .await?
        {
            let mut counters = Counters::default();
            match slot {
                0 => counters.clarifications = event.data["count"].as_i64().unwrap_or(1),
                1 => counters.false_positives = 1,
                _ if event.data["kind"] == "stall" => counters.stalls_detected = 1,
                _ => continue,
            }
            out.push((event.at, event.session, counters));
        }
    }
    Ok(out)
}

/// The latest message of each turn numbered as the person reads them:
/// turn `n` begins with the person's `n`th message, and its messages are
/// numbered from 1 there. Messages before the first are of turn 0.
fn numbered(messages: &[StoredMessage]) -> Vec<(i64, i64)> {
    let (mut turn, mut item) = (0i64, 0i64);
    messages
        .iter()
        .map(|stored| {
            if matches!(
                &stored.message.body,
                Body::User {
                    from: Speaker::Person,
                    ..
                }
            ) {
                turn += 1;
                item = 0;
            }
            item += 1;
            (turn, item)
        })
        .collect()
}

/// `#<turn>.<item>`.
fn reference(text: &str) -> Option<(i64, i64)> {
    let (turn, item) = text.trim().strip_prefix('#')?.split_once('.')?;
    Some((turn.parse().ok()?, item.parse().ok()?))
}

impl crate::Core {
    /// `metrics/summary {since?}`: the counters since `since`, in all and
    /// per thread.
    pub async fn metrics_summary(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let since = since_param(params)?;
        let mut total = Counters::default();
        let mut threads: BTreeMap<i64, Counters> = BTreeMap::new();
        for (_, thread, counters) in counted(self.store()?, since).await? {
            total.add(&counters);
            if let Some(thread) = thread {
                threads.entry(thread).or_default().add(&counters);
            }
        }
        let per_thread: Vec<Value> = threads
            .iter()
            .map(|(thread, counters)| {
                json!({ "threadId": thread.to_string(), "counters": counters.value() })
            })
            .collect();
        Ok(json!({ "counters": total.value(), "perThread": per_thread }))
    }

    /// `metrics/history {since?, bucket: "hour" | "day"}`: the counters per
    /// hour or day (UTC) that has any, oldest first.
    pub async fn metrics_history(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let since = since_param(params)?;
        let size = match params.get("bucket").and_then(Value::as_str) {
            None | Some("hour") => 3_600_000,
            Some("day") => 86_400_000,
            Some(_) => {
                return Err(ErrorInfo::new(
                    "invalid_params",
                    "\"bucket\" must be hour or day",
                ))
            }
        };
        let mut buckets: BTreeMap<i64, Counters> = BTreeMap::new();
        for (at, _, counters) in counted(self.store()?, since).await? {
            buckets
                .entry(at.div_euclid(size) * size)
                .or_default()
                .add(&counters);
        }
        let list: Vec<Value> = buckets
            .iter()
            .map(|(start, counters)| json!({ "startMs": start, "counters": counters.value() }))
            .collect();
        Ok(json!({ "buckets": list }))
    }

    /// `metrics/markFalsePositive {threadId, source?}`: the person marks a
    /// sign of `source` (the colleague's, a rule's) in the thread as wrong.
    pub async fn mark_false_positive(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let thread = thread_param(params)?;
        let source = params
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or(ADVISOR)
            .to_string();
        self.store()?
            .record_team_event(Some(thread), FALSE_POSITIVE, json!({ "source": source }))
            .await?;
        Ok(json!({}))
    }

    /// `advisor/events {limit?}`: the colleague's latest signs, advice and
    /// failures, the latest first.
    pub async fn advisor_events(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let limit = limit(params, 50)?;
        let events: Vec<Value> = self
            .store()?
            .team_events(ADVISOR, 0, None, limit)
            .await?
            .into_iter()
            .map(|event| {
                let mut data = event.data;
                data["tsMs"] = json!(event.at);
                data["threadId"] = json!(event.session.map(|thread| thread.to_string()));
                data
            })
            .collect();
        Ok(json!({ "events": events }))
    }

    /// `toolOutput/list {limit?}`: the latest tool results kept apart for
    /// their size, the latest first.
    pub async fn tool_output_list(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let limit = limit(params, 50)?;
        let items: Vec<Value> = self
            .store()?
            .kept_outputs(limit)
            .await?
            .into_iter()
            .map(|(thread, seq, created, body, bytes)| {
                let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                json!({
                    "id": format!("{thread}:{seq}"),
                    "tsMs": created,
                    "bytes": bytes,
                    "approxTokens": (bytes as f64 / crate::compaction::FALLBACK_BYTES_PER_TOKEN) as i64,
                    "tool": body["body"]["name"],
                    "threadId": thread.to_string(),
                    "callId": body["body"]["call_id"],
                })
            })
            .collect();
        Ok(json!({ "items": items }))
    }

    /// `toolOutput/read {id, limit?}`: a tool result `toolOutput/list`
    /// named, cut to `limit` characters (20,000 when absent).
    pub async fn tool_output_read(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
        let invalid = || {
            ErrorInfo::new(
                "invalid_params",
                "\"id\" must be an id toolOutput/list gave",
            )
        };
        let (thread, seq) = id.split_once(':').ok_or_else(invalid)?;
        let thread = SessionId(thread.parse().map_err(|_| invalid())?);
        let seq: i64 = seq.parse().map_err(|_| invalid())?;
        let max = match params.get("limit") {
            None | Some(Value::Null) => 20_000,
            Some(value) => value.as_u64().filter(|max| *max > 0).ok_or_else(|| {
                ErrorInfo::new("invalid_params", "\"limit\" must be a count of characters")
            })? as usize,
        };
        let found = self.store()?.since(thread, seq - 1, 1).await?;
        let Some(Body::ToolResult { content, .. }) = found
            .into_iter()
            .find(|stored| stored.seq == seq)
            .map(|stored| stored.message.body)
        else {
            return Err(ErrorInfo::new("not_found", format!("no tool output {id}")));
        };
        let (text, truncated) = cut(&content, max);
        Ok(json!({ "id": id, "bytes": content.len(), "text": text, "truncated": truncated }))
    }

    /// `messages/list {threadId, limit?}`: what passed between the thread and
    /// the members its delegations reached, the latest `limit`, in time order.
    pub async fn messages_list(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let root = thread_param(params)?;
        let limit = limit(params, 200)?;
        let store = self.store()?;
        let tree = store.delegation_tree(root).await?;
        let mut mail = mail(store, root, &tree, &|thread| self.turn_running(thread)).await?;
        let skip = mail.len().saturating_sub(limit);
        Ok(json!({ "messages": mail.split_off(skip) }))
    }

    /// `messages/resolve {threadId, turnId, itemIndex?}` or `{threadId, id:
    /// "#<turn>.<item>"}`: a message of the thread with its numbers. `turnId`
    /// is a message's `seq`; `itemIndex` counts messages on from it.
    pub async fn messages_resolve(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let thread = thread_param(params)?;
        let messages = self.store()?.all_messages(thread).await?;
        let numbers = numbered(&messages);
        let position = match (
            params.get("id").and_then(Value::as_str),
            params.get("turnId"),
        ) {
            (Some(id), _) => {
                let wanted = reference(id).ok_or_else(|| {
                    ErrorInfo::new("invalid_params", "\"id\" must be #<turn>.<item>")
                })?;
                numbers.iter().position(|number| *number == wanted)
            }
            (None, Some(turn)) => {
                let seq = turn
                    .as_i64()
                    .or_else(|| turn.as_str()?.trim().parse().ok())
                    .ok_or_else(|| ErrorInfo::new("invalid_params", "\"turnId\" must be a seq"))?;
                let index = params.get("itemIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
                messages
                    .iter()
                    .position(|stored| stored.seq == seq)
                    .map(|start| start + index)
                    .filter(|at| *at < messages.len())
            }
            (None, None) => {
                return Err(ErrorInfo::new(
                    "invalid_params",
                    "requires \"id\" or \"turnId\"",
                ))
            }
        }
        .ok_or_else(|| ErrorInfo::new("not_found", "no such message in the thread"))?;
        let stored = &messages[position];
        let (turn, item) = numbers[position];
        let max = params
            .get("maxChars")
            .and_then(Value::as_u64)
            .map_or(usize::MAX, |max| max as usize);
        let (text, truncated) = cut(&text_of(&stored.message.body), max);
        Ok(json!({
            "threadId": thread.0.to_string(),
            "turnNumber": turn,
            "itemNumber": item,
            "turnId": stored.seq.to_string(),
            "itemId": format!("m{}", stored.seq),
            "role": role_of(&stored.message.body),
            "text": text,
            "truncated": truncated,
        }))
    }

    /// `compaction/state {threadId}`: the thread's failed compactions in a
    /// row, the limit after which automatic compaction stops (`null` for
    /// none), whether it stopped, and its latest compaction.
    pub async fn compaction_state(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let thread = thread_param(params)?;
        let latest = self
            .store()?
            .team_events(COMPACTION, 0, Some(thread), 1)
            .await?
            .pop();
        let failures = latest
            .as_ref()
            .and_then(|event| event.data["consecutiveFailures"].as_u64())
            .unwrap_or(0);
        let last = latest.map(|event| {
            let mut data = event.data;
            data["threadId"] = json!(thread.0.to_string());
            data
        });
        let tuning = self.tuning().await?;
        let limit = tuning.compaction_failures;
        Ok(json!({
            "consecutiveFailures": failures,
            "maxFailures": (limit > 0).then_some(limit),
            "breakerTripped": limit > 0 && tuning.metrics && failures >= limit,
            "lastEvent": last,
        }))
    }

    /// `team/status {threadId}`: the members the thread's delegations
    /// reached, and how many messages passed between whom.
    pub async fn team_status(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let root = thread_param(params)?;
        let store = self.store()?;
        let tree = store.delegation_tree(root).await?;
        let mut agents = Vec::with_capacity(tree.len());
        for delegation in &tree {
            agents.push(agent(store, delegation, self.turn_running(delegation.thread)).await?);
        }
        let mail = mail(store, root, &tree, &|thread| self.turn_running(thread)).await?;
        Ok(json!({ "agents": agents, "messages": message_counts(&mail) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Message;

    fn stored(seq: i64, body: Body) -> StoredMessage {
        StoredMessage {
            seq,
            created: seq,
            message: Message {
                id: seq.to_string(),
                body,
            },
        }
    }

    fn user(from: Speaker) -> Body {
        Body::User {
            from,
            parts: vec!["x".into()],
            images: Vec::new(),
        }
    }

    #[test]
    fn messages_are_numbered_by_the_persons_turns() {
        let tool = Body::ToolResult {
            call_id: "c".into(),
            name: "read".into(),
            content: "y".into(),
            is_error: false,
            images: Vec::new(),
        };
        let messages = [
            stored(1, user(Speaker::Harness("note".into()))),
            stored(2, user(Speaker::Person)),
            stored(3, tool.clone()),
            stored(4, user(Speaker::Harness("nudge".into()))),
            stored(5, user(Speaker::Person)),
            stored(6, tool),
        ];
        assert_eq!(
            numbered(&messages),
            [(0, 1), (1, 1), (1, 2), (1, 3), (2, 1), (2, 2)]
        );
        assert_eq!(reference("#2.1"), Some((2, 1)));
        assert_eq!(reference("2.1"), None);
    }

    #[test]
    fn threads_are_named_by_number_or_text() {
        assert_eq!(
            thread_param(&json!({"threadId": "12"})).unwrap(),
            SessionId(12)
        );
        assert_eq!(
            thread_param(&json!({"thread_id": 3})).unwrap(),
            SessionId(3)
        );
        assert!(thread_param(&json!({"threadId": "thr_x"})).is_err());
        assert_eq!(cut("abcdef", 3), ("abc".to_string(), true));
        assert_eq!(cut("ab", 3), ("ab".to_string(), false));
    }

    #[test]
    fn messages_are_counted_per_sender_and_receiver() {
        let mail = [
            json!({"fromId": "1", "toId": "2", "tsMs": 5, "delivery": "spawn"}),
            json!({"fromId": "2", "toId": "1", "tsMs": 9, "delivery": "final"}),
            json!({"fromId": "1", "toId": "2", "tsMs": 7, "delivery": "spawn"}),
        ];
        let counts = message_counts(&mail);
        assert_eq!(counts[0]["count"], 2);
        assert_eq!(counts[0]["lastTsMs"], 7);
        assert_eq!(counts[1]["lastDelivery"], "final");
    }
}
