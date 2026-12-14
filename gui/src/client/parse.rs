//! JSON parsing and request-parameter builders.

use super::*;
use serde_json::{json, Value};
use std::process::Command as Proc;

// ------------------------------------------------------------------ helpers

pub(super) fn is_auth_error(message: &str) -> bool {
    message.contains("401") || message.to_ascii_lowercase().contains("unauthorized")
}

pub(super) fn item_id(item: &Value) -> Option<String> {
    item.get("id").and_then(Value::as_str).map(str::to_string)
}

pub(super) fn status_label(status: &str) -> &'static str {
    match status {
        "inProgress" => "実行中",
        "completed" => "完了",
        "failed" => "失敗",
        "declined" => "拒否",
        _ => "",
    }
}

/// One-line description of a command / tool item, or None for item kinds that
/// are not shown as rows. A command written over several lines is put on one line (the row is
/// one line high: the other lines were drawn over the rows below it).
pub fn tool_text(item: &Value) -> Option<String> {
    tool_text_lines(item).map(|t| one_line(&t))
}

/// The lines of a text as one line: each line break (and the spaces around it) is one space.
pub fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn tool_text_lines(item: &Value) -> Option<String> {
    let status = status_label(item.get("status").and_then(Value::as_str).unwrap_or(""));
    let suffix = if status.is_empty() {
        String::new()
    } else {
        format!(" — {status}")
    };
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => {
            let inner = shell_inner(item.get("command").and_then(Value::as_str).unwrap_or(""));
            let cmd = inner.as_str();
            let exit = item
                .get("exitCode")
                .and_then(Value::as_i64)
                .filter(|c| *c != 0)
                .map(|c| format!(" (終了コード {c})"))
                .unwrap_or_default();
            Some(format!("実行: {cmd}{suffix}{exit}"))
        }
        "fileChange" => {
            let n = item
                .get("changes")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            Some(format!("ファイル変更 {n} 件{suffix}"))
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("");
            Some(if tool == "exec" {
                exec_text(item)
            } else {
                format!("ツール {server}/{tool}{suffix}")
            })
        }
        "dynamicToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("");
            if let Some(text) = own_tool_text(item) {
                return Some(text);
            }
            Some(if tool == "exec" {
                exec_text(item)
            } else {
                format!("ツール {tool}{suffix}")
            })
        }
        // Claude: "Thinking…" while it runs, "Thought for {s}s" afterwards; no seconds when they
        // round to 0 (Codex: "Thinking" / "Thought for {elapsed}" / "Thought").
        "reasoning" => {
            let ms = |k: &str| item.get(k).and_then(Value::as_i64);
            let secs = match (ms("startedAtMs"), ms("completedAtMs")) {
                (Some(a), Some(b)) if b >= a => Some(((b - a) + 500) / 1000),
                _ => None,
            };
            let done =
                secs.is_some() || item.get("status").and_then(Value::as_str) == Some("completed");
            Some(match secs {
                _ if !done => "思考しています…".to_string(),
                Some(s) if s >= 1 => format!("{s}秒間思考しました"),
                _ => "思考しました".to_string(),
            })
        }
        // /review: the start (what is reviewed) and the result (the findings, as the body).
        "enteredReviewMode" => Some("レビューを開始しました".to_string()),
        "exitedReviewMode" => Some("レビューの結果".to_string()),
        "plan" => Some("プラン".to_string()),
        "contextCompaction" => Some("コンテキストを圧縮しました".to_string()),
        // Claude: "Searching web" / "Searched web" / "Failed to search web" + the query; Codex:
        // "Searching the web" / "Searched the web" + "for {query}". The item has no status: it
        // starts with no query, action and results, and completes with them.
        "webSearch" => {
            let q = item
                .get("query")
                .and_then(Value::as_str)
                .or_else(|| item.pointer("/action/query").and_then(Value::as_str))
                .unwrap_or("");
            let failed = item.get("status").and_then(Value::as_str) == Some("failed");
            let given = |k: &str| item.get(k).map(|v| !v.is_null()).unwrap_or(false);
            let done = failed || given("results") || given("action") || !q.is_empty();
            let act = |k: &str| {
                item.pointer(&format!("/action/{k}"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            };
            let with = |label: &str, what: &str| {
                if what.is_empty() {
                    label.to_string()
                } else {
                    format!("{label}: {what}")
                }
            };
            // What is searched: the item's `tool` (an older server has none: the web).
            let target = match item.get("tool").and_then(Value::as_str) {
                Some("shopping_search") => "ショッピング",
                Some("media_search") => "メディア",
                _ => "ウェブ",
            };
            Some(if !done {
                format!("{target}を検索しています…")
            } else if failed {
                with(&format!("{target}の検索に失敗しました"), q)
            } else {
                match item.pointer("/action/type").and_then(Value::as_str) {
                    Some("openPage") => with("ページを開きました", act("url")),
                    Some("findInPage") => with("ページ内を検索しました", act("pattern")),
                    _ => with(&format!("{target}を検索しました"), q),
                }
            })
        }
        "imageView" => Some(format!(
            "画像を表示: {}",
            item.get("path").and_then(Value::as_str).unwrap_or("")
        )),
        "collabAgentToolCall" => {
            let states = item.get("agentsStates").and_then(Value::as_object);
            let count = |want: &[&str]| {
                states
                    .map(|m| {
                        m.values()
                            .filter(|v| {
                                want.contains(
                                    &v.get("status").and_then(Value::as_str).unwrap_or(""),
                                )
                            })
                            .count()
                    })
                    .unwrap_or(0)
            };
            let done = item.get("status").and_then(Value::as_str) != Some("inProgress");
            Some(
                match item.get("tool").and_then(Value::as_str).unwrap_or("") {
                    "spawnAgent" => "サブエージェントを起動".to_string(),
                    "wait" if done => format!(
                        "待機が完了 ({} 件完了)",
                        count(&["completed", "errored", "shutdown", "interrupted"])
                    ),
                    "wait" => format!("待機中 ({} 件実行中)", count(&["running", "pendingInit"])),
                    "sendInput" | "sendMessage" | "followupTask" => {
                        "サブエージェントへメッセージを送信".to_string()
                    }
                    "closeAgent" => "サブエージェントを終了".to_string(),
                    "interruptAgent" => "サブエージェントを中断".to_string(),
                    "resumeAgent" => "サブエージェントを再開".to_string(),
                    _ => "サブエージェントの一覧".to_string(),
                },
            )
        }
        "subAgentActivity" => {
            let path = item.get("agentPath").and_then(Value::as_str).unwrap_or("");
            let what = match item.get("kind").and_then(Value::as_str).unwrap_or("") {
                "started" => "が起動",
                "interacted" => "が応答",
                "interrupted" => "が中断",
                "completed" => "が完了",
                _ => "",
            };
            Some(format!("サブエージェント {path} {what}"))
        }
        _ => None,
    }
}

