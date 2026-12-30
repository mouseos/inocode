//! The conversations of Claude Code and Codex, listed and turned into
//! inocode's messages (docs/evidence/harness-import.md). A call of a tool
//! inocode has under another name (Claude Code's `Bash`, Codex's `shell`)
//! becomes a call of inocode's tool; any other call becomes text in the
//! answer, with its result. Thinking is left out: it can only be sent back
//! to the model that wrote it, as it wrote it.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::conversation::{AssistantPart, Body, Origin, Speaker, StopReason};
use crate::ProviderKind;

/// The harness a conversation comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Harness {
    ClaudeCode,
    Codex,
}

impl Harness {
    /// How it is named where imports are kept.
    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// A conversation another harness keeps.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub harness: Harness,
    /// Its id there.
    pub id: String,
    pub file: PathBuf,
    /// The folder it worked in.
    pub folder: Option<PathBuf>,
    /// When it started, as written there.
    pub started: Option<String>,
    /// The person's first message, cut to [`FIRST_CHARS`].
    pub first: String,
}

/// Characters of the first message a listing shows.
const FIRST_CHARS: usize = 80;

/// The conversations of Claude Code (`~/.claude/projects/*/*.jsonl`) and
/// Codex (`~/.codex/sessions` and `~/.codex/archived_sessions`, plain or
/// zstd), newest first; those with no message of the person are left out.
pub fn list(home: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    for folder in children(&home.join(".claude").join("projects")) {
        for file in children(&folder) {
            if file
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                found.extend(claude_found(&file));
            }
        }
    }
    let codex = home.join(".codex");
    for root in [codex.join("sessions"), codex.join("archived_sessions")] {
        let mut files = Vec::new();
        rollouts(&root, &mut files);
        found.extend(files.iter().filter_map(|file| codex_found(file)));
    }
    found.sort_by(|a, b| b.started.cmp(&a.started));
    found
}

fn children(folder: &Path) -> Vec<PathBuf> {
    let mut items: Vec<PathBuf> = std::fs::read_dir(folder)
        .map(|items| items.flatten().map(|item| item.path()).collect())
        .unwrap_or_default();
    items.sort();
    items
}

pub(crate) fn rollouts(folder: &Path, files: &mut Vec<PathBuf>) {
    for item in children(folder) {
        if item.is_dir() {
            rollouts(&item, files);
        } else if item
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("rollout-"))
        {
            files.push(item);
        }
    }
}

/// The lines of a JSON Lines file, unpacked when it ends in `.zst`.
pub(crate) fn lines(file: &Path) -> Result<Box<dyn Iterator<Item = Value>>, String> {
    let opened = std::fs::File::open(file)
        .map_err(|error| format!("cannot open {}: {error}", file.display()))?;
    let reader: Box<dyn Read> = match file.extension().is_some_and(|extension| extension == "zst") {
        true => Box::new(
            ruzstd::decoding::StreamingDecoder::new(opened)
                .map_err(|error| format!("cannot unpack {}: {error}", file.display()))?,
        ),
        false => Box::new(opened),
    };
    Ok(Box::new(
        BufReader::new(reader)
            .lines()
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_str(&line).ok()),
    ))
}