/// The params of thread/approveGuardianDeniedActionById for a refused review (the params of its
/// item/autoApprovalReview/completed notification).
pub fn approve_by_id_params(thread: &str, denied: &Value) -> Value {
    json!({ "threadId": thread, "reviewId": denied.get("reviewId") })
}

fn snake(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_uppercase() {
            out.push('_');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The notification of a refused review as the event the server wants back (the same fields in
/// snake_case: the review's own, and its action).
pub fn guardian_event(p: &Value) -> Value {
    fn conv(v: &Value, key: &str) -> Value {
        match v {
            Value::Object(m) => {
                Value::Object(m.iter().map(|(k, x)| (snake(k), conv(x, k))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| conv(x, key)).collect()),
            Value::String(s)
                if matches!(
                    key,
                    "type"
                        | "source"
                        | "status"
                        | "decisionSource"
                        | "riskLevel"
                        | "userAuthorization"
                ) =>
            {
                Value::String(snake(s))
            }
            other => other.clone(),
        }
    }
    let review = p.get("review").unwrap_or(&Value::Null);
    let mut e = json!({
        "id": p.get("reviewId"),
        "turn_id": p.get("turnId"),
        "started_at_ms": p.get("startedAtMs"),
        "completed_at_ms": p.get("completedAtMs"),
        "target_item_id": p.get("targetItemId"),
        "status": conv(review.get("status").unwrap_or(&Value::Null), "status"),
        "risk_level": conv(review.get("riskLevel").unwrap_or(&Value::Null), "riskLevel"),
        "user_authorization": conv(review.get("userAuthorization").unwrap_or(&Value::Null), "userAuthorization"),
        "rationale": review.get("rationale"),
        "decision_source": conv(p.get("decisionSource").unwrap_or(&Value::Null), "decisionSource"),
        "action": conv(p.get("action").unwrap_or(&Value::Null), "action"),
    });
    if let Some(m) = e.as_object_mut() {
        m.retain(|_, v| !v.is_null());
    }
    e
}

/// The title a model made: the `title` of its JSON answer, or its first line; no quotes, at most
/// 60 characters. None when it made nothing.
pub fn clean_title(raw: &str) -> Option<String> {
    let raw = raw.trim();
    // A model without structured output may fence the JSON or put words around it: take the object.
    let object = match (raw.find('{'), raw.rfind('}')) {
        (Some(a), Some(b)) if a < b => &raw[a..=b],
        _ => raw,
    };
    let text = serde_json::from_str::<Value>(object)
        .ok()
        .and_then(|v| v.get("title").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| {
            // No JSON: the first line that is not a fence.
            raw.lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("```"))
                .unwrap_or("")
                .to_string()
        });
    let t = text
        .trim()
        .trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '「' | '」' | '『' | '』' | '“' | '”' | '`')
        })
        .trim()
        .trim_end_matches('。')
        .trim();
    if t.is_empty() {
        None
    } else {
        Some(t.chars().take(60).collect())
    }
}

/// A command as it was typed: the escaping the server adds to backslashes is taken back (a
/// doubled backslash that starts a word stays: a network path).
pub fn unescape_command(cmd: &str) -> String {
    let mut out = String::new();
    let mut prev: Option<char> = None;
    let mut it = cmd.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\'
            && it.peek() == Some(&'\\')
            && prev
                .map(|p| !p.is_whitespace() && p != '"' && p != '\'' && p != '\\')
                .unwrap_or(false)
        {
            it.next();
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// The command inside a shell's launch line ("powershell.exe -NoProfile -Command '...'", "bash -lc ...",
/// "cmd /c ..."): what was asked to run, the way Codex Desktop and Claude Desktop show it. A line
/// that is not such a launch stays as it is.
pub fn shell_inner(cmd: &str) -> String {
    let cmd = unescape_command(cmd.trim());
    // The next word (a quoted one keeps its spaces) and what follows it.
    fn word(s: &str) -> Option<(String, &str)> {
        let s = s.trim_start();
        let first = s.chars().next()?;
        if first == '"' || first == '\'' {
            let end = s[1..].find(first)? + 1;
            Some((s[1..end].to_string(), &s[end + 1..]))
        } else {
            let end = s.find(char::is_whitespace).unwrap_or(s.len());
            Some((s[..end].to_string(), &s[end..]))
        }
    }
    let Some((exe, mut rest)) = word(&cmd) else {
        return cmd;
    };
    let base = exe.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
    let base = base.trim_end_matches(".exe");
    if !matches!(base, "powershell" | "pwsh" | "cmd" | "bash" | "sh" | "zsh") {
        return cmd;
    }
    while let Some((w, after)) = word(rest) {
        let l = w.to_lowercase();
        if matches!(
            l.as_str(),
            "-command" | "-c" | "-lc" | "-cl" | "-ic" | "-ilc" | "/c" | "/k"
        ) {
            let inner = after.trim();
            let quoted = inner.len() >= 2
                && ((inner.starts_with('\'') && inner.ends_with('\''))
                    || (inner.starts_with('"') && inner.ends_with('"')));
            return if quoted {
                inner[1..inner.len() - 1].to_string()
            } else {
                inner.to_string()
            };
        }
        if !(l.starts_with('-') || l.starts_with('/')) {
            return cmd;
        }
        // These flags take a value.
        rest = if matches!(
            l.as_str(),
            "-executionpolicy" | "-windowstyle" | "-workingdirectory"
        ) {
            word(after).map(|x| x.1).unwrap_or(after)
        } else {
            after
        };
    }
    cmd
}

/// The code mode's `exec` (a script that calls the other tools): what it is doing.
fn exec_text(item: &Value) -> String {
    match item.get("status").and_then(Value::as_str).unwrap_or("") {
        "completed" => "コードを実行しました".to_string(),
        "failed" => "コードの実行に失敗しました".to_string(),
        _ => "コードを実行しています…".to_string(),
    }
}

/// Whether a row's text is of something that is still going on.
pub fn is_running(text: &str) -> bool {
    text.ends_with('…') || text.ends_with("実行中")
}

/// The changes of a fileChange item (what an apply_patch writes, also while it is still being
/// written) as one unified diff: a new file is all added lines, a deleted one all removed lines,
/// and a changed one keeps its own hunks.
pub fn file_changes_diff(changes: &Value) -> String {
    let mut out = String::new();
    for c in changes.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let path = c.get("path").and_then(Value::as_str).unwrap_or("");
        let diff = c.get("diff").and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!("diff --git a/{path} b/{path}\n"));
        let lines: Vec<&str> = diff.lines().collect();
        match c.pointer("/kind/type").and_then(Value::as_str) {
            Some("add") => {
                out.push_str(&format!("@@ -0,0 +1,{} @@\n", lines.len()));
                for l in lines {
                    out.push_str(&format!("+{l}\n"));
                }
            }
            Some("delete") => {
                out.push_str(&format!("@@ -1,{} +0,0 @@\n", lines.len()));
                for l in lines {
                    out.push_str(&format!("-{l}\n"));
                }
            }
            _ => {
                if !diff.contains("@@") {
                    out.push_str(&format!("@@ -1,{0} +1,{0} @@\n", lines.len()));
                }
                out.push_str(diff);
                if !diff.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// The body shown when a tool row is expanded.
pub fn tool_detail(item: &Value) -> String {
    let text = |k: &str| {
        item.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "commandExecution" => {
            // The whole line, wrapper included, is in the body.
            let out = text("aggregatedOutput");
            let full = unescape_command(&text("command"));
            if out.is_empty() {
                format!("$ {full}")
            } else {
                format!("$ {full}\n{out}")
            }
        }
        "fileChange" => item
            .get("changes")
            .map(file_changes_diff)
            .unwrap_or_default(),
        "mcpToolCall" | "dynamicToolCall" => {
            let mut out = String::new();
            if let Some(a) = item.get("arguments").filter(|a| !a.is_null()) {
                out.push_str(&format!("引数: {a}\n"));
            }
            if let Some(r) = item.get("result").filter(|r| !r.is_null()) {
                out.push_str(&format!("結果: {r}\n"));
            }
            if let Some(e) = item.get("error").filter(|e| !e.is_null()) {
                out.push_str(&format!("エラー: {e}\n"));
            }
            out.trim_end().to_string()
        }
        // The summary; the raw content only when there is no summary.
        "reasoning" => {
            let join = |k: &str| {
                item.get(k)
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    })
                    .unwrap_or_default()
            };
            let summary = join("summary");
            if summary.is_empty() {
                join("content")
            } else {
                summary
            }
        }
        "webSearch" => {
            let mut out: Vec<String> = Vec::new();
            if let Some(p) = item
                .get("provider")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
            {
                out.push(format!("提供元: {p}"));
            }
            for r in item
                .get("results")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("");
                let mut block = s("title").to_string();
                for part in [s("url"), s("snippet")] {
                    if !part.is_empty() {
                        if !block.is_empty() {
                            block.push('\n');
                        }
                        block.push_str(part);
                    }
                }
                if !block.is_empty() {
                    out.push(block);
                }
            }
            out.join("\n\n")
        }
        "plan" => text("text"),
        "enteredReviewMode" | "exitedReviewMode" => text("review"),
        "collabAgentToolCall" => {
            let mut out = text("prompt");
            if let Some(m) = item.get("agentsStates").and_then(Value::as_object) {
                for (agent, st) in m {
                    let status = st.get("status").and_then(Value::as_str).unwrap_or("");
                    let msg = st.get("message").and_then(Value::as_str).unwrap_or("");
                    out.push_str(&format!("\n{agent}: {status} {msg}"));
                }
            }
            out.trim().to_string()
        }
        _ => String::new(),
    }
}

pub(super) fn thread_title(thread: &Value) -> String {
    let name = thread
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let text = if name.is_empty() {
        thread
            .get("preview")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
    } else {
        name
    };
    let first_line = text.lines().next().unwrap_or("");
    if first_line.is_empty() {
        "(無題)".to_string()
    } else {
        first_line.chars().take(60).collect()
    }
}

pub fn parse_threads(result: &Value) -> Vec<ThreadInfo> {
    let states = result.get("readStates");
    result
        .get("data")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|t| {
                    let id = t.get("id")?.as_str()?.to_string();
                    let read = states.and_then(|s| s.get(&id));
                    let unread = read
                        .and_then(|r| r.get("firstUnread"))
                        .map(|v| !v.is_null())
                        .unwrap_or(false);
                    let revision = read
                        .and_then(|r| r.get("revision"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let pinned =
                        t.pointer("/section/name").and_then(Value::as_str) == Some("Pinned");
                    let flags = t.pointer("/status/activeFlags").and_then(Value::as_array);
                    let waiting = flags
                        .map(|f| {
                            f.iter()
                                .filter_map(Value::as_str)
                                .any(|x| x.starts_with("waitingOn"))
                        })
                        .unwrap_or(false);
                    let status = match t.pointer("/status/type").and_then(Value::as_str) {
                        Some("active") if waiting => 4,
                        Some("active") => 1,
                        Some("systemError") => 3,
                        _ => 0,
                    };
                    Some(ThreadInfo {
                        title: thread_title(t),
                        cwd: t
                            .get("cwd")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        id,
                        pinned,
                        unread,
                        revision,
                        status,
                        parent: t
                            .get("parentThreadId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn history_from_thread(thread: &Value) -> Vec<Msg> {
    let mut out = Vec::new();
    let turns = thread
        .get("turns")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for turn in turns {
        let turn_id = turn
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        for (item_index, item) in turn
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let item_index = item_index as i32;
            let id = item_id(&item).unwrap_or_default();
            match item.get("type").and_then(Value::as_str) {
                Some("userMessage") => {
                    let text = item
                        .get("content")
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    out.push(Msg {
                        id,
                        role: "user".into(),
                        text,
                        detail: String::new(),
                        turn_id: turn_id.clone(),
                        item_index,
                    });
                }
                Some("agentMessage") => {
                    let text = item
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    out.push(Msg {
                        id,
                        role: "assistant".into(),
                        text,
                        detail: String::new(),
                        turn_id: turn_id.clone(),
                        item_index,
                    });
                }
                _ => {
                    if let Some(text) = tool_text(&item) {
                        out.push(Msg {
                            id,
                            role: "tool".into(),
                            text,
                            detail: tool_detail(&item),
                            turn_id: turn_id.clone(),
                            item_index,
                        });
                    }
                }
            }
        }
    }
    group_evidence(out)
}

/// InoCode's own tools in the history (the server makes their calls into dynamic tool calls):
/// the same line the chat showed live (inocode/tool/used).
pub fn own_tool_text(item: &Value) -> Option<String> {
    let tool = item.get("tool").and_then(Value::as_str)?;
    let args = item.get("arguments").cloned().unwrap_or(Value::Null);
    let arg = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let output: Value = item
        .get("contentItems")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find_map(|c| c.get("text").and_then(Value::as_str)))
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(Value::Null);
    let count = output.get("count").and_then(Value::as_u64);
    let with = |what: &str, q: String| {
        let n = count.map(|n| format!(" — {n} 件")).unwrap_or_default();
        if q.is_empty() {
            format!("{what}{n}")
        } else {
            format!("{what}: {q}{n}")
        }
    };
    Some(match tool {
        "search_knowledge" => with("知識を検索しました", arg("query")),
        "search_evidence" => with("根拠を検索しました", arg("query")),
        "read_knowledge" => format!("知識を読みました: {}", arg("id")),
        "record_evidence" => format!("根拠を記録しました: {}", arg("claim")),
        "verify_evidence_document" => "文書を根拠と照合しました".to_string(),
        "kb_propose" => {
            let what = match arg("kind").as_str() {
                "failure" => "失敗を記録しました",
                "fact" => "事実を記録しました",
                _ => "ページを登録しました",
            };
            format!("{what}: {}", arg("title"))
        }
        "kb_prohibit" => format!("禁止事項を登録しました: {}", arg("title")),
        "kb_reject" => format!("記録を却下しました: {}", arg("id")),
        _ => return None,
    })
}

/// Evidence recorded one after another is one row: "recorded n pieces of evidence", the claims
/// in its body.
fn group_evidence(rows: Vec<Msg>) -> Vec<Msg> {
    const ONE: &str = "根拠を記録しました: ";
    let mut out: Vec<Msg> = Vec::new();
    let mut run: Vec<Msg> = Vec::new();
    let flush = |run: &mut Vec<Msg>, out: &mut Vec<Msg>| {
        if run.len() > 1 {
            let mut first = run[0].clone();
            first.detail = run
                .iter()
                .map(|m| format!("- {}", m.text.trim_start_matches(ONE)))
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            first.text = format!("根拠を {} 件記録しました", run.len());
            out.push(first);
        } else {
            out.extend(run.drain(..));
        }
        run.clear();
    };
    for m in rows {
        if m.role == "tool" && m.text.starts_with(ONE) {
            run.push(m);
        } else if m.role == "tool" && !run.is_empty() && !m.text.contains("思考") {
            // a thinking row between two records does not split them; anything else does
            flush(&mut run, &mut out);
            out.push(m);
        } else if m.role == "tool" && !run.is_empty() {
            continue;
        } else {
            flush(&mut run, &mut out);
            out.push(m);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The id of the turn of a thread (thread/resume, thread/read) that is still in progress.
pub(super) fn running_turn(thread: &Value) -> Option<String> {
    thread
        .get("turns")
        .and_then(Value::as_array)?
        .iter()
        .rev()
        .find(|t| t.get("status").and_then(Value::as_str) == Some("inProgress"))
        .and_then(|t| t.get("id").and_then(Value::as_str))
        .map(str::to_string)
}

pub(super) fn thread_start_params(s: &Settings) -> Value {
    let mut p = json!({});
    // INOCODE_GUI_EPHEMERAL=1 (the snapshot runs against the real home): the thread is not kept.
    if std::env::var("INOCODE_GUI_EPHEMERAL").is_ok() {
        p["ephemeral"] = json!(true);
    }
    let (policy, sandbox, reviewer) = s.permission(false);
    if let Some(v) = policy {
        p["approvalPolicy"] = json!(v);
    }
    if let Some(v) = sandbox {
        p["sandbox"] = json!(v);
    }
    if let Some(v) = reviewer {
        p["approvalsReviewer"] = json!(v);
    }
    if let Some(m) = &s.model {
        p["model"] = json!(m);
        if let Some(pr) = &s.model_provider {
            p["modelProvider"] = json!(pr);
        }
    }
    if let Some(t) = &s.service_tier {
        p["serviceTier"] = match t {
            Some(id) => json!(id),
            None => Value::Null,
        };
    }
    if let Some(c) = &s.cwd {
        p["cwd"] = json!(c);
    }
    if s.daybreak {
        p["daybreakEnabled"] = json!(true);
    }
    p
}

pub(super) fn sandbox_policy(mode: &str) -> Option<Value> {
    match mode {
        "read-only" => Some(json!({ "type": "readOnly" })),
        "danger-full-access" => Some(json!({ "type": "dangerFullAccess" })),
        "workspace-write" => Some(json!({ "type": "workspaceWrite" })),
        _ => None,
    }
}

/// Per-turn fields. Model, effort and speed go with every turn (as in the desktop
/// client); permissions only when thread/settings/update is unavailable.
pub(super) fn turn_overrides(s: &Settings, with_permissions: bool, params: &mut Value) {
    if with_permissions {
        let (policy, sandbox, reviewer) = s.permission(true);
        if let Some(v) = policy {
            params["approvalPolicy"] = json!(v);
        }
        if let Some(v) = sandbox.as_deref().and_then(sandbox_policy) {
            params["sandboxPolicy"] = v;
        }
        if let Some(v) = reviewer {
            params["approvalsReviewer"] = json!(v);
        }
    }
    if let Some(t) = &s.service_tier {
        params["serviceTier"] = match t {
            Some(id) => json!(id),
            None => Value::Null,
        };
    }
    if let Some(m) = &s.model {
        params["model"] = json!(m);
        if let Some(program) = s
            .programs
            .iter()
            .find(|x| &x.id == m)
            .and_then(|x| x.program_for(s.daybreak))
        {
            params["cyberAccessProgram"] = json!(program);
        }
    }
    if let Some(e) = &s.effort {
        params["effort"] = json!(e);
    }
    // Plan mode: the model plans and asks instead of working; "default" leaves it again.
    if let Some(m) = &s.model {
        params["collaborationMode"] = json!({
            "mode": if s.plan_mode { "plan" } else { "default" },
            "settings": { "model": m, "reasoning_effort": s.effort, "developer_instructions": null }
        });
    }
    // Without this the model's default decides, and that is "none" for the models of the catalog:
    // no summary of the thinking is asked for, so there is nothing to show.
    params["summary"] = json!(s
        .summary
        .as_deref()
        .filter(|v| !v.is_empty())
        .unwrap_or("auto"));
}

pub(super) fn applied(result: &Value) -> Event {
    let text = |p: &str| {
        result
            .pointer(p)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let approval = match result.get("approvalPolicy") {
        Some(Value::String(s)) => s.clone(),
        Some(v) if !v.is_null() => "granular".to_string(),
        _ => String::new(),
    };
    Event::Applied {
        model: text("/model"),
        effort: text("/reasoningEffort"),
        approval,
        sandbox: text("/sandbox/type"),
        reviewer: text("/approvalsReviewer"),
        cwd: text("/cwd"),
    }
}

pub fn parse_models(result: &Value) -> Vec<ModelInfo> {
    result
        .get("data")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let id = m
                        .get("model")
                        .or_else(|| m.get("id"))?
                        .as_str()?
                        .to_string();
                    let name = m
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or(&id)
                        .to_string();
                    let efforts = m
                        .get("supportedReasoningEfforts")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|e| e.get("reasoningEffort").and_then(Value::as_str))
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let default_effort = m
                        .get("defaultReasoningEffort")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let programs = m
                        .pointer("/availableAccessPrograms/cyber")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let hidden = m.get("hidden").and_then(Value::as_bool).unwrap_or(false);
                    let is_default = m.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
                    let description = m
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let service_tiers = m
                        .get("serviceTiers")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|t| {
                                    Some((
                                        t.get("id")?.as_str()?.to_string(),
                                        t.get("name")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string(),
                                        t.get("description")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let default_service_tier = m
                        .get("defaultServiceTier")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let provider = m
                        .get("modelProvider")
                        .and_then(Value::as_str)
                        .filter(|p| !p.is_empty())
                        .unwrap_or("openai")
                        .to_string();
                    Some(ModelInfo {
                        id,
                        provider,
                        name,
                        description,
                        efforts,
                        default_effort,
                        hidden,
                        is_default,
                        programs,
                        service_tiers,
                        default_service_tier,
                        min_version: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Account state for the screen: logged in or not, and a label (the plan). The e-mail
/// address in the `account/read` reply is never read. The reply has no display-name field
/// (only the workspace name), so, as before, no name is shown.
pub fn parse_account(result: &Value) -> (bool, String) {
    match result.pointer("/account/type").and_then(Value::as_str) {
        Some("chatgpt") => {
            let plan = result
                .pointer("/account/planType")
                .and_then(Value::as_str)
                .unwrap_or("");
            (
                true,
                if plan.is_empty() {
                    "アカウント".to_string()
                } else {
                    plan.to_string()
                },
            )
        }
        Some("apiKey") => (true, "API キー".to_string()),
        Some(_) => (true, "アカウント".to_string()),
        None => {
            let need = result
                .get("requiresOpenaiAuth")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            (
                !need,
                if need {
                    "未ログイン".to_string()
                } else {
                    "ローカル".to_string()
                },
            )
        }
    }
}

pub fn window_label(mins: Option<i64>) -> String {
    match mins {
        Some(m) if m >= 10_000 => "週".to_string(),
        Some(m) if m >= 60 => format!("{}時間", m / 60),
        Some(m) => format!("{m}分"),
        None => "枠".to_string(),
    }
}

pub fn rate_limit_text(snapshot: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for key in ["primary", "secondary"] {
        if let Some(w) = snapshot.get(key).filter(|w| !w.is_null()) {
            let used = w.get("usedPercent").and_then(Value::as_i64).unwrap_or(0);
            let label = window_label(w.get("windowDurationMins").and_then(Value::as_i64));
            parts.push(format!("{label} {used}%"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

pub(super) fn open_url(url: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Proc::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Proc::new("xdg-open").arg(url).spawn();
    }
}

pub(super) fn approval_result(method: &str, params: &Value, decision: Decision) -> Value {
    if method == "item/permissions/requestApproval" {
        return match decision {
            Decision::Accept | Decision::AcceptForSession | Decision::AcceptAlways => json!({
                "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
                "scope": if decision == Decision::AcceptForSession { "session" } else { "turn" },
            }),
            _ => json!({ "permissions": {}, "scope": "turn" }),
        };
    }
    if method == "mcpServer/elicitation/request" {
        let action = match decision {
            Decision::Accept | Decision::AcceptForSession | Decision::AcceptAlways => "accept",
            Decision::Decline => "decline",
            Decision::Cancel => "cancel",
        };
        // "Allow for this session" of a tool approval: the server is told to remember it.
        let is_tool = params
            .pointer("/_meta/codex_approval_kind")
            .and_then(Value::as_str)
            == Some("mcp_tool_call");
        let meta = match (is_tool, decision) {
            (true, Decision::AcceptForSession) => json!({ "persist": "session" }),
            (true, Decision::AcceptAlways) => json!({ "persist": "always" }),
            _ => Value::Null,
        };
        return json!({ "action": action, "content": null, "_meta": meta });
    }
    json!({ "decision": decision.wire() })
}