fn cut(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(FIRST_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

fn claude_found(file: &Path) -> Option<Found> {
    let mut found = Found {
        harness: Harness::ClaudeCode,
        id: file.file_stem()?.to_string_lossy().into_owned(),
        file: file.to_path_buf(),
        folder: None,
        started: None,
        first: String::new(),
    };
    for line in lines(file).ok()? {
        if found.folder.is_none() {
            found.folder = line["cwd"].as_str().map(PathBuf::from);
        }
        if found.started.is_none() {
            found.started = line["timestamp"].as_str().map(str::to_string);
        }
        if line["type"] == "user" && !skipped_claude(&line) {
            if let Some(text) = claude_person_text(&line["message"]["content"]) {
                found.first = cut(&text);
                return Some(found);
            }
        }
    }
    None
}

/// Lines of Claude Code that are not part of the conversation itself.
fn skipped_claude(line: &Value) -> bool {
    line["isMeta"] == true || line["isSidechain"] == true || line["isCompactSummary"] == true
}

/// The person's own words in a user message of Claude Code; `None` for one
/// that only answers tool calls or holds only what the harness added.
fn claude_person_text(content: &Value) -> Option<String> {
    let texts: Vec<String> = match content {
        Value::String(text) => person_part(text).into_iter().collect(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .filter_map(person_part)
            .collect(),
        _ => Vec::new(),
    };
    (!texts.is_empty()).then(|| texts.join("\n"))
}

/// What the person wrote in one part of a user message: `None` for a part
/// the harness added (its notices, reminders, the project's instructions,
/// the environment, a command's output), each wrapped whole in a tag of its
/// own; of the IDE's context, only the request under it.
fn person_part(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.starts_with("# AGENTS.md instructions") {
        return None;
    }
    if trimmed.starts_with("# Context from my IDE setup:")
        || trimmed.starts_with("# Files mentioned by the user:")
    {
        let request = ["## My request for Codex:", "## My request:"]
            .iter()
            .find_map(|head| trimmed.split_once(head).map(|(_, request)| request.trim()))?;
        return (!request.is_empty()).then(|| request.to_string());
    }
    let mut rest = trimmed;
    loop {
        let tag = opening_tag(rest);
        // Text the person pasted is wrapped by the desktop app; it stays theirs.
        if tag.is_empty() || tag == "pasted_content" {
            break;
        }
        // A block the harness put before the person's words.
        if let Some(end) = rest.find(&format!("</{tag}>")) {
            rest = rest[end + tag.len() + 3..].trim_start();
            continue;
        }
        if rest.ends_with('>') {
            return None;
        }
        break;
    }
    if rest.is_empty() {
        return None;
    }
    Some(match rest.len() == trimmed.len() {
        true => text.to_string(),
        false => rest.to_string(),
    })
}

/// The name of the tag `text` starts with (`<name ...>` or `</name>`);
/// empty when it starts with none.
fn opening_tag(text: &str) -> &str {
    let Some(after) = text.strip_prefix('<') else {
        return "";
    };
    let after = after.strip_prefix('/').unwrap_or(after);
    let end = after
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(after.len());
    match after.starts_with(|c: char| c.is_ascii_alphabetic()) {
        true => &after[..end],
        false => "",
    }
}

fn codex_found(file: &Path) -> Option<Found> {
    let mut found = Found {
        harness: Harness::Codex,
        id: String::new(),
        file: file.to_path_buf(),
        folder: None,
        started: None,
        first: String::new(),
    };
    for line in lines(file).ok()? {
        let payload = &line["payload"];
        match line["type"].as_str() {
            Some("session_meta") => {
                found.id = payload["id"].as_str().unwrap_or_default().to_string();
                found.folder = payload["cwd"].as_str().map(PathBuf::from);
                found.started = payload["timestamp"]
                    .as_str()
                    .or(line["timestamp"].as_str())
                    .map(str::to_string);
            }
            Some("response_item") if payload["type"] == "message" && payload["role"] == "user" => {
                if let Some(text) = codex_person_text(payload) {
                    found.first = cut(&text);
                    break;
                }
            }
            _ => {}
        }
    }
    (!found.id.is_empty() && !found.first.is_empty()).then_some(found)
}

/// The person's own words in a user message of Codex, without what Codex
/// adds of its own (`person_part`).
fn codex_person_text(payload: &Value) -> Option<String> {
    let texts: Vec<String> = match &payload["content"] {
        Value::String(text) => person_part(text).into_iter().collect(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .filter_map(person_part)
            .collect(),
        _ => Vec::new(),
    };
    (!texts.is_empty()).then(|| texts.join("\n"))
}

fn codex_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The conversation as inocode's messages, and the model it last used.
pub fn read(found: &Found) -> Result<(Vec<Body>, Option<String>), String> {
    let mut built = Built::default();
    match found.harness {
        Harness::ClaudeCode => {
            for line in lines(&found.file)? {
                built.claude_line(&line);
            }
        }
        Harness::Codex => {
            for line in lines(&found.file)? {
                built.codex_line(&line);
            }
        }
    }
    Ok(built.finish())
}

/// The messages made so far.
#[derive(Default)]
struct Built {
    bodies: Vec<Body>,
    model: Option<String>,
    format: Option<ProviderKind>,
    /// The id of the Claude Code answer the last message continues.
    answer: Option<String>,
    /// Calls written as text, by id: the message holding them and the
    /// tool's name, for their results to join.
    as_text: HashMap<String, (usize, String)>,
    /// Calls made as inocode's, by id: the tool's name there.
    as_calls: HashMap<String, String>,
}

impl Built {
    fn origin(&self) -> Origin {
        Origin {
            format: self.format.unwrap_or(ProviderKind::Anthropic),
            model: self.model.clone().unwrap_or_default(),
        }
    }

    /// The answer being written: the last message when it is an answer
    /// that `continues`, else a new one.
    fn answer_open(&mut self, continues: bool) -> usize {
        let open = continues && matches!(self.bodies.last(), Some(Body::Assistant { .. }));
        if !open {
            self.bodies.push(Body::Assistant {
                origin: self.origin(),
                stop: StopReason::Completed,
                parts: Vec::new(),
            });
        }
        self.bodies.len() - 1
    }

    fn push_part(&mut self, index: usize, part: AssistantPart) {
        if let Body::Assistant { parts, .. } = &mut self.bodies[index] {
            parts.push(part);
        }
    }

    /// A call of `name` with `arguments` in the answer at `index`: as
    /// inocode's call when it has the tool, else as text.
    fn call(&mut self, index: usize, call_id: &str, name: &str, arguments: &Value) {
        match compatible(name, arguments) {
            Some((tool, arguments)) => {
                self.as_calls.insert(call_id.to_string(), tool.to_string());
                self.push_part(
                    index,
                    AssistantPart::ToolCall {
                        call_id: call_id.to_string(),
                        name: tool.to_string(),
                        arguments: arguments.to_string(),
                        replay: None,
                    },
                );
            }
            None => {
                let shown = match arguments {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                self.as_text
                    .insert(call_id.to_string(), (index, name.to_string()));
                self.push_part(
                    index,
                    AssistantPart::Text {
                        text: format!("(Called {name} with {shown})"),
                    },
                );
            }
        }
    }

    fn result(&mut self, call_id: &str, content: String, is_error: bool) {
        if let Some(name) = self.as_calls.get(call_id).cloned() {
            self.bodies.push(Body::ToolResult {
                call_id: call_id.to_string(),
                name,
                content,
                is_error,
                images: Vec::new(),
            });
        } else if let Some((index, name)) = self.as_text.get(call_id).cloned() {
            let failed = if is_error { "failed" } else { "result" };
            self.push_part(
                index,
                AssistantPart::Text {
                    text: format!("(The {failed} of {name}: {content})"),
                },
            );
        }
    }

    fn person(&mut self, text: String) {
        self.answer = None;
        self.bodies.push(Body::User {
            from: Speaker::Person,
            parts: vec![text],
            images: Vec::new(),
        });
    }

    fn claude_line(&mut self, line: &Value) {
        if skipped_claude(line) {
            return;
        }
        let message = &line["message"];
        match line["type"].as_str() {
            Some("user") => {
                let content = &message["content"];
                if let Some(blocks) = content.as_array() {
                    for block in blocks.iter().filter(|block| block["type"] == "tool_result") {
                        let text = match &block["content"] {
                            Value::String(text) => text.clone(),
                            other => codex_text(other),
                        };
                        self.result(
                            block["tool_use_id"].as_str().unwrap_or_default(),
                            text,
                            block["is_error"] == true,
                        );
                    }
                }
                if let Some(text) = claude_person_text(content) {
                    self.person(text);
                }
            }
            Some("assistant") => {
                self.format = Some(ProviderKind::Anthropic);
                if let Some(model) = message["model"].as_str() {
                    self.model = Some(model.to_string());
                }
                let id = message["id"].as_str().map(str::to_string);
                let continues = id.is_some() && id == self.answer;
                self.answer = id;
                let index = self.answer_open(continues);
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") => {
                            let text = block["text"].as_str().unwrap_or_default().to_string();
                            self.push_part(index, AssistantPart::Text { text });
                        }
                        Some("tool_use") => self.call(
                            index,
                            block["id"].as_str().unwrap_or_default(),
                            block["name"].as_str().unwrap_or_default(),
                            &block["input"],
                        ),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn codex_line(&mut self, line: &Value) {
        let payload = &line["payload"];
        match line["type"].as_str() {
            Some("turn_context") => {
                if let Some(model) = payload["model"].as_str() {
                    self.model = Some(model.to_string());
                }
            }
            Some("response_item") => {
                self.format = Some(ProviderKind::Responses);
                match payload["type"].as_str() {
                    Some("message") if payload["role"] == "user" => {
                        if let Some(text) = codex_person_text(payload) {
                            self.person(text);
                        }
                    }
                    Some("message") if payload["role"] == "assistant" => {
                        let index = self.answer_open(true);
                        let text = codex_text(&payload["content"]);
                        if !text.is_empty() {
                            self.push_part(index, AssistantPart::Text { text });
                        }
                    }
                    Some("function_call") => {
                        let index = self.answer_open(true);
                        let arguments = payload["arguments"]
                            .as_str()
                            .and_then(|text| serde_json::from_str(text).ok())
                            .unwrap_or_else(|| payload["arguments"].clone());
                        self.call(
                            index,
                            payload["call_id"].as_str().unwrap_or_default(),
                            payload["name"].as_str().unwrap_or_default(),
                            &arguments,
                        );
                    }
                    Some("custom_tool_call") => {
                        let index = self.answer_open(true);
                        self.call(
                            index,
                            payload["call_id"].as_str().unwrap_or_default(),
                            payload["name"].as_str().unwrap_or_default(),
                            &payload["input"],
                        );
                    }
                    Some("function_call_output" | "custom_tool_call_output") => {
                        let output = match &payload["output"] {
                            Value::String(text) => serde_json::from_str::<Value>(text)
                                .ok()
                                .and_then(|value| value["output"].as_str().map(str::to_string))
                                .unwrap_or_else(|| text.clone()),
                            other => codex_text(other),
                        };
                        self.result(
                            payload["call_id"].as_str().unwrap_or_default(),
                            output,
                            false,
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The messages, every inocode call answered right after its answer
    /// (one without a result says so), and empty answers left out.
    fn finish(self) -> (Vec<Body>, Option<String>) {
        let mut bodies = Vec::new();
        let mut open: Vec<(String, String)> = Vec::new();
        let close = |open: &mut Vec<(String, String)>, bodies: &mut Vec<Body>| {
            for (call_id, name) in open.drain(..) {
                bodies.push(Body::ToolResult {
                    call_id,
                    name,
                    content: "(No result of this call was recorded.)".to_string(),
                    is_error: true,
                    images: Vec::new(),
                });
            }
        };
        for body in self.bodies {
            match body {
                Body::Assistant { origin, parts, .. } => {
                    close(&mut open, &mut bodies);
                    if parts.is_empty() {
                        continue;
                    }
                    open = parts
                        .iter()
                        .filter_map(|part| match part {
                            AssistantPart::ToolCall { call_id, name, .. } => {
                                Some((call_id.clone(), name.clone()))
                            }
                            _ => None,
                        })
                        .collect();
                    let stop = match open.is_empty() {
                        true => StopReason::Completed,
                        false => StopReason::ToolUse,
                    };
                    bodies.push(Body::Assistant {
                        origin,
                        stop,
                        parts,
                    });
                }
                Body::ToolResult { ref call_id, .. } => {
                    if let Some(at) = open.iter().position(|(open_id, _)| open_id == call_id) {
                        open.remove(at);
                        bodies.push(body);
                    }
                }
                body => {
                    close(&mut open, &mut bodies);
                    bodies.push(body);
                }
            }
        }
        close(&mut open, &mut bodies);
        (bodies, self.model)
    }
}

/// Makes a thread of `found` in `store`, in the project of the folder it
/// worked in when that folder is still there, titled with the person's
/// first message.
pub async fn import(
    store: &crate::store::Store,
    found: &Found,
) -> Result<crate::store::SessionId, crate::ErrorInfo> {
    let read_from = found.clone();
    let (bodies, _) = tokio::task::spawn_blocking(move || read(&read_from))
        .await
        .map_err(|error| crate::ErrorInfo::new("internal", error.to_string()))?
        .map_err(|error| crate::ErrorInfo::new("import_failed", error))?;
    let project = match found.folder.as_deref().filter(|folder| folder.is_dir()) {
        Some(folder) => Some(store.project(&folder.to_string_lossy()).await?),
        None => None,
    };
    store
        .import_thread(found.harness.id(), &found.id, project, &found.first, bodies)
        .await
}

/// A listed conversation as the protocol gives it, with the thread made of
/// it when it was imported.
pub fn listed(found: &Found, thread: Option<crate::store::SessionId>) -> Value {
    json!({
        "harness": found.harness.id(),
        "id": found.id,
        "folder": found.folder.as_ref().map(|folder| folder.to_string_lossy()),
        "started": found.started,
        "first": found.first,
        "size_bytes": std::fs::metadata(&found.file).map(|meta| meta.len()).unwrap_or(0),
        "imported": thread.is_some(),
        "thread_id": thread.map(|thread| thread.0),
    })
}

impl crate::Core {
    /// `import/history/list`: the conversations of Claude Code and Codex,
    /// newest first, with whether each was imported.
    pub async fn history_list(&self) -> Result<Value, crate::ErrorInfo> {
        let store = self.store()?;
        let home = crate::plugins::home()
            .ok_or_else(|| crate::ErrorInfo::new("import_failed", "no home folder"))?;
        let imported: HashMap<(String, String), crate::store::SessionId> = store
            .imported_threads()
            .await?
            .into_iter()
            .map(|(thread, key)| (key, thread))
            .collect();
        let found = tokio::task::spawn_blocking(move || list(&home))
            .await
            .map_err(|error| crate::ErrorInfo::new("internal", error.to_string()))?;
        let conversations: Vec<Value> = found
            .iter()
            .map(|found| {
                let key = (found.harness.id().to_string(), found.id.clone());
                listed(found, imported.get(&key).copied())
            })
            .collect();
        Ok(json!({ "conversations": conversations }))
    }

    /// `import/history {conversations: [{harness, id}]}`: a thread of each
    /// one not imported before; for each, its thread or why it has none.
    pub async fn import_history(
        &self,
        wanted: &[(String, String)],
    ) -> Result<Value, crate::ErrorInfo> {
        let store = self.store()?;
        let home = crate::plugins::home()
            .ok_or_else(|| crate::ErrorInfo::new("import_failed", "no home folder"))?;
        let imported = store.imported().await?;
        let found = tokio::task::spawn_blocking(move || list(&home))
            .await
            .map_err(|error| crate::ErrorInfo::new("internal", error.to_string()))?;
        let mut results = Vec::new();
        for (harness, id) in wanted {
            let result = match found
                .iter()
                .find(|found| found.harness.id() == harness && found.id == *id)
            {
                None => json!({ "harness": harness, "id": id, "error": "not found" }),
                Some(_) if imported.contains(&(harness.clone(), id.clone())) => {
                    json!({ "harness": harness, "id": id, "error": "imported before" })
                }
                Some(found) => match import(store, found).await {
                    Ok(thread) => json!({ "harness": harness, "id": id, "thread_id": thread.0 }),
                    Err(error) => json!({ "harness": harness, "id": id, "error": error.message }),
                },
            };
            results.push(result);
        }
        Ok(json!({ "conversations": results }))
    }
}

/// inocode's tool for a call of `name` with `arguments` in Claude Code or
/// Codex, with the arguments in its form; `None` when it has none.
fn compatible(name: &str, arguments: &Value) -> Option<(&'static str, Value)> {
    let text = |key: &str| {
        arguments
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let mut mapped = serde_json::Map::new();
    let tool = match name {
        "Bash" | "exec_command" | "shell_command" => {
            let command = text("command").or_else(|| text("cmd"))?;
            mapped.insert("command".into(), json!(command));
            crate::shell::SHELL
        }
        "shell" => {
            let command = match &arguments["command"] {
                Value::String(command) => command.clone(),
                Value::Array(words) => {
                    let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
                    match words.as_slice() {
                        [shell, flag, script]
                            if ["bash", "sh", "zsh", "pwsh", "powershell"]
                                .iter()
                                .any(|name| shell.ends_with(name))
                                && ["-lc", "-c", "-Command"].contains(flag) =>
                        {
                            script.to_string()
                        }
                        words => words.join(" "),
                    }
                }
                _ => return None,
            };
            mapped.insert("command".into(), json!(command));
            crate::shell::SHELL
        }
        "Read" => {
            mapped.insert("path".into(), json!(text("file_path")?));
            if let Some(from) = arguments.get("offset").and_then(Value::as_u64) {
                mapped.insert("from".into(), json!(from));
            }
            if let Some(lines) = arguments.get("limit").and_then(Value::as_u64) {
                mapped.insert("lines".into(), json!(lines));
            }
            crate::read::READ
        }
        "Write" => {
            mapped.insert("path".into(), json!(text("file_path")?));
            mapped.insert("content".into(), json!(text("content")?));
            crate::edit::WRITE
        }
        "Edit" => {
            mapped.insert("path".into(), json!(text("file_path")?));
            mapped.insert("old".into(), json!(text("old_string")?));
            mapped.insert("new".into(), json!(text("new_string")?));
            if arguments["replace_all"] == true {
                mapped.insert("all".into(), json!(true));
            }
            crate::edit::EDIT
        }
        "MultiEdit" => {
            let path = text("file_path")?;
            let edits: Option<Vec<Value>> = arguments["edits"]
                .as_array()?
                .iter()
                .map(|edit| {
                    Some(json!({
                        "path": path,
                        "old": edit["old_string"].as_str()?,
                        "new": edit["new_string"].as_str()?,
                        "all": edit["replace_all"] == true,
                    }))
                })
                .collect();
            mapped.insert("edits".into(), json!(edits?));
            crate::edit::EDITS
        }
        "Grep" => {
            mapped.insert("pattern".into(), json!(text("pattern")?));
            mapped.insert("regex".into(), json!(true));
            if let Some(path) = text("path") {
                mapped.insert("path".into(), json!(path));
            }
            if let Some(files) = text("glob") {
                mapped.insert("files".into(), json!(files));
            }
            if arguments["-i"] == true {
                mapped.insert("ignore_case".into(), json!(true));
            }
            crate::find::FIND
        }
        "WebFetch" => {
            mapped.insert("url".into(), json!(text("url")?));
            crate::fetch::FETCH
        }
        "WebSearch" => {
            mapped.insert("query".into(), json!(text("query")?));
            crate::web_search::SEARCH
        }
        _ => return None,
    };
    Some((tool, Value::Object(mapped)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_lines(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).expect("folder");
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(path, text).expect("write");
    }

    fn names(bodies: &[Body]) -> Vec<String> {
        bodies
            .iter()
            .map(|body| match body {
                Body::User { parts, .. } => format!("person: {}", parts.join(" ")),
                Body::Assistant { parts, stop, .. } => format!(
                    "answer {stop:?}: {}",
                    parts
                        .iter()
                        .map(|part| match part {
                            AssistantPart::Text { text } => text.clone(),
                            AssistantPart::ToolCall {
                                name, arguments, ..
                            } => format!("call {name} {arguments}"),
                            AssistantPart::Reasoning { .. } => "thinking".to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join(" | ")
                ),
                Body::ToolResult { name, content, .. } => format!("result {name}: {content}"),
            })
            .collect()
    }

    #[test]
    fn a_claude_code_conversation_becomes_inocodes_messages() {
        let home = crate::test_output::tempdir().expect("home");
        let file = home.path().join(".claude/projects/D--work/abc.jsonl");
        let answer = |id: &str, content: Value| {
            json!({"type": "assistant", "cwd": "D:/work", "timestamp": "2026-11-01T00:00:01Z",
                   "message": {"id": id, "model": "claude-x", "role": "assistant", "content": content}})
        };
        write_lines(
            &file,
            &[
                json!({"type": "user", "isMeta": true, "cwd": "D:/work", "timestamp": "2026-11-01T00:00:00Z",
                       "message": {"role": "user", "content": "<local-command-caveat>"}}),
                json!({"type": "user", "cwd": "D:/work", "message": {"role": "user", "content": "fix the build"}}),
                answer(
                    "m1",
                    json!([{"type": "thinking", "thinking": "hm", "signature": "s"}]),
                ),
                answer("m1", json!([{"type": "text", "text": "Looking."}])),
                answer(
                    "m1",
                    json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo build"}}]),
                ),
                answer(
                    "m1",
                    json!([{"type": "tool_use", "id": "t2", "name": "TodoWrite", "input": {"todos": []}}]),
                ),
                json!({"type": "user", "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "ok", "is_error": false},
                    {"type": "tool_result", "tool_use_id": "t2", "content": [{"type": "text", "text": "saved"}]}
                ]}}),
                json!({"type": "assistant", "isSidechain": true, "message": {"id": "s", "content": [{"type": "text", "text": "aside"}]}}),
                answer(
                    "m2",
                    json!([{"type": "tool_use", "id": "t3", "name": "Read", "input": {"file_path": "a.rs", "offset": 3}}]),
                ),
                json!({"type": "user", "message": {"role": "user", "content": "thanks"}}),
            ],
        );
        let found = list(home.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].harness, Harness::ClaudeCode);
        assert_eq!(found[0].id, "abc");
        assert_eq!(found[0].folder.as_deref(), Some(Path::new("D:/work")));
        assert_eq!(found[0].first, "fix the build");
        let (bodies, model) = read(&found[0]).expect("read");
        assert_eq!(model.as_deref(), Some("claude-x"));
        assert_eq!(
            names(&bodies),
            [
                "person: fix the build",
                "answer ToolUse: Looking. | call shell {\"command\":\"cargo build\"} | (Called TodoWrite with {\"todos\":[]}) | (The result of TodoWrite: saved)",
                "result shell: ok",
                "answer ToolUse: call read {\"path\":\"a.rs\",\"from\":3}",
                "result read: (No result of this call was recorded.)",
                "person: thanks",
            ]
        );
        let conversation = crate::conversation::Conversation {
            system: None,
            messages: bodies
                .into_iter()
                .enumerate()
                .map(|(id, body)| crate::conversation::Message {
                    id: id.to_string(),
                    body,
                })
                .collect(),
        };
        crate::conversation::to_anthropic(&conversation, "claude-x").expect("sendable");
        crate::conversation::to_responses(&conversation, "gpt-x").expect("sendable");
    }

    #[test]
    fn a_codex_conversation_unpacked_becomes_inocodes_messages() {
        let home = crate::test_output::tempdir().expect("home");
        let lines = [
            json!({"type": "session_meta", "timestamp": "2026-11-02T00:00:00Z",
                   "payload": {"id": "c-1", "cwd": "/work", "timestamp": "2026-11-02T00:00:00Z"}}),
            json!({"type": "turn_context", "payload": {"model": "gpt-x"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "developer",
                   "content": [{"type": "input_text", "text": "You are Codex"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": "list the files"}]}}),
            json!({"type": "response_item", "payload": {"type": "reasoning", "encrypted_content": "e"}}),
            json!({"type": "response_item", "payload": {"type": "function_call", "name": "shell",
                   "arguments": "{\"command\":[\"bash\",\"-lc\",\"ls -a\"]}", "call_id": "f1"}}),
            json!({"type": "response_item", "payload": {"type": "function_call_output", "call_id": "f1",
                   "output": "{\"output\":\"a\\nb\",\"metadata\":{}}"}}),
            json!({"type": "response_item", "payload": {"type": "custom_tool_call", "name": "apply_patch",
                   "input": "*** Begin Patch", "call_id": "p1"}}),
            json!({"type": "response_item", "payload": {"type": "custom_tool_call_output", "call_id": "p1",
                   "output": [{"type": "input_text", "text": "Done"}]}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
                   "content": [{"type": "output_text", "text": "Two files."}]}}),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        let file = home
            .path()
            .join(".codex/sessions/2026/11/02/rollout-2026-11-02-c-1.jsonl.zst");
        std::fs::create_dir_all(file.parent().unwrap()).expect("folder");
        std::fs::write(
            &file,
            ruzstd::encoding::compress_to_vec(
                text.as_bytes(),
                ruzstd::encoding::CompressionLevel::Fastest,
            ),
        )
        .expect("write");
        let found = list(home.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "c-1");
        assert_eq!(found[0].first, "list the files");
        let (bodies, model) = read(&found[0]).expect("read");
        assert_eq!(model.as_deref(), Some("gpt-x"));
        assert_eq!(
            names(&bodies),
            [
                "person: list the files",
                "answer ToolUse: call shell {\"command\":\"ls -a\"}",
                "result shell: a\nb",
                "answer Completed: (Called apply_patch with *** Begin Patch) | (The result of apply_patch: Done) | Two files.",
            ]
        );
    }

    #[test]
    fn what_the_harness_adds_to_a_user_message_is_not_the_persons_words() {
        assert_eq!(
            person_part("Fix the test"),
            Some("Fix the test".to_string())
        );
        for added in [
            "<task-notification>\n<task-id>b1</task-id>\n</task-notification>",
            "<system-reminder>Note</system-reminder>",
            "<environment_context><cwd>D:/x</cwd></environment_context>",
            "<turn_aborted>The user interrupted.</turn_aborted>",
            "<command-name>/clear</command-name>\n<command-args></command-args>",
            "<image name=[Image #1] path=a.png>",
            "</image>",
            "# AGENTS.md instructions for D:/x\n\nBe brief.",
            "# Files mentioned by the user:\n\n## a.rs: D:/a.rs",
        ] {
            assert_eq!(person_part(added), None, "{added}");
        }
        assert_eq!(
            person_part("# Context from my IDE setup:\n\n## Open tabs:\n- a.rs\n\n## My request for Codex:\nRename it\n"),
            Some("Rename it".to_string())
        );
        assert_eq!(
            person_part("<system-reminder>Linked</system-reminder>\n\nShip it"),
            Some("Ship it".to_string())
        );
        // Words the person wrote around a tag, and what they pasted, stay theirs.
        assert!(person_part("Use <b> here").is_some());
        assert!(person_part("<pasted_content id=\"1\">log</pasted_content>").is_some());
        let codex = json!({"content": [
            {"type": "input_text", "text": "<environment_context>x</environment_context>"},
            {"type": "input_text", "text": "Add a test"},
        ]});
        assert_eq!(codex_person_text(&codex), Some("Add a test".to_string()));
        let claude = json!([
            {"type": "text", "text": "Add a test"},
            {"type": "text", "text": "<system-reminder>x</system-reminder>"},
        ]);
        assert_eq!(claude_person_text(&claude), Some("Add a test".to_string()));
        assert_eq!(
            claude_person_text(&json!("<task-notification>x</task-notification>")),
            None
        );
    }

    /// Reads every conversation of Claude Code and Codex in this machine's
    /// home folder and checks that each is read whole: every call becomes a
    /// call or its text, no message of the person is one the harness added.
    /// Prints only counts. Run with `--ignored`.
    #[test]
    #[ignore]
    fn the_conversations_on_this_machine_are_read_whole() {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .expect("home");
        let found = list(&home);
        let (mut failed, mut calls_raw, mut calls_read, mut people, mut answers) = (0, 0, 0, 0, 0);
        for conversation in &found {
            let raw: usize = lines(&conversation.file)
                .expect("lines")
                .map(|line| match conversation.harness {
                    Harness::ClaudeCode
                        if !skipped_claude(&line) && line["type"] == "assistant" =>
                    {
                        line["message"]["content"].as_array().map_or(0, |blocks| {
                            blocks.iter().filter(|b| b["type"] == "tool_use").count()
                        })
                    }
                    Harness::Codex
                        if line["type"] == "response_item"
                            && matches!(
                                line["payload"]["type"].as_str(),
                                Some("function_call" | "custom_tool_call")
                            ) =>
                    {
                        1
                    }
                    _ => 0,
                })
                .sum();
            let Ok((bodies, _)) = read(conversation) else {
                failed += 1;
                continue;
            };
            let mut read_calls = 0;
            for body in &bodies {
                match body {
                    Body::User { parts, .. } => {
                        people += 1;
                        for part in parts {
                            assert!(
                                person_part(part).is_some(),
                                "a harness message read as the person's"
                            );
                        }
                    }
                    Body::Assistant { parts, .. } => {
                        answers += 1;
                        read_calls += parts
                            .iter()
                            .map(|part| match part {
                                AssistantPart::ToolCall { .. } => 1,
                                AssistantPart::Text { text } => {
                                    usize::from(text.starts_with("(Called "))
                                }
                                _ => 0,
                            })
                            .sum::<usize>();
                    }
                    Body::ToolResult { .. } => {}
                }
            }
            calls_raw += raw;
            calls_read += read_calls;
        }
        println!(
            "conversations {}, not read {failed}, person messages {people}, answers {answers}, calls in the files {calls_raw}, calls read {calls_read}",
            found.len()
        );
        assert_eq!(failed, 0);
        assert_eq!(calls_read, calls_raw);
    }
}
