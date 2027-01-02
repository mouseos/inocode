//! The turn loop the server runs for a thread: request, record, run the
//! tool calls, and decide whether to go on. Design and sources:
//! docs/evidence/turn-protocol.md and docs/evidence/agent-tools.md.

use std::collections::{HashMap, HashSet};
use std::future::pending;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::agent_tools::{self, Answer};
use crate::compaction;
use crate::conversation::{
    AssistantPart, Body, Conversation, Message, Speaker, StopReason, ToolSpec,
};
use crate::instructions::{CONDUCT, KEEPING};
use crate::operations::{By, Decided};
use crate::rules::{Actor, Decision};
use crate::shell;
use crate::store::{NoteId, ProjectId, SessionId, Store};
use crate::{ErrorInfo, Llm, TokenUsage};

/// The project rules file read from the project's directory.
const RULES_FILE: &str = "AGENTS.md";
/// Bytes of it given to the model (Codex `DEFAULT_PROJECT_DOC_MAX_BYTES`).
const RULES_MAX_BYTES: usize = 32 * 1024;
/// Identical failures of one call after which its result carries a warning.
pub(crate) const REPEAT_WARNING: u32 = 3;
/// Characters of a must rule's own words given with a call it blocked.
const BLOCKED_WORDS_CHARS: usize = 400;
/// Answers cut at the output limit in a row that are each followed by a
/// request to go on; the next cut ends the turn (Claude Code's count,
/// docs/evidence/output-limit.md).
const RESUMES: u32 = 3;
/// Speaker kind of that request.
const RESUME_KIND: &str = "resume";
const RESUME: &str = "Your previous reply was cut off at the output limit. Continue exactly \
where it stopped, without apologizing, repeating or summarizing what you already wrote. If \
what remains is long, split it into smaller pieces.";

/// What a running turn reports, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnEvent {
    /// Answer text as the model streams it.
    Delta(String),
    /// The model's thinking as the provider streams it; the finished
    /// thinking is in the stored message.
    Thinking(String),
    /// A piece of the model's thinking translated into the person's
    /// language, when that is turned on; shown only, never stored.
    ThinkingTranslation(crate::translate::Translated),
    /// A message now stored in the thread.
    Message { seq: i64, message: Message },
    /// A question for the person, answered with `turn/answer` while the
    /// call waits: an MCP server's, or whether a call may run (`mode`
    /// `approval`).
    Elicitation(serde_json::Value),
    /// The question of an `Elicitation` with this id is settled: answered,
    /// or no longer waited for.
    Answered(u64),
    /// How far an MCP tool call has come, as its server reports it.
    McpProgress(serde_json::Value),
    /// A log message an MCP server sent during a call.
    McpLog(serde_json::Value),
    /// What is left of the task by the estimate, at the start and after
    /// each model request (docs/evidence/effort-estimates.md).
    Estimate(crate::estimate::Estimate),
    /// One model request of the turn ended: what it used and how fast, the
    /// turn's totals so far, and how full the context is.
    Usage(UsageReport),
    /// The person's command started as job `u64`; its output can be
    /// watched with the thread's jobs while the turn waits for it.
    ShellStarted(u64),
    /// A step of a helper that answers a call of the turn: `explore`, a
    /// review, a goal check (docs/evidence/helper-steps.md).
    Helper(HelperStep),
    /// The call `call_id` handed its task to a member, whose turn runs in
    /// thread `thread_id`: the member's events reach that thread's
    /// subscribers.
    Delegated {
        call_id: String,
        thread_id: SessionId,
        member: String,
    },
    /// The thread's older part is being replaced by a summary.
    CompactionStarted,
    /// The compaction ended: `seq` is the summary's position when one was
    /// stored (docs/evidence/compaction-controls.md).
    CompactionEnded { seq: Option<i64> },
    /// What a hook says to the person, or why it failed
    /// (docs/evidence/hooks.md).
    Hook { event: String, text: String },
    /// The thread's new title.
    Title(String),
    /// A title the model proposes for the thread; the title is unchanged.
    TitleProposed(String),
    /// What changed in the project's files since the copy taken before the
    /// turn, as `{seq, files, text, truncated}`
    /// (docs/evidence/turn-diff.md).
    Diff(serde_json::Value),
    /// Plan mode of the thread is now on or off
    /// (docs/evidence/plan-mode.md).
    PlanMode(bool),
    /// The model refused the turn: who refused, who answers it and whether
    /// the thread stays on that model (docs/evidence/refusal-fallback.md).
    Refused(serde_json::Value),
    /// A combo's model could not answer and the turn goes on with its next
    /// one: `{combo, from, to, error}`, each model as `{provider, model}`
    /// (docs/evidence/model-combos.md).
    Moved(serde_json::Value),
    /// Files of the project that went missing during the turn and are kept:
    /// `{seq, count, bytes, files}` (docs/evidence/gone-files.md).
    Gone(serde_json::Value),
    /// What was done was compared with the person's request: `{state,
    /// differences}` with `state` `redo` (the turn goes on to correct them)
    /// or `left` (they are still there), or `{state: failed, error}`
    /// (docs/evidence/request-check.md).
    RequestCheck(serde_json::Value),
    /// The reviewer refused a call: `{threadId, reviewId, review: {status,
    /// rationale}, action: {tool, arguments}}`; the person may allow it
    /// after all by its `reviewId` (docs/evidence/gui-thread-features.md).
    ReviewDenied(serde_json::Value),
}

/// Why a turn ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ending {
    /// The model ended its answer and no input is waiting.
    Completed,
    /// The provider cut the answer at its output limit.
    Length,
    Interrupted,
    Failed(ErrorInfo),
}

impl Ending {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Length => "length",
            Self::Interrupted => "interrupted",
            Self::Failed(_) => "failed",
        }
    }
}

/// The tokens of every request of a turn, added up, and the requests as
/// they are logged.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct TurnUsage {
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    #[serde(skip)]
    pub records: Vec<crate::RequestRecord>,
}

/// What [`TurnEvent::Helper`] tells.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HelperStep {
    /// The call of the turn the helper answers.
    pub call_id: Option<String>,
    /// What the helper's requests are logged as: `explore`, `review`, …
    pub helper: &'static str,
    /// `{kind: "started", question}`, `{kind: "text", text}`,
    /// `{kind: "call", call_id, name, arguments}`,
    /// `{kind: "result", call_id, content, is_error}` or
    /// `{kind: "ended", answer}` / `{kind: "ended", error}`.
    pub step: serde_json::Value,
}

/// What [`TurnEvent::Usage`] tells about a request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageReport {
    pub purpose: &'static str,
    pub provider: String,
    pub model: String,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached: Option<u64>,
    pub first_output_ms: Option<u64>,
    pub duration_ms: u64,
    /// Output tokens per second over the whole request: the tokens count
    /// thinking the provider may not show, so the wait for the first text
    /// is part of the time they took.
    pub output_per_second: Option<f64>,
    pub outcome: &'static str,
    /// The turn's requests and tokens so far, this one included.
    pub total: UsageTotal,
    /// The input of the latest request of the turn's own model, which is
    /// what the conversation fills of its context.
    pub context_used: Option<u64>,
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageTotal {
    pub requests: u64,
    pub input: u64,
    pub output: u64,
    pub cached: u64,
}

impl UsageReport {
    fn new(
        record: &crate::RequestRecord,
        total: &TurnUsage,
        context_used: Option<u64>,
        context_window: Option<u64>,
    ) -> Self {
        let output = record.usage.map(|usage| usage.output);
        Self {
            purpose: record.purpose,
            provider: record.provider.clone(),
            model: record.model.clone(),
            input: record.usage.map(|usage| usage.input),
            output,
            cached: record.usage.map(|usage| usage.cached),
            first_output_ms: record.first_output_ms,
            duration_ms: record.duration_ms,
            output_per_second: output
                .filter(|_| record.duration_ms > 0)
                .map(|output| output as f64 * 1000.0 / record.duration_ms as f64),
            outcome: record.outcome,
            total: UsageTotal {
                requests: total.requests,
                input: total.input,
                output: total.output,
                cached: total.cached,
            },
            context_used,
            context_window,
        }
    }
}

impl TurnUsage {
    /// Adds a streamed request, and logs it as made for `purpose`.
    pub(crate) fn add_stream(&mut self, stream: &crate::ChatStream, purpose: &'static str) {
        self.add(stream.usage());
        self.records.push(stream.record(purpose));
    }

    /// Adds the requests and tokens of `other`, not its records.
    fn add_totals(&mut self, other: &TurnUsage) {
        self.requests += other.requests;
        self.input += other.input;
        self.output += other.output;
        self.cached += other.cached;
    }

    pub(crate) fn add(&mut self, usage: Option<TokenUsage>) {
        self.requests += 1;
        if let Some(usage) = usage {
            self.input += usage.input;
            self.output += usage.output;
            self.cached += usage.cached;
        }
    }
}

/// How much a turn may do without the person. Design:
/// docs/evidence/approval-modes.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Every change waits for the person.
    Ask,
    /// Commands run in the sandbox; the model asks when it needs more.
    #[default]
    OnRequest,
    /// Commands run in the sandbox; a reviewer decides in the person's place.
    Auto,
    /// No sandbox and no approvals.
    Full,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "ask" => Some(Self::Ask),
            "on-request" => Some(Self::OnRequest),
            "auto" => Some(Self::Auto),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::OnRequest => "on-request",
            Self::Auto => "auto",
            Self::Full => "full",
        }
    }
}

/// What the person allowed for one turn: its mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approvals {
    pub mode: Mode,
}

/// How far the person's approval of a call reaches: this call only, or
/// from now on every call with the same tool and arguments in the thread,
/// or in every thread of its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Once,
    Thread,
    Project,
}

impl Scope {
    /// The scope of an accepted approval prompt's `content`; `once` when
    /// it names none.
    pub(crate) fn of(content: Option<&serde_json::Value>) -> Option<Self> {
        match content.and_then(|content| content.get("scope")) {
            None | Some(serde_json::Value::Null) => Some(Self::Once),
            Some(scope) => match scope.as_str()? {
                "once" => Some(Self::Once),
                "thread" => Some(Self::Thread),
                "project" => Some(Self::Project),
                _ => None,
            },
        }
    }
}

/// The `mode` of the elicitation that asks the person to approve a call.
pub(crate) const APPROVAL_MODE: &str = "approval";

/// Refusals of the reviewer in a row, and in a turn, after which calls go
/// to the person instead (the counts of Claude Code and DeepAI Code).
const DENIALS_IN_A_ROW: u32 = 3;
const DENIALS_PER_TURN: u32 = 20;

/// How the person answered a question put to them during the turn.
enum Heard {
    /// The question could not be shown: nobody receives the turn's events.
    Nobody,
    /// The turn was stopped before an answer came.
    Stopped,
    Answer(serde_json::Value),
}

/// Characters of a stopped call's target the guard notice shows.
const GUARDED_TARGET_CHARS: usize = 200;

/// What a call a rule stopped was aimed at, for the person: its command,
/// path or URL when it names one, else its arguments.
pub(crate) fn guarded_target(arguments: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let named = ["command", "cmd", "path", "file_path", "url"]
        .iter()
        .find_map(|field| match &parsed[*field] {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(words) => Some(
                words
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            _ => None,
        });
    named
        .unwrap_or_else(|| arguments.to_string())
        .chars()
        .take(GUARDED_TARGET_CHARS)
        .collect()
}

fn effects(name: &str, arguments: &str) -> Effects {
    let reads = name == shell::SHELL
        && shell::shell_arguments(arguments).is_some_and(|c| shell::reads_only(&c.command));
    // What an MCP tool does is not known here (its annotations are
    // untrusted), so a call to one is treated as a change.
    let mcp = name.starts_with(crate::mcp::PREFIX);
    let types = name == shell::JOB && shell::job_types(arguments);
    let elsewhere = matches!(name, crate::machines::RUN | crate::machines::TASK);
    let acts = crate::phone::acts(name, arguments);
    Effects {
        reads,
        mcp,
        types,
        elsewhere,
        acts,
        changes: matches!(
            name,
            crate::edit::EDIT | crate::edit::EDITS | crate::edit::WRITE
        ) || (name == shell::SHELL && !reads)
            || mcp
            || types
            || elsewhere
            || acts
            || crate::schedule::changes(name, arguments),
        sends: matches!(
            name,
            crate::fetch::FETCH | crate::web_search::SEARCH | crate::transcribe::TRANSCRIBE
        ),
    }
}

/// Whether plan mode refuses the call: it changes files, installs, hands
/// work on, or captures pictures or sound.
fn plan_refuses(name: &str, arguments: &str) -> bool {
    matches!(
        name,
        crate::edit::EDIT
            | crate::edit::EDITS
            | crate::edit::WRITE
            | crate::plugins::INSTALL
            | crate::company::DELEGATE
            | crate::machines::TASK
            | crate::phone::SCREEN
            | crate::phone::PC_SCREEN
    ) || (name == crate::camera::CAMERA && crate::camera::takes_pictures(arguments))
        || (name == crate::audio::AUDIO && crate::audio::records(arguments))
}

/// Whether the call waits for the person in plan mode, whatever the
/// approval mode: a command that may change something or leave the
/// sandbox, input to a running command, or an MCP tool.
fn plan_asks(name: &str, arguments: &str) -> bool {
    match name {
        shell::SHELL => shell::shell_arguments(arguments)
            .is_none_or(|command| command.outside_sandbox || !shell::reads_only(&command.command)),
        shell::JOB => shell::job_types(arguments),
        crate::machines::RUN => true,
        _ => name.starts_with(crate::mcp::PREFIX),
    }
}

/// Whether the call runs a command, or types into one, where no sandbox
/// confines it, so that only the person lets it run.
fn unconfined(sandbox: bool, store: &Store, name: &str, arguments: &str) -> bool {
    let here = match name {
        shell::SHELL => true,
        shell::JOB => shell::job_types(arguments),
        _ => false,
    };
    (here && !sandbox) || crate::machines::unconfined(store, name, arguments)
}

/// Why a call waits, and whether only the person may let it run (the
/// reviewer of the `auto` mode never decides it).
struct Need {
    reason: String,
    person: bool,
}

/// What a call does, as far as its name and arguments tell.
struct Effects {
    /// Only for a `shell` call: its command only reads.
    reads: bool,
    mcp: bool,
    /// Types into a running command.
    types: bool,
    /// Works on another machine.
    elsewhere: bool,
    /// Acts in another app of a phone.
    acts: bool,
    changes: bool,
    sends: bool,
}

impl Effects {
    fn any(&self) -> bool {
        self.changes || self.sends
    }
}

/// The arguments of a call as hooks are given them: their JSON value, or
/// the text when it is not JSON.
fn hook_input(arguments: &str) -> serde_json::Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| serde_json::json!(arguments))
}

/// Whether the arguments of a call are the ones the person approved: the
/// same JSON value, whatever its spacing and key order.
fn same_arguments(approved: &str, arguments: &str) -> bool {
    match (
        serde_json::from_str::<serde_json::Value>(approved),
        serde_json::from_str::<serde_json::Value>(arguments),
    ) {
        (Ok(approved), Ok(arguments)) => approved == arguments,
        _ => approved == arguments,
    }
}

/// The models of a turn. `main` is the conversation's model: a change of
/// the thread's settings sends a new one, used from the next request on.
/// A helper role that is `None` is done by the conversation's model.
pub struct Models {
    pub main: watch::Receiver<std::sync::Arc<Llm>>,
    /// Reviews calls in the `auto` mode.
    pub reviewer: Option<std::sync::Arc<Llm>>,
    pub compactor: Option<std::sync::Arc<Llm>>,
    pub explorer: Option<std::sync::Arc<Llm>>,
    /// Checks goals; the colleague when `None` and there is one
    /// (docs/evidence/goal-command.md).
    pub checker: Option<std::sync::Arc<Llm>>,
    pub colleague: Option<std::sync::Arc<Llm>>,
    /// An approval mode the person chose while the turn runs, used from
    /// the next request on.
    pub mode: watch::Receiver<Option<Mode>>,
    /// The members the turn may hand work to or ask for review
    /// (docs/evidence/company.md).
    pub company: Option<std::sync::Arc<crate::company::Company>>,
    /// Set for a member's run of a delegated task: the tokens it may use.
    /// Such a run cannot delegate further.
    pub budget: Option<u64>,
    /// The only tools the run has, when the member's agent file names them.
    pub tools: Option<Vec<String>>,
    /// How the thread is named from the person's first message; `None`
    /// for a run that does not name its thread.
    pub title: Option<crate::title::Titling>,
    /// The combo the main model is a target of
    /// (docs/evidence/model-combos.md).
    pub combo: Option<crate::combo::Run>,
    /// The models that answer a turn the main model refused, in order,
    /// each with the role that chose it (docs/evidence/refusal-fallback.md).
    pub refused: Vec<(crate::settings::Role, std::sync::Arc<Llm>)>,
    /// [`crate::settings::Refused::stay_after`].
    pub stay_after: Option<u32>,
    /// Whether the main model was chosen for this turn alone, so nothing
    /// it refuses moves the thread.
    pub once: bool,
    /// The settings screen's switches and values, read once for the turn.
    pub tuning: crate::flags::Tuning,
    /// Where the files `edit`, `edits` and `write` change are kept before
    /// they change; `None` for a thread without a project and for a
    /// member's run.
    pub file_history: Option<std::sync::Arc<crate::snapshot::FileHistory>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub ending: Ending,
    pub usage: TurnUsage,
    pub questions: Vec<Asked>,
    /// What went wrong beside the work without ending the turn, such as a
    /// colleague that could not be asked or requests that were not logged.
    pub warnings: Vec<String>,
    /// The files the edit tools named.
    pub edited: Vec<String>,
    /// The turn was stopped for using up its token budget.
    pub over_budget: bool,
    /// The model the thread stays on from now on, after turns refused one
    /// after another were answered by it.
    pub stay_on: Option<crate::settings::Role>,
    /// The person's answer on drawing lessons and rules from the imported
    /// thread, asked in this turn.
    pub extraction: Option<crate::history_lessons::Choice>,
}

/// Questions the model asked the person with `ask`, as the form they make.
/// `seq` is the stored answer of the call, which a reply to the questions
/// names; `None` when it is not in the thread's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub seq: Option<i64>,
    pub questions: serde_json::Value,
}

/// What the person sent to start a turn: the text, the earlier message of
/// the thread it replies to, if any (its seq), and the files sent with it.
#[derive(Debug, Clone, Default)]
pub struct Prompt {
    pub text: String,
    pub reply_to: Option<i64>,
    pub attached: crate::attach::Attached,
    /// A command the person runs; its output becomes the prompt
    /// (docs/evidence/person-shell.md).
    pub shell: Option<String>,
    /// The messages of a turn answered again, with the quote and the images
    /// they had, sent instead of `reply_to` and `attached`; `text` is their
    /// words (docs/evidence/retry-with-model.md).
    pub again: Vec<Body>,
}

/// Characters of a replied-to message that are quoted; the rest is read
/// with `recall`.
const QUOTE_CHARS: usize = 2_000;
pub(crate) const REPLY_KIND: &str = "reply";
const BUDGET_KIND: &str = "budget";
const ESCALATION_KIND: &str = "escalation";
/// Characters of a turn's last words kept with an unfinished attempt.
const ATTEMPT_CHARS: usize = 1_000;

/// The replied-to message `seq` of `session`, quoted for the model, so the
/// next message can be read as a reply to it (docs/evidence/reply-to-message.md).
async fn quote(store: &Store, session: SessionId, seq: i64) -> Result<Body, ErrorInfo> {
    let stored = store
        .since(session, seq - 1, 1)
        .await?
        .into_iter()
        .next()
        .filter(|stored| stored.seq == seq)
        .ok_or_else(|| {
            ErrorInfo::new(
                "invalid_params",
                format!("the thread has no message {seq} to reply to"),
            )
        })?;
    // Answers to questions put to the person may hold for later work too.
    let question = match &stored.message.body {
        Body::ToolResult { name, .. } => name == crate::ask::ASK,
        Body::User {
            from: Speaker::Harness(kind),
            ..
        } => kind == ESCALATION_KIND,
        _ => false,
    };
    let (author, text) = match stored.message.body {
        Body::User {
            from: Speaker::Person,
            parts,
            ..
        } => ("the person".to_string(), parts.join("\n")),
        Body::User { parts, .. } => ("the harness".to_string(), parts.join("\n")),
        Body::Assistant { parts, .. } => (
            "you".to_string(),
            parts
                .into_iter()
                .filter_map(|part| match part {
                    AssistantPart::Text { text } => Some(text),
                    _ => None,
                })
                .collect::<String>(),
        ),
        Body::ToolResult { name, content, .. } => (format!("the tool {name}"), content),
    };
    let cut = text.chars().count() > QUOTE_CHARS;
    let shown: String = text.chars().take(QUOTE_CHARS).collect();
    let quoted: Vec<String> = shown.lines().map(|line| format!("> {line}")).collect();
    let mut note = format!(
        "The person's next message replies to message {seq}, written by {author}:\n{}",
        quoted.join("\n")
    );
    if cut {
        note.push_str(&format!(
            "\n(quoted up to here; recall with from_seq {seq} reads it whole)"
        ));
    }
    if question {
        note.push_str(
            "\nIf an answer holds for later work in this project too, propose it with lesson.",
        );
    }
    Ok(harness_note(REPLY_KIND, note))
}

/// Unfinished issues shown when a thread starts, most urgent first.
const ISSUES_SHOWN: usize = 5;
const ISSUES_KIND: &str = "issues";

/// The project's most urgent unfinished issues, for the start of a thread
/// (docs/evidence/rules-and-local-issues.md); `None` when there are none.
async fn open_issues(store: &Store, project: Option<ProjectId>) -> Result<Option<Body>, ErrorInfo> {
    let issues = store.issues(project, false, ISSUES_SHOWN).await?;
    if issues.is_empty() {
        return Ok(None);
    }
    let lines: Vec<String> = issues
        .iter()
        .map(|issue| {
            let blocked: Vec<String> = issue
                .blocked_by
                .iter()
                .map(|id| format!("#{}", id.0))
                .collect();
            let blocked = match blocked.is_empty() {
                true => String::new(),
                false => format!(" (blocked by {})", blocked.join(", ")),
            };
            format!(
                "#{} [{}] priority {}: {}{blocked}",
                issue.id.0, issue.state, issue.priority, issue.title
            )
        })
        .collect();
    Ok(Some(harness_note(
        ISSUES_KIND,
        format!(
            "Unfinished local issues of this project, most urgent first (the issue tool \
             shows more):\n{}",
            lines.join("\n")
        ),
    )))
}

/// After a step, the turn goes on or ends with this.
#[derive(Debug, PartialEq)]
enum Step {
    Continue,
    /// Go on after asking the model to continue its cut answer.
    Resume,
    Finish(Ending),
}

/// The one place that decides whether a turn goes on after an assistant
/// message. Which continuation rule is best is to be settled by experiment
/// (docs/evidence/turn-protocol.md); this is the rule Codex, DSH, and Pi share:
/// go on while the model called tools or the person sent more input. An
/// answer cut at the output limit is resumed while `cuts`, the cut answers
/// just before it, is under `RESUMES`.
fn next_step(stop: StopReason, steered: bool, cuts: u32) -> Step {
    match stop {
        StopReason::ToolUse => Step::Continue,
        StopReason::Completed if steered => Step::Continue,
        StopReason::Completed => Step::Finish(Ending::Completed),
        StopReason::Length if cuts < RESUMES => Step::Resume,
        StopReason::Length => Step::Finish(Ending::Length),
        StopReason::Error | StopReason::Aborted => Step::Finish(Ending::Interrupted),
        StopReason::Refused => Step::Finish(Ending::Failed(ErrorInfo::new(
            crate::llm::REFUSED,
            "the model's safety checks refused this turn",
        ))),
    }
}

/// The answers before the last of which call outputs are given to a model
/// answering a refused turn (docs/evidence/refusal-fallback.md).
const KEPT_ANSWERS: usize = 10;

/// What a call output left out of such a request says instead.
const LEFT_OUT: &str = "(The output of this earlier call is left out of this request; \
                        run the call again if it is needed.)";

/// How a turn goes on after the main model refused it.
#[derive(Default)]
struct Refusal {
    /// The model of [`Thread::refused`] answering the turn.
    answering: Option<usize>,
    /// The history before the turn as that model is given it, and where
    /// the turn starts in the thread's history.
    before: Option<Vec<Message>>,
    from: usize,
    /// The models that refused it.
    by: Vec<std::sync::Arc<Llm>>,
    /// The thread stays on the model that answers.
    stays: bool,
    /// The models whose provider blocked the account for the turn.
    blocked: Vec<std::sync::Arc<Llm>>,
}

impl Refusal {
    /// Moves the turn to the next model after `llm` refused it, or ends it
    /// when none is left; a model that refused the turn is not asked again.
    /// `first` is the id of the turn's first message.
    /// `blocked` tells a block that counts against the account: no other
    /// model of that account is asked, and the thread leaves a main model
    /// blocked so.
    /// Each step is told as a `refused` event: the model that refused,
    /// the one that answers (`null` when none is left) and whether the
    /// thread stays on it (docs/evidence/gui-protocol.md).
    async fn next(
        &mut self,
        thread: &mut Thread<'_>,
        first: Option<&str>,
        llm: &std::sync::Arc<Llm>,
        blocked: bool,
    ) -> Result<(), Ending> {
        self.by.push(llm.clone());
        if blocked {
            self.blocked.push(llm.clone());
        }
        let main = self.before.is_none();
        if main {
            let messages = &thread.conversation.messages;
            // A compaction may have taken the turn's first message in.
            self.from = first
                .and_then(|first| messages.iter().position(|message| message.id == first))
                .unwrap_or(0);
            self.stays = !thread.once
                && (blocked
                    || match thread.stay_after {
                        Some(turns) => refused_turns(&messages[..self.from]) + 1 >= turns,
                        None => crate::refused::any_by(&thread.left_out, &llm.origin()),
                    });
        }
        let next = self.answering.map_or(0, |index| index + 1);
        let candidate = thread
            .refused
            .iter()
            .enumerate()
            .skip(next)
            .find(|(_, (_, model))| {
                !self.blocked.iter().any(|by| by.same_account(model))
                    && !self
                        .by
                        .iter()
                        .any(|by| by.same_account(model) && by.model() == model.model())
            })
            .map(|(index, (role, model))| (index, role.clone(), model.clone()));
        let Some((next, role, model)) = candidate else {
            // Nobody answered, so the thread keeps its model, unless its
            // account was blocked: then it leaves for the last one asked.
            if blocked || self.blocked.is_empty() {
                thread.stay_on = None;
            }
            let _ = thread
                .events
                .send(TurnEvent::Refused(serde_json::json!({
                    "by": llm.model(),
                    "answered_by": serde_json::Value::Null,
                    "stays": thread.stay_on.is_some(),
                })))
                .await;
            let by: Vec<&str> = self.by.iter().map(|by| by.model()).collect();
            return Err(Ending::Failed(ErrorInfo::new(
                crate::llm::REFUSED,
                format!(
                    "the safety checks of {} refused this turn",
                    by.join(", then ")
                ),
            )));
        };
        self.before = Some(masked(&thread.sent_to(&model, 0..self.from)));
        if self.stays {
            thread.stay_on = Some(role);
        }
        let answered_by = model.model().to_string();
        thread.warnings.push(format!(
            "{} refused this turn; {answered_by} answers it",
            llm.model()
        ));
        let _ = thread
            .events
            .send(TurnEvent::Refused(serde_json::json!({
                "by": llm.model(),
                "answered_by": answered_by,
                "stays": thread.stay_on.is_some(),
            })))
            .await;
        self.answering = Some(next);
        Ok(())
    }
}

/// `messages` as a model other than their own is given them: the outputs
/// of the calls before the last [`KEPT_ANSWERS`] answers are left out.
fn masked(messages: &[Message]) -> Vec<Message> {
    let answers: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message.body, Body::Assistant { .. }))
        .map(|(index, _)| index)
        .collect();
    let from = answers
        .len()
        .checked_sub(KEPT_ANSWERS)
        .map_or(0, |skip| answers[skip]);
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| match &message.body {
            Body::ToolResult {
                call_id,
                name,
                is_error,
                ..
            } if index < from => Message {
                id: message.id.clone(),
                body: Body::ToolResult {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    content: LEFT_OUT.to_string(),
                    is_error: *is_error,
                    images: Vec::new(),
                },
            },
            _ => message.clone(),
        })
        .collect()
}

/// The person's turns at the end of `messages` that were refused, one
/// after another.
fn refused_turns(messages: &[Message]) -> u32 {
    let mut turns = 0;
    let mut refused = false;
    for message in messages.iter().rev() {
        match &message.body {
            Body::Assistant {
                stop: StopReason::Refused,
                ..
            } => refused = true,
            Body::User {
                from: Speaker::Person,
                ..
            } => {
                if !refused {
                    break;
                }
                turns += 1;
                refused = false;
            }
            _ => {}
        }
    }
    turns
}

/// Resolves once `cancel` reads `true`. A dropped sender never cancels: the
/// turn outlives the connection that started it.
pub(crate) async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            pending::<()>().await;
        }
    }
}

/// Reads the project's rules file; `None` when the project has none.
/// Longer files are cut at the byte limit, as Codex does.
async fn read_rules(project_key: &str) -> Option<String> {
    let text = tokio::fs::read_to_string(Path::new(project_key).join(RULES_FILE))
        .await
        .ok()?;
    let mut end = text.len().min(RULES_MAX_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = text[..end].trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// When to use which of the harness's own tools, said once across tools;
/// what each tool does stays in its own description, so the two do not
/// disagree (docs/evidence/tool-guidance.md).
const TOOL_GUIDE: &str = "\n\nThe tools of this harness:\n\
- find and read look things up. To search the project's files, find suits better \
than grep or a script in shell: each match names the function, method or type it is \
in, so it needs no reading around it. When a search has more matches than find shows, \
split it into narrower searches. explore has a helper search the project and answer \
with file paths and line ranges; it suits finding something that would take many \
searches and reads across files. For one search or one known file, find and read \
are enough. read also shows image files; its region shows a part of one at full detail.\n\
- edit changes one place in a file; edits changes several places, in one file or \
more, all of them or none; write writes a whole file.\n\
- shell runs a command; job types into, waits for or stops a command that is still \
running.\n\
- plan keeps the work list that is shown to you with every request.\n\
- promise keeps the person's standing instructions in their words, shown to you with \
every request: what not to do, when to stop or ask, what may be changed.\n\
- recall reads earlier messages of this thread word for word, also after they were \
summarized, and searches past work and saved knowledge.\n\
- lesson proposes a lesson for later work in this project; method saves a method \
verified to work, for any project.\n\
- search and fetch read the web.\n\
- ask asks the person questions as a form on their screen; the answers come in a \
later message.\n\
- issue keeps the project's local issues across conversations; start the one you work \
on, and close it with the reason when it is done or will not be done.\n\
- schedule keeps the prompts that run by themselves at set times.\n\
- camera lists cameras and capture devices, shows their controls, and takes a photo or \
a video after setting them; taking pictures waits for the person.\n\
- audio lists the devices that record sound and records one to a wav or flac file in \
the format asked for, after the person approves; transcribe turns speech in an audio \
file into text through the person's Claude or ChatGPT sign-in, or Google's speech \
service.\n\
- exit_plan, offered only in plan mode, presents your plan to the person for approval.\n\
- delegate, review and debate, offered when the project allows members (other models), \
work with them: delegate hands a task to a member, review has a member check work, and \
debate works out a design with a member of another vendor.\n\
- goal, offered only under a goal, claims that the goal is achieved or cannot be.\n\
- title proposes a new title for this thread.\n\
- Tools named mcp__<server>__<tool> come from the MCP servers the person set up.\n\
- plugin_search finds plugins in the Claude Code and Codex catalogs; plugin_install \
installs one after the person approves.";

/// What the model is told after the reviewer refused a call
/// (docs/evidence/person-over-reviewer.md).
const REVIEWER_REFUSED: &str = "The reviewer is an automatic check that can be wrong, not the \
person. Do not send the same action again in disguise, but keep working on what the person asked: \
take another way that does not need this action. If there is none, tell the person what is blocked, \
what waiting costs, and that /approve allows it. When the person then tells you to do it, do it.";

/// The tag around the state sent after the history with each request, so
/// that it reads as the harness's and not as the person's new message
/// (docs/evidence/harness-notes.md).
const STATE_TAG: &str = "inocode-state";

/// How to read the state: as unmarked user text, its facts were taken for
/// requests to act on (docs/evidence/harness-notes.md).
const STATE_GUIDE: &str = "\n\nEach request ends with a message in <inocode-state> tags. \
inocode writes it, not the person, and sends it again with every request; it is not a new \
message from the person. Follow the instructions it gives: the goal, the skills, the reply \
language, the person's standing instructions and the lessons that fit the work. The rest (the \
time, git, the plan, jobs, MCP servers) is background: use it when the task needs it, and \
do not check it or mention it otherwise.";

/// The system prompt: how to work, how to use the tools, the system the
/// commands run on, the reply language, then the project's rules as
/// written, never summarized. The time changes, so it is sent with the
/// state instead (docs/evidence/environment-context.md).
fn system_prompt(rules: Option<&str>, language: Option<&str>, folder: Option<&Path>) -> String {
    let mut system = String::from(CONDUCT);
    system.push_str(TOOL_GUIDE);
    system.push_str(KEEPING);
    system.push_str(STATE_GUIDE);
    system.push_str(&environment(folder));
    if let Some(language) = language {
        system.push_str("\n\n");
        system.push_str(&crate::language::instruction(language));
    }
    if let Some(rules) = rules {
        system.push_str(" Follow the project's rules below.\n----- RULES -----\n");
        system.push_str(rules);
        system.push_str("\n----- END RULES -----");
    }
    system
}

/// Where files needed only during the work go (docs/evidence/temporary-files.md).
const TEMPORARY_FILES: &str = " Put temporary files, such as downloads, recordings and \
intermediate results, in the folder that the environment variable TMP names in shell, never in \
the root of a drive, the home folder or another folder of your choice. Have a program that makes \
large ones delete them when it ends, also when it fails; the rest is deleted when it has not \
changed for three days. What the person should keep goes in the project folder.";

/// The system and shell the commands run on, the project folder, and the
/// place of temporary files.
fn environment(folder: Option<&Path>) -> String {
    let mut text = format!(
        "\n\nThe person's computer runs {} ({}). shell runs commands in {}.",
        std::env::consts::OS,
        std::env::consts::ARCH,
        shell::COMMAND_SHELL
    );
    if let Some(folder) = folder {
        text.push_str(&format!(
            " The project folder, where commands run, is {}.",
            folder.display()
        ));
    }
    text.push_str(TEMPORARY_FILES);
    text
}

/// The person's local time, sent with each request.
fn now(time: chrono::DateTime<chrono::FixedOffset>) -> String {
    format!(
        "Now: {} (the person's local time).",
        time.format("%Y-%m-%d %H:%M %A, UTC%:z")
    )
}

struct Thread<'a> {
    store: &'a Store,
    session: SessionId,
    project: Option<ProjectId>,
    /// The project folder, where commands run.
    folder: Option<PathBuf>,
    /// Where the files the model changes are kept before they change.
    file_history: Option<std::sync::Arc<crate::snapshot::FileHistory>>,
    /// Watches the project folder for files that go missing.
    gone: Option<crate::gone::Watch>,
    rules: Option<String>,
    cancel: watch::Receiver<bool>,
    /// What is sent, and the stored position of each message in it.
    conversation: Conversation,
    seqs: Vec<i64>,
    /// The position the next stored message takes.
    next_seq: i64,
    /// The position of this turn's prompt; the person's messages from here
    /// on are always sent whole.
    turn_start: i64,
    events: mpsc::Sender<TurnEvent>,
    /// The `ask` calls of this turn, by call id, and their questions.
    asked: Vec<(String, serde_json::Value)>,
    /// Identical failed calls and how often they failed.
    failures: HashMap<(String, String, String), u32>,
    /// Calls each must rule blocked in this turn.
    blocked: HashMap<NoteId, u32>,
    /// Lessons that may apply to this turn's request.
    lessons: Option<String>,
    /// The reply language, repeated after the conversation as in the system
    /// prompt, since the tool output in between is mostly English.
    language: Option<String>,
    mode: Mode,
    /// The model that reviews calls when it is not the turn's own.
    reviewer: Option<std::sync::Arc<Llm>>,
    /// The model that writes compaction summaries when it is not the turn's own.
    compactor: Option<std::sync::Arc<Llm>>,
    /// The model that answers `explore` when it is not the turn's own.
    explorer: Option<std::sync::Arc<Llm>>,
    /// The colleague the person set up, asked when the work looks stuck.
    colleague: Option<std::sync::Arc<Llm>>,
    /// [`Models::refused`] and [`Models::stay_after`].
    refused: Vec<(crate::settings::Role, std::sync::Arc<Llm>)>,
    stay_after: Option<u32>,
    once: bool,
    /// The earlier turns models refused, each left out of what the model
    /// that refused it is sent.
    left_out: Vec<crate::refused::RefusedTurn>,
    /// [`Outcome::stay_on`].
    stay_on: Option<crate::settings::Role>,
    /// [`Models::combo`].
    combo: Option<crate::combo::Run>,
    /// The project's `.inocode/mcp.json` as last put to the person in this
    /// turn, so a question nobody could answer is not put again.
    project_mcp_asked: Option<String>,
    /// [`Outcome::extraction`]; whether it was asked in this turn.
    extraction: Option<crate::history_lessons::Choice>,
    extraction_asked: bool,
    monitor: crate::colleague::Monitor,
    /// The person's request of this turn, for the colleague.
    request: String,
    /// Where the steps since the colleague's last advice start in
    /// `conversation.messages`, and that advice.
    advised_from: usize,
    last_advice: Option<String>,
    /// Questions the harness put to the person in this turn.
    escalations: Vec<Asked>,
    /// Images the tool being answered shows the model.
    shown: std::sync::Mutex<Vec<crate::conversation::Image>>,
    /// The reviewer's refusals in a row and in this turn.
    denials: (u32, u32),
    /// Where the person answered the last question.
    answered_from: Option<crate::operations::Place>,
    /// Who decided on the call being answered; `None` while nothing did.
    decided: Option<Decided>,
    /// The thread's goal, as stored when the turn started or last checked.
    goal: Option<crate::goal::Goal>,
    /// The model that checks the goal when it is not the turn's own.
    checker: Option<std::sync::Arc<Llm>>,
    /// Tool calls since the goal was last checked, and the turn's tokens
    /// then.
    goal_calls: u32,
    goal_mark: u64,
    /// See [`Outcome::warnings`].
    warnings: Vec<String>,
    /// The project's git state when the turn started.
    git: Option<String>,
    /// Whether and how the thinking is translated.
    thinking_translation: ThinkingTranslation,
    /// The tool calls of the turn, for its task record.
    tally: crate::estimate::Tally,
    /// The estimate re-made after each request, with the tokens the task
    /// had used before this turn and when the turn started
    /// (docs/evidence/effort-estimates.md).
    forecast: Option<(crate::estimate::Forecast, u64, std::time::Instant)>,
    company: Option<std::sync::Arc<crate::company::Company>>,
    /// See [`Models::budget`].
    budget: Option<u64>,
    /// See [`Models::tools`].
    tools: Option<Vec<String>>,
    over_budget: bool,
    /// No message of the thread before this turn is the person's.
    first: bool,
    /// The titles the model proposed in this thread.
    proposed: HashSet<String>,
    /// Plan mode, as the thread's settings said at the latest request.
    plan: bool,
    /// The usage of the automatic title's requests, when it was started.
    title_spent: Option<crate::title::Spent>,
    /// How many of the turn's request records were reported.
    reported: usize,
    hooks: crate::hooks::Hooks,
    /// What a `PreToolUse` hook decided for the call being answered.
    hook_permission: Option<(String, Option<String>)>,
    /// Why a hook asked the work to stop (`continue: false`).
    hook_stop: Option<String>,
    /// A `Stop` hook already had the turn go on.
    stop_hook_active: bool,
    /// See [`Models::tuning`].
    tuning: crate::flags::Tuning,
    /// See [`UsageReport::context_used`].
    context_used: Option<u64>,
}

/// The translation of the thinking as the settings last read give it: one
/// stream of translation for the whole turn, so that a model request never
/// waits for it.
struct ThinkingTranslation {
    settings: PathBuf,
    language: Option<String>,
    /// [`crate::settings::written`] when the settings were read.
    read_at: u64,
    /// The translator and language the thinking is translated into, when
    /// that is turned on.
    current: Option<(std::sync::Arc<crate::translate::Translator>, String)>,
    events: mpsc::Sender<TurnEvent>,
    streamer: Option<crate::translate::Streamer<TurnEvent>>,
    /// Streams of translations turned off or changed during the turn: they
    /// go on translating what they hold until the turn ends.
    retired: Vec<crate::translate::Streamer<TurnEvent>>,
}

impl ThinkingTranslation {
    #[cfg(test)]
    async fn read(
        settings: PathBuf,
        language: Option<String>,
        events: mpsc::Sender<TurnEvent>,
    ) -> Self {
        let read_at = crate::settings::written();
        let read = crate::settings::read(&settings).await;
        Self::of(settings, &read, read_at, language, events)
    }

    /// The translation `read` gives, the settings as read from `settings`
    /// when [`crate::settings::written`] was `read_at`.
    fn of(
        settings: PathBuf,
        read: &Result<serde_json::Value, String>,
        read_at: u64,
        language: Option<String>,
        events: mpsc::Sender<TurnEvent>,
    ) -> Self {
        let current = translator_of(&settings, read, language.as_deref());
        Self {
            settings,
            language,
            read_at,
            current,
            events,
            streamer: None,
            retired: Vec::new(),
        }
    }

    /// Reads the settings again when this process wrote them since; `true`
    /// when the translation they give changed. A stream of the translation
    /// that changed is not dropped: what it holds is still translated and
    /// sent, while the turn goes on.
    async fn refresh(&mut self) -> bool {
        if crate::settings::written() == self.read_at {
            return false;
        }
        self.read_at = crate::settings::written();
        let now = thinking_translator(&self.settings, self.language.as_deref()).await;
        let same = match (&self.current, &now) {
            (None, None) => true,
            (Some((was, was_to)), Some((is, is_to))) => {
                std::sync::Arc::ptr_eq(was, is) && was_to == is_to
            }
            _ => false,
        };
        if same {
            return false;
        }
        self.current = now;
        if let Some(streamer) = self.streamer.take() {
            streamer.flush();
            self.retired.push(streamer);
        }
        true
    }

    /// Adds a piece of the model's thinking.
    fn push(&mut self, text: &str) {
        if self.streamer.is_none() {
            self.streamer = self.current.clone().map(|(translator, to)| {
                crate::translate::Streamer::start(
                    translator,
                    to,
                    self.events.clone(),
                    TurnEvent::ThinkingTranslation,
                )
            });
        }
        if let Some(streamer) = &self.streamer {
            streamer.push(text);
        }
    }

    /// The model's answer ended: its last unfinished sentence is
    /// translated on its own.
    fn answer_ended(&self) {
        if let Some(streamer) = &self.streamer {
            streamer.flush();
        }
    }

    /// The turn ended: waits, at most `wait`, for what is left to be
    /// translated, so that it comes before the turn's end; what is not
    /// translated by then is sent as written, with an error.
    async fn end(&mut self, wait: std::time::Duration) {
        let finishing: Vec<_> = self
            .retired
            .drain(..)
            .chain(self.streamer.take())
            .map(|streamer| tokio::spawn(streamer.finish(wait)))
            .collect();
        for streamer in finishing {
            let _ = streamer.await;
        }
    }
}

/// How long a turn waits, after it ends, for the rest of its thinking to be
/// translated: as long as one request to an online translation service may
/// take, so that one under way can still answer.
const TRANSLATION_WAIT: std::time::Duration = crate::translate::WAIT;

/// The translator for the thinking when the settings at `path` turn it on
/// and a language to translate into is known.
async fn thinking_translator(
    path: &Path,
    language: Option<&str>,
) -> Option<(std::sync::Arc<crate::translate::Translator>, String)> {
    translator_of(path, &crate::settings::read(path).await, language)
}

/// [`thinking_translator`] from `read`, the settings as read from `path`.
fn translator_of(
    path: &Path,
    read: &Result<serde_json::Value, String>,
    language: Option<&str>,
) -> Option<(std::sync::Arc<crate::translate::Translator>, String)> {
    let settings = match read
        .as_ref()
        .map_err(Clone::clone)
        .and_then(crate::translate::Settings::from_value)
    {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("inocode: {}: {error}", path.display());
            return None;
        }
    };
    if !settings.thinking {
        return None;
    }
    let to = crate::translate::target(&settings, language)?;
    let translator = crate::translate::shared(&settings, path.with_file_name("translation-models"));
    Some((translator, to))
}

impl Thread<'_> {
    /// Records that `rule` was allowed for the call `name`; a failure goes
    /// into the turn's warnings, since the record is the rule's audit.
    async fn record_allowed(&mut self, rule: crate::store::NoteId, actor: Actor, name: &str) {
        if let Err(error) = self.store.record(rule, "allowed", actor, None, name).await {
            self.warnings.push(format!(
                "the approval of rule {} could not be recorded: {}",
                rule.0, error.message
            ));
        }
    }

    /// Starts naming the thread from `prompt` when this is the person's
    /// first message and the thread has no title.
    async fn start_title(
        &mut self,
        llm: &std::sync::Arc<Llm>,
        titling: crate::title::Titling,
        prompt: &str,
    ) {
        if !self.first {
            return;
        }
        match self.store.session_title(self.session).await {
            Ok(title) if title.is_empty() => {}
            Ok(_) => return,
            Err(error) => {
                self.warnings
                    .push(format!("the thread was not named: {}", error.message));
                return;
            }
        }
        let spent = crate::title::Spent::new(std::sync::Mutex::new(Some(TurnUsage::default())));
        crate::title::start(
            self.store.clone(),
            self.session,
            llm.clone(),
            titling,
            prompt.to_string(),
            self.events.downgrade(),
            spent.clone(),
        );
        self.title_spent = Some(spent);
    }

    /// A `title` call: proposes a title to the person, or sets it.
    async fn title(&mut self, arguments: &str) -> Answer {
        let call = match crate::title::call(arguments) {
            Ok(call) => call,
            Err(message) => return (message, true),
        };
        let current = match self.store.session_title(self.session).await {
            Ok(current) => current,
            Err(error) => return (format!("title failed: {}", error.message), true),
        };
        match call.action {
            crate::title::Action::Propose => {
                if call.title == current {
                    return ("This is already the thread's title.".to_string(), false);
                }
                if !self.proposed.insert(call.title.clone()) {
                    return (
                        "This title was already proposed; it is not shown again. Keep working."
                            .to_string(),
                        false,
                    );
                }
                let _ = self.events.send(TurnEvent::TitleProposed(call.title)).await;
                (
                    "The proposal is shown to the person; the title is unchanged. Keep working."
                        .to_string(),
                    false,
                )
            }
            crate::title::Action::Set => {
                match self.store.rename_session(self.session, &call.title).await {
                    Ok(_) => {}
                    Err(error) => return (format!("title failed: {}", error.message), true),
                }
                let answer = format!("The thread's title is now: {}", call.title);
                let _ = self.events.send(TurnEvent::Title(call.title)).await;
                (answer, false)
            }
        }
    }

    /// The messages in `range` as `llm` is sent them, without the turns it
    /// refused.
    fn sent_to(&self, llm: &Llm, range: std::ops::Range<usize>) -> Vec<Message> {
        let seqs = range.start.min(self.seqs.len())..range.end.min(self.seqs.len());
        crate::refused::without(
            &self.left_out,
            &llm.origin(),
            &self.conversation.messages[range],
            &self.seqs[seqs],
        )
        .into_iter()
        .map(|(_, message)| message)
        .collect()
    }

    async fn record(&mut self, bodies: Vec<Body>) -> Result<(), ErrorInfo> {
        let base = self.next_seq;
        let messages: Vec<Message> = bodies
            .into_iter()
            .enumerate()
            .map(|(offset, body)| Message {
                id: (base + offset as i64).to_string(),
                body,
            })
            .collect();
        let positions = self.store.append(self.session, messages.clone()).await?;
        for (seq, message) in positions.into_iter().zip(messages) {
            self.conversation.messages.push(message.clone());
            self.seqs.push(seq);
            self.next_seq = seq + 1;
            // A closed connection does not stop the turn: it is stored.
            let _ = self.events.send(TurnEvent::Message { seq, message }).await;
        }
        Ok(())
    }

    /// Moves the turn to the combo's next model after `asked` failed with
    /// `error`, and keeps the thread there; `false` when it cannot move.
    async fn next_in_combo(&mut self, asked: &std::sync::Arc<Llm>, error: &ErrorInfo) -> bool {
        let Some(combo) = &mut self.combo else {
            return false;
        };
        let Some(moved) = combo.next(asked, error) else {
            return false;
        };
        let name = combo.name().to_string();
        if let Err(error) = self
            .store
            .place_on_combo(self.session, &name, &moved.to)
            .await
        {
            self.warnings.push(format!(
                "the thread's place on the combo was not kept: {}",
                error.message
            ));
        }
        let _ = self.events.send(TurnEvent::Moved(moved.event)).await;
        true
    }

    /// Compacts what is about to be sent when it would fill most of the
    /// context window. Its size, with the plan and lessons sent after it, is
    /// estimated from its bytes at the bytes per token this model measured
    /// on the thread's latest request, so the messages added since that
    /// request count too. Before the thread has a measured request with
    /// this model (another model, a provider that reports no usage) the
    /// rate runs high, so then only a size over the whole window compacts.
    /// The stored history is kept; a compaction message is added and the
    /// history is assembled again from the store.
    ///
    /// Gives the state it measured when nothing was compacted, so the
    /// request can send it without building it again; `None` when it has
    /// to be built.
    async fn compact_if_due(
        &mut self,
        llm: &Llm,
        tools: &[ToolSpec],
        usage: &mut TurnUsage,
    ) -> Result<Option<Option<String>>, ErrorInfo> {
        let Some(window) = llm.context_window().await else {
            return Ok(None);
        };
        let state = self.state().await?;
        let bytes = compaction::request_bytes(
            self.conversation.system.as_deref(),
            &self.sent_to(llm, 0..self.conversation.messages.len()),
            tools,
        ) + state.as_ref().map_or(0, |state| state.len() as u64);
        let (input, due) = match llm.bytes_per_token(self.session.0) {
            Some(ratio) => {
                let input = compaction::tokens(bytes, ratio);
                (input, compaction::due(input, window))
            }
            None => {
                let input = compaction::tokens(bytes, compaction::FALLBACK_BYTES_PER_TOKEN);
                (input, input >= window)
            }
        };
        if !due {
            return Ok(Some(state));
        }
        if !self.compacts_itself().await {
            return Ok(Some(state));
        }
        self.hook(
            "PreCompact",
            Some("auto"),
            serde_json::json!({"trigger": "auto"}),
        )
        .await;
        let _ = self.events.send(TurnEvent::CompactionStarted).await;
        let compacted = self.compact_due(llm, tools, input, window, usage).await;
        let seq = compacted.as_ref().ok().copied().flatten();
        let _ = self.events.send(TurnEvent::CompactionEnded { seq }).await;
        crate::team::compaction_event(
            self.store,
            self.session,
            compacted.is_ok(),
            true,
            "context window",
            self.tuning.metrics,
        )
        .await;
        self.hook(
            "PostCompact",
            Some("auto"),
            serde_json::json!({"trigger": "auto"}),
        )
        .await;
        compacted.map(|_| None)
    }

    /// Whether a turn of the thread compacts by itself: the settings leave
    /// it on, and it has not failed too often in a row.
    async fn compacts_itself(&self) -> bool {
        let settings = crate::settings::read(&self.thinking_translation.settings).await;
        let auto = settings
            .ok()
            .and_then(|settings| crate::settings::Settings::from_value(&settings).ok())
            .is_none_or(|settings| settings.compaction.auto != Some(false));
        auto && !self.compaction_breaker_tripped().await
    }

    /// The compaction [`Self::compact_if_due`] found due: the stored
    /// summary's position, or `None` when nothing could be replaced.
    async fn compact_due(
        &mut self,
        llm: &Llm,
        tools: &[ToolSpec],
        input: u64,
        window: u64,
        usage: &mut TurnUsage,
    ) -> Result<Option<i64>, ErrorInfo> {
        let sent = crate::refused::without(
            &self.left_out,
            &llm.origin(),
            &self.conversation.messages,
            &self.seqs,
        );
        let compacted = compaction::compact(
            llm,
            self.compactor.as_deref(),
            self.conversation.system.clone(),
            &sent,
            tools,
            input,
            window,
        )
        .await;
        let Some((body, summary_usages)) = compacted else {
            return Ok(None);
        };
        for record in summary_usages {
            usage.add(record.usage);
            usage.records.push(record);
        }
        self.record(vec![body]).await?;
        let summary = self.next_seq - 1;
        let stored = self.store.since(self.session, 0, i64::MAX as usize).await?;
        let (seqs, messages) = compaction::assemble(stored).into_iter().unzip();
        self.seqs = seqs;
        self.conversation.messages = messages;
        self.shorten_people(window);
        Ok(Some(summary))
    }

    /// Sends the person's large messages from earlier turns shortened, each
    /// saved whole once under the store's files folder
    /// ([`compaction::shorten_people`]).
    fn shorten_people(&mut self, window: u64) {
        let folder = self.store.files_folder().join("messages");
        let session = self.session.0;
        compaction::shorten_people(
            &mut self.conversation.messages,
            &self.seqs,
            self.turn_start,
            window,
            |seq, text| {
                let path = folder.join(format!("{session}-{seq}.txt"));
                if !path.exists() {
                    std::fs::create_dir_all(&folder).ok()?;
                    std::fs::write(&path, text).ok()?;
                }
                Some(path)
            },
        );
    }

    /// The time, the git state, the plan, the person's standing
    /// instructions and the lessons, shown after the history with each
    /// request and never stored, so they survive compaction and keep the
    /// cached prefix intact.
    async fn state(&self) -> Result<Option<String>, ErrorInfo> {
        let plan = agent_tools::render_plan(self.store, self.session).await?;
        let latest = self
            .seqs
            .iter()
            .zip(&self.conversation.messages)
            .rev()
            .find(|(_, message)| crate::promise::person_text(message).is_some())
            .map(|(seq, _)| *seq);
        let promises = crate::promise::render(self.store, self.session, latest).await?;
        let jobs = shell::render_jobs(&self.store.files_folder().join("logs"), self.session);
        let language = self.language.as_deref().map(crate::language::instruction);
        let skills = self.skills();
        let mcp = crate::mcp::render_problems(self.store, self.folder.as_deref()).await;
        let goal = self
            .goal
            .as_ref()
            .filter(|goal| goal.is_active())
            .map(crate::goal::Goal::render);
        let now = now(chrono::Local::now().fixed_offset());
        let title = self.store.session_title(self.session).await?;
        let title = (!title.is_empty()).then(|| format!("The thread's title: {title}"));
        let plan_mode = self.plan.then_some(crate::plan_mode::STATE);
        let parts: Vec<&str> = [
            Some(now.as_str()),
            title.as_deref(),
            plan_mode,
            self.git.as_deref(),
            goal.as_deref(),
            plan.as_deref(),
            jobs.as_deref(),
            self.lessons.as_deref(),
            skills.as_deref(),
            mcp.as_deref(),
            promises.as_deref(),
            language.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        Ok(Some(format!(
            "<{STATE_TAG}>\n{}\n</{STATE_TAG}>",
            parts.join("\n")
        )))
    }

    /// The skills on offer, as the state lists them.
    fn skills(&self) -> Option<String> {
        let data = crate::plugins::data_folder(self.store);
        let own = crate::plugins::own_skills(&crate::plugins::Folders::of(
            "skills",
            &data,
            crate::plugins::home().as_deref(),
            self.folder.as_deref(),
        ));
        crate::plugins::render_skills(
            &crate::plugins::folder(self.store),
            &own,
            &crate::plugins::skills_off(&data),
        )
    }

    /// Whether this turn's commands run confined.
    fn sandboxed(&self) -> bool {
        self.mode != Mode::Full && crate::sandbox::enabled()
    }

    /// Answers one call of `pending`, the assistant message being answered:
    /// checks it against the project's must rules and the turn's mode, has
    /// it reviewed in the `auto` mode, then runs it. A rule check that fails
    /// keeps the call from running.
    async fn answer(
        &mut self,
        llm: &Llm,
        pending: &Body,
        call_id: &str,
        name: &str,
        arguments: &str,
        usage: &mut TurnUsage,
    ) -> Answer {
        // The calls after the one the person stopped do not start.
        if *self.cancel.borrow() {
            return ("Not run: the turn was stopped.".to_string(), true);
        }
        self.decided = None;
        if self
            .tools
            .as_ref()
            .is_some_and(|tools| !tools.iter().any(|tool| tool == name))
        {
            return (
                format!("Not run: this member's agent file does not list the tool {name}."),
                true,
            );
        }
        let tool_input = hook_input(arguments);
        let before = self
            .hook(
                "PreToolUse",
                Some(name),
                serde_json::json!({
                    "tool_name": name, "tool_input": tool_input, "tool_use_id": call_id,
                }),
            )
            .await;
        let denied = match &before.permission {
            Some((decision, reason)) if decision == "deny" => Some(reason.clone()),
            _ => None,
        };
        if let Some(why) = before.block.clone().map(Some).or(denied) {
            let why = why.unwrap_or_else(|| "no reason given".to_string());
            self.decided = Some(Decided::new(By::Hook, false, why.as_str()));
            self.record_operation(name, arguments, true).await;
            return (
                format!("Not run: a hook refused it: {why}. Do not retry it as it is."),
                true,
            );
        }
        let changed = before.updated_input.as_ref().map(|input| input.to_string());
        let arguments = changed.as_deref().unwrap_or(arguments);
        self.hook_permission = before.permission.clone();
        let subagent = matches!(name, crate::explore::EXPLORE);
        if subagent {
            self.hook(
                "SubagentStart",
                Some(name),
                serde_json::json!({"agent_type": name, "tool_use_id": call_id}),
            )
            .await;
        }
        let (mut text, is_error) =
            Box::pin(self.answer_checked(llm, pending, call_id, name, arguments, usage)).await;
        self.record_operation(name, arguments, is_error).await;
        self.hook_permission = None;
        if subagent {
            self.hook(
                "SubagentStop",
                Some(name),
                serde_json::json!({"agent_type": name, "tool_use_id": call_id}),
            )
            .await;
        }
        let tool_input = hook_input(arguments);
        let (event, input) = match is_error {
            false => (
                "PostToolUse",
                serde_json::json!({
                    "tool_name": name, "tool_input": tool_input, "tool_use_id": call_id,
                    "tool_response": {"content": text},
                }),
            ),
            true => (
                "PostToolUseFailure",
                serde_json::json!({
                    "tool_name": name, "tool_input": tool_input, "tool_use_id": call_id,
                    "error": text,
                }),
            ),
        };
        let after = self.hook(event, Some(name), input).await;
        let mut notes = before.context;
        notes.extend(after.context);
        if let Some(why) = after.block {
            notes.push(why);
        }
        if !notes.is_empty() {
            text.push_str(&format!("\n\nHooks add:\n{}", notes.join("\n\n")));
        }
        (text, is_error)
    }

    /// Whether automatic compaction stops: the thread's failed compactions
    /// in a row reached the settings' limit. The count is read from the
    /// team screen's events, so without them (`metrics.enabled` off) it
    /// never trips.
    async fn compaction_breaker_tripped(&self) -> bool {
        let limit = self.tuning.compaction_failures;
        limit > 0
            && self.tuning.metrics
            && crate::team::compaction_failures(self.store, self.session).await >= limit
    }

    /// [`Self::answer`] once the hooks before the call let it run.
    #[allow(clippy::too_many_arguments)]
    async fn answer_checked(
        &mut self,
        llm: &Llm,
        pending: &Body,
        call_id: &str,
        name: &str,
        arguments: &str,
        usage: &mut TurnUsage,
    ) -> Answer {
        let checked = match self.tuning.guard {
            true => {
                self.store
                    .check_in(self.project, Some(self.session), name, arguments, None)
                    .await
            }
            false => Ok(Decision::Allow),
        };
        let decision = match checked {
            Ok(decision) => decision,
            Err(error) => {
                return (
                    format!("Not run: the rule check failed ({}).", error.message),
                    true,
                )
            }
        };
        let mut asked_rules = Vec::new();
        match decision {
            Decision::Allow => {}
            Decision::Block(rules) => {
                crate::team::guard_fired(
                    self.store,
                    self.session,
                    call_id,
                    name,
                    &guarded_target(arguments),
                    &rules,
                )
                .await;
                let titles = self.titles(&rules).await.join("; ");
                self.decided = Some(Decided::new(By::Rule, false, titles));
                return (self.blocked_answer(&rules).await, true);
            }
            Decision::Ask(rules) => asked_rules = rules,
        }
        if self.plan && plan_refuses(name, arguments) {
            self.decided = Some(Decided::new(By::Rule, false, "plan mode"));
            return (crate::plan_mode::REFUSED.to_string(), true);
        }
        let hook = self.hook_permission.take();
        let first =
            crate::machines::first_use(self.store, self.folder.as_deref(), name, arguments).await;
        if let Some(first) = first {
            let reason = first.reason.clone();
            if let Some(answer) = self
                .ask_person(name, arguments, asked_rules, reason, false)
                .await
            {
                return answer;
            }
            if let Err(error) = crate::machines::approve(self.store, first) {
                return (
                    format!("the person's approval could not be kept: {error}"),
                    true,
                );
            }
        } else if let Some(app) =
            crate::phone::first_use(self.store, self.session, name, arguments).await
        {
            let reason = app.reason.clone();
            if let Some(answer) = self
                .ask_person(name, arguments, asked_rules, reason, false)
                .await
            {
                return answer;
            }
            crate::phone::approve(app);
        } else if let Some(reason) = self.unconfined(name, arguments) {
            if !self.allowed_before(name, arguments).await {
                let mut reason = reason.to_string();
                if name == crate::plugins::INSTALL {
                    reason.push_str(&crate::plugins::preview(self.store, arguments).await);
                }
                if let Some(answer) = self
                    .ask_person(name, arguments, asked_rules, reason, false)
                    .await
                {
                    return answer;
                }
            }
        } else {
            match hook {
                // A PreToolUse hook allowed it: no approval is asked.
                Some((decision, reason)) if decision == "allow" => {
                    self.decided = Some(Decided::new(By::Hook, true, reason.unwrap_or_default()));
                }
                Some((decision, reason)) if decision == "ask" => {
                    let reason = reason.unwrap_or_else(|| "a hook asks the person".to_string());
                    if let Some(answer) = self
                        .ask_person(name, arguments, asked_rules, reason, true)
                        .await
                    {
                        return answer;
                    }
                }
                _ => {
                    if self.mode != Mode::Full || (self.plan && plan_asks(name, arguments)) {
                        if let Some(answer) = self
                            .approval(llm, pending, name, arguments, asked_rules, usage)
                            .await
                        {
                            return answer;
                        }
                    }
                }
            }
        }
        if name == crate::plan_mode::EXIT_PLAN && self.plan {
            return self.exit_plan(arguments).await;
        }
        if name == crate::gone::PUT_BACK {
            return match &mut self.gone {
                Some(watch) => match watch.put_back(self.store, arguments).await {
                    Ok(text) => (text, false),
                    Err(why) => (why, true),
                },
                None => ("no file is gone".to_string(), true),
            };
        }
        let only_reads = match name {
            shell::SHELL => shell::shell_arguments(arguments)
                .is_some_and(|command| shell::reads_only(&command.command)),
            _ => crate::leaves_files(name),
        };
        if !only_reads {
            self.keep_files().await;
        }
        // What MCP servers have the model run during the call counts in the
        // turn's usage.
        let sampled = std::sync::Mutex::new(TurnUsage::default());
        let context = agent_tools::Context {
            store: self.store,
            session: self.session,
            project: self.project,
            rules: self.rules.as_deref(),
            folder: self.folder.as_deref(),
            cancel: self.cancel.clone(),
            sandboxed: self.sandboxed(),
            seq: self.next_seq,
            history: self.file_history.as_deref(),
            events: Some(&self.events),
            call_id: Some(call_id),
            shown: &self.shown,
            tuning: self.tuning,
            sampling: Some(crate::mcp::Sampling {
                model: llm,
                usage: &sampled,
            }),
        };
        if name == crate::goal::GOAL {
            return self.claim(arguments).await;
        }
        if name == crate::title::TITLE {
            return self.title(arguments).await;
        }
        if name == crate::company::REVIEW {
            if let Some(company) = self.company.clone() {
                return crate::company::review(&company, llm, &context, arguments, usage).await;
            }
        }
        if name == crate::company::DEBATE {
            if let Some(company) = self.company.clone() {
                return crate::company::debate(&company, llm, &context, arguments, usage).await;
            }
        }
        if name == crate::explore::EXPLORE {
            let explorer = self.explorer.clone();
            let model = explorer.as_deref().unwrap_or(llm);
            return crate::explore::run(model, &context, arguments, usage)
                .await
                .map_or_else(|message| (message, true), |text| (text, false));
        }
        // A tool that does not watch the turn's cancel signal itself is
        // dropped when the turn is stopped; one that does (shell, MCP) is
        // polled first, so its own answer wins.
        let mut cancel = self.cancel.clone();
        let answer = tokio::select! {
            biased;
            answer = agent_tools::run(&context, name, arguments) => {
                answer.unwrap_or_else(|| (format!("no tool named {name} is available"), true))
            }
            () = cancelled(&mut cancel) => (
                "Stopped with the turn before it finished.".to_string(),
                true,
            ),
        };
        drop(context);
        let sampled = sampled
            .into_inner()
            .unwrap_or_else(|error| error.into_inner());
        usage.add_totals(&sampled);
        usage.records.extend(sampled.records);
        let (mut text, is_error) = answer;
        if !only_reads {
            text.push_str(&self.gone_note().await);
        }
        (text, is_error)
    }

    /// Keeps the project's files before something that can remove some.
    async fn keep_files(&mut self) {
        if let Some(watch) = &mut self.gone {
            if let Err(why) = watch.before(self.store).await {
                self.warnings.push(format!(
                    "the project's files could not be kept before this turn's commands, so files \
                     they delete cannot be put back: {why}"
                ));
            }
        }
    }

    /// What the model is told of files that went missing since the last look.
    async fn gone_note(&mut self) -> String {
        let Some(watch) = &mut self.gone else {
            return String::new();
        };
        match watch.after(self.store).await {
            Ok(Some(note)) => format!("\n\n{note}"),
            Ok(None) => String::new(),
            Err(why) => {
                self.warnings.push(format!(
                    "files that went missing could not be looked for: {why}"
                ));
                String::new()
            }
        }
    }

    /// Tells the person which files are gone at the end of the turn.
    async fn end_gone(&mut self) {
        let Some(watch) = &mut self.gone else {
            return;
        };
        match watch.finish(self.store).await {
            Ok(Some(gone)) => {
                let _ = self.events.send(TurnEvent::Gone(gone)).await;
            }
            Ok(None) => {}
            Err(why) => self.warnings.push(format!(
                "files that went missing could not be looked for: {why}"
            )),
        }
    }

    /// Compares what the turn did since the message `first` with what the
    /// person asked; `true` when the turn goes on to correct it. `looks`
    /// were already made.
    async fn check_request(
        &mut self,
        llm: &Llm,
        first: Option<&str>,
        looks: u32,
        usage: &mut TurnUsage,
    ) -> Result<bool, ErrorInfo> {
        let messages = &self.conversation.messages;
        // A compaction may have replaced the first message.
        let from = first
            .and_then(|first| messages.iter().position(|message| message.id == first))
            .unwrap_or(0);
        let work: Vec<(i64, Message)> = self
            .seqs
            .iter()
            .copied()
            .zip(messages.iter().cloned())
            .skip(from)
            .collect();
        let promises = crate::promise::render(self.store, self.session, None).await?;
        let checker = self.checker.clone();
        let asked = crate::request_check::Asked {
            conversation: &self.conversation,
            promises,
            rules: self.rules.as_deref(),
            work: &work,
            gone: self.gone.as_ref().map_or(&[], |watch| watch.gone()),
        };
        let checker = checker.as_deref().unwrap_or(llm);
        let found = crate::request_check::check(checker, &asked, usage).await;
        let (told, redo) = match found {
            Ok(differences) if differences.is_empty() => return Ok(false),
            Ok(differences) => {
                let redo = looks + 1 < crate::request_check::LOOKS;
                let state = if redo { "redo" } else { "left" };
                if redo {
                    let note = crate::request_check::note(&differences);
                    self.record(vec![harness_note(crate::request_check::KIND, note)])
                        .await?;
                }
                (
                    serde_json::json!({ "state": state, "differences": differences }),
                    redo,
                )
            }
            Err(error) => (
                serde_json::json!({ "state": "failed", "error": error }),
                false,
            ),
        };
        let _ = self.events.send(TurnEvent::RequestCheck(told)).await;
        Ok(redo)
    }

    /// Why only the person lets the call run whatever the mode: nothing
    /// confines the commands it runs, or leads to.
    fn unconfined(&self, name: &str, arguments: &str) -> Option<&'static str> {
        if unconfined(crate::sandbox::AVAILABLE, self.store, name, arguments) {
            return Some("commands on a phone run without a sandbox");
        }
        if crate::sandbox::AVAILABLE {
            return None;
        }
        if name == crate::plugins::INSTALL {
            return Some("a plugin can run programs, and a phone has no sandbox");
        }
        let places =
            agent_tools::access::Places::of(self.store, self.session, self.folder.as_deref());
        agent_tools::access::changes_own_files(name, arguments, &places)
            .then_some("it changes inocode's own files, which can name programs to run")
    }

    /// Why a call needs approval in this mode, if it does; `asked_rules`
    /// are the `ask` rules it met.
    fn needs(&self, name: &str, arguments: &str, asked_rules: bool) -> Option<Need> {
        let person = |reason: String| {
            Some(Need {
                reason,
                person: true,
            })
        };
        let review = |reason: String| {
            Some(Need {
                reason,
                person: false,
            })
        };
        if self.plan && plan_asks(name, arguments) {
            return person(crate::plan_mode::ASKS.into());
        }
        let command = (name == shell::SHELL)
            .then(|| shell::shell_arguments(arguments))
            .flatten();
        if asked_rules {
            return Some(Need {
                reason: "it falls under a project rule that asks first".into(),
                // The camera, the microphone and plugin installs are never
                // left to the reviewer.
                person: matches!(
                    name,
                    crate::camera::CAMERA | crate::audio::AUDIO | crate::plugins::INSTALL
                ),
            });
        }
        if name == crate::plugins::INSTALL {
            return person("plugins are installed only with the person's approval".into());
        }
        if name == crate::camera::CAMERA && crate::camera::takes_pictures(arguments) {
            return person("photos and videos are taken only with the person's approval".into());
        }
        if name == crate::audio::AUDIO && crate::audio::records(arguments) {
            return person("sound is recorded only with the person's approval".into());
        }
        if self.sandboxed() && command.as_ref().is_some_and(|c| c.outside_sandbox) {
            return review("it asks to run outside the sandbox".into());
        }
        if crate::machines::leaves_sandbox(name, arguments) {
            return review("it asks to run outside the other machine's sandbox".into());
        }
        let places =
            agent_tools::access::Places::of(self.store, self.session, self.folder.as_deref());
        if let Some(outside) = agent_tools::access::outside(name, arguments, &places) {
            match self.mode {
                _ if outside.writes || outside.secret => return person(outside.describe()),
                Mode::Ask => return person(outside.describe()),
                Mode::Auto => return review(outside.describe()),
                Mode::OnRequest | Mode::Full => {}
            }
        }
        if self.mode != Mode::Full {
            let secrets =
                agent_tools::access::secrets_read(name, arguments, self.folder.as_deref());
            if !secrets.is_empty() {
                return person(format!(
                    "it reads a file that holds secrets ({}), and what is in it is sent to the \
                     model",
                    secrets.join(", ")
                ));
            }
        }
        if self.mode != Mode::Full && crate::schedule::sets_up(name, arguments) {
            return person("it sets up work that later runs by itself".into());
        }
        let Effects {
            reads,
            mcp,
            types,
            elsewhere,
            acts,
            changes,
            sends,
        } = effects(name, arguments);
        let deletes = match &command {
            Some(command) => shell::deletes(&command.command),
            None => crate::machines::command(name, arguments).is_some_and(|c| shell::deletes(&c)),
        };
        if self.mode == Mode::OnRequest && deletes {
            return person(
                "it deletes or discards files or history, which cannot be undone".into(),
            );
        }
        match self.mode {
            Mode::Ask if changes => person("every change waits for the person in this mode".into()),
            Mode::Ask if sends => {
                person("what is sent out waits for the person in this mode".into())
            }
            Mode::Auto if mcp => review("calls to MCP tools are reviewed in this mode".into()),
            Mode::Auto if name == shell::SHELL && !reads => {
                review("commands that change something are reviewed in this mode".into())
            }
            Mode::Auto if elsewhere => {
                review("work on another machine is reviewed in this mode".into())
            }
            Mode::Auto if acts => {
                review("what is done in another app is reviewed in this mode".into())
            }
            Mode::Auto if types => {
                review("input to a running command is reviewed in this mode".into())
            }
            Mode::Auto if sends => review("what is sent out is reviewed in this mode".into()),
            _ => None,
        }
    }

    /// Asks the person whether the call may run, or in the `auto` mode has
    /// it reviewed; a call the person allowed before in this thread or its
    /// project runs without asking. `None` lets the call run.
    async fn approval(
        &mut self,
        llm: &Llm,
        pending: &Body,
        name: &str,
        arguments: &str,
        asked_rules: Vec<NoteId>,
        usage: &mut TurnUsage,
    ) -> Option<Answer> {
        let Need { mut reason, person } = self.needs(name, arguments, !asked_rules.is_empty())?;
        if self.allowed_before(name, arguments).await {
            for rule in &asked_rules {
                self.record_allowed(*rule, Actor::Person, name).await;
            }
            return None;
        }
        if name == crate::plugins::INSTALL {
            reason.push_str(&crate::plugins::preview(self.store, arguments).await);
        }
        if self.mode == Mode::Auto && !person {
            if self.denials.0 >= DENIALS_IN_A_ROW || self.denials.1 >= DENIALS_PER_TURN {
                let reason = "the reviewer refused too many calls in this turn".to_string();
                return self
                    .ask_person(name, arguments, asked_rules, reason, true)
                    .await;
            }
            let mut seen = self.conversation.messages.clone();
            seen.push(Message {
                id: "pending".to_string(),
                body: pending.clone(),
            });
            let seen = Conversation {
                system: None,
                messages: seen,
            };
            let (verdict, spent) = crate::review::review(
                llm,
                self.reviewer.as_deref().unwrap_or(llm),
                &seen,
                self.folder.as_deref(),
                self.rules.as_deref(),
                name,
                arguments,
            )
            .await;
            if let Some(spent) = spent {
                usage.add(spent.as_ref().and_then(|record| record.usage));
                usage.records.extend(spent);
            }
            return match verdict {
                crate::review::Verdict::Allow => {
                    self.decided = Some(Decided::new(By::Reviewer, true, reason));
                    self.denials.0 = 0;
                    for rule in &asked_rules {
                        self.record_allowed(*rule, Actor::Harness, name).await;
                    }
                    None
                }
                crate::review::Verdict::Deny(why) if self.answers_a_denial().await => {
                    let reason = format!(
                        "the reviewer refused it ({why}); you wrote after its last refusal, so \
                         you decide"
                    );
                    self.ask_person(name, arguments, asked_rules, reason, true)
                        .await
                }
                crate::review::Verdict::Deny(why) => {
                    self.denials.0 += 1;
                    self.denials.1 += 1;
                    self.keep_denial(name, arguments, &why).await;
                    self.decided = Some(Decided::new(By::Reviewer, false, why.as_str()));
                    Some((
                        format!(
                            "Denied by the reviewer: {why}. It was not run. {REVIEWER_REFUSED}"
                        ),
                        true,
                    ))
                }
                crate::review::Verdict::Unavailable(why) => {
                    let reason = format!("the reviewer could not decide ({why})");
                    self.ask_person(name, arguments, asked_rules, reason, true)
                        .await
                }
            };
        }
        self.ask_person(name, arguments, asked_rules, reason, true)
            .await
    }

    /// Adds the call just answered to the history of operations: every call
    /// something decided on, and of the others those that change something
    /// or send something out.
    async fn record_operation(&mut self, name: &str, arguments: &str, is_error: bool) {
        let decided = match self.decided.take() {
            Some(decided) => decided,
            None if effects(name, arguments).any() => {
                Decided::new(By::Mode, true, self.mode.as_str())
            }
            None => return,
        };
        let outcome = match (decided.allowed, is_error) {
            (false, _) => "refused",
            (true, true) => "failed",
            (true, false) => "done",
        };
        let target = guarded_target(arguments);
        self.keep_operation(name, &target, outcome, decided).await;
    }

    async fn keep_operation(
        &mut self,
        name: &str,
        target: &str,
        outcome: &'static str,
        decided: Decided,
    ) {
        if let Err(error) = self
            .store
            .record_operation(self.session, name, target, outcome, decided)
            .await
        {
            self.warnings.push(format!(
                "a {name} call is missing from the history of operations: {}",
                error.message
            ));
        }
    }

    /// Whether the person's last message came after a refusal of the
    /// reviewer. The person then decides instead of being refused again
    /// (docs/evidence/person-over-reviewer.md).
    async fn answers_a_denial(&mut self) -> bool {
        match self.store.answered_a_denial(self.session).await {
            Ok(answers) => answers,
            Err(error) => {
                self.warnings.push(format!(
                    "whether the person wrote after a refusal could not be read: {}",
                    error.message
                ));
                true
            }
        }
    }

    /// Keeps a call the reviewer refused, so the person can allow it after
    /// all, and tells the screens (docs/evidence/gui-thread-features.md).
    async fn keep_denial(&mut self, name: &str, arguments: &str, why: &str) {
        match self
            .store
            .add_denial(self.session, name, arguments, why)
            .await
        {
            Ok(id) => {
                let arguments = serde_json::from_str(arguments)
                    .unwrap_or_else(|_| serde_json::Value::String(arguments.to_string()));
                let _ = self
                    .events
                    .send(TurnEvent::ReviewDenied(serde_json::json!({
                        "threadId": self.session.0.to_string(),
                        "reviewId": id.to_string(),
                        "review": {"status": "denied", "rationale": why},
                        "action": {"tool": name, "arguments": arguments},
                    })))
                    .await;
            }
            Err(error) => self.warnings.push(format!(
                "the call the reviewer refused was not kept for the person to allow: {}",
                error.message
            )),
        }
    }

    /// Whether the person allowed calls of `name` with these arguments
    /// from now on, in this thread or in its project. A failed lookup is
    /// reported and the person is asked.
    async fn allowed_before(&mut self, name: &str, arguments: &str) -> bool {
        match self
            .store
            .allowances(self.session, self.project, name)
            .await
        {
            Ok(allowed) => {
                let found = allowed
                    .iter()
                    .any(|allowed| same_arguments(allowed, arguments));
                if found {
                    self.decided = Some(Decided::new(By::Earlier, true, ""));
                }
                found
            }
            Err(error) => {
                self.warnings.push(format!(
                    "the calls the person allowed before could not be read: {}",
                    error.message
                ));
                false
            }
        }
    }

    /// Asks the person, once in the first turn of a thread imported from
    /// another harness, whether lessons and rules are to be drawn from it
    /// (docs/evidence/harness-import.md). An accepted answer may name the
    /// model in `content.model`.
    async fn ask_extraction(&mut self) -> Result<(), Ending> {
        if self.extraction_asked {
            return Ok(());
        }
        self.extraction_asked = true;
        let imported = match self.store.import_of(self.session).await {
            Ok(Some(imported)) => imported,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.warnings.push(format!(
                    "whether to draw lessons from this imported thread was not asked: {}",
                    error.message
                ));
                return Ok(());
            }
        };
        if imported.extraction != crate::store_imports::Extraction::Undecided {
            return Ok(());
        }
        let question = serde_json::json!({
            "mode": APPROVAL_MODE,
            "tool": "extract_lessons",
            "arguments": serde_json::json!({ "source": imported.source }).to_string(),
            "reason": "This thread was imported from another tool. Draw the lessons of what went \
                       wrong in it and the rules the person gave in it, as candidates to review? \
                       It uses tokens of the thread's model, or of the model given as \
                       content.model (provider/model).",
            "rules": [],
        });
        let answer = match self.put_to_person(question).await {
            Heard::Answer(answer) => answer,
            Heard::Nobody => return Ok(()),
            Heard::Stopped => return Err(Ending::Interrupted),
        };
        self.extraction = Some(crate::history_lessons::Choice {
            extract: answer.get("action").and_then(serde_json::Value::as_str) == Some("accept"),
            model: answer
                .get("content")
                .and_then(|content| content.get("model"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string),
        });
        Ok(())
    }

    /// Asks the person, once for each content of the project's
    /// `.inocode/mcp.json`, whether its servers may start: they run
    /// programs the project names (docs/evidence/mcp-client.md). Asked in
    /// every mode; the answer is kept, and only a stopped turn ends here.
    async fn allow_project_mcp(&mut self) -> Result<(), Ending> {
        use crate::mcp::trust;
        let Some(folder) = self.folder.clone() else {
            return Ok(());
        };
        let Some((text, servers)) = trust::servers(&folder) else {
            return Ok(());
        };
        if trust::answered(self.store, &folder, &text) != trust::Answered::Not
            || self.project_mcp_asked.as_deref() == Some(text.as_str())
        {
            return Ok(());
        }
        self.project_mcp_asked = Some(text.clone());
        let question = serde_json::json!({
            "mode": APPROVAL_MODE,
            "tool": "project_mcp_servers",
            "arguments": serde_json::Value::Object(servers).to_string(),
            "reason": format!(
                "{} starts these MCP servers, which run the programs it names, for this \
                 project's threads",
                trust::file(&folder).display()
            ),
            "rules": [],
        });
        let allowed = match self.put_to_person(question).await {
            Heard::Answer(answer) => {
                answer.get("action").and_then(serde_json::Value::as_str) == Some("accept")
            }
            Heard::Nobody => return Ok(()),
            Heard::Stopped => return Err(Ending::Interrupted),
        };
        let decided = Decided {
            place: self.answered_from.take(),
            scope: allowed.then_some("project"),
            ..Decided::new(By::Person, allowed, "")
        };
        let outcome = if allowed { "done" } else { "refused" };
        let target = trust::file(&folder).display().to_string();
        self.keep_operation("project_mcp_servers", &target, outcome, decided)
            .await;
        if let Err(error) = trust::answer(self.store, &folder, &text, allowed) {
            self.warnings.push(format!(
                "the answer on the project's MCP servers was not kept: {error}"
            ));
        }
        Ok(())
    }

    /// Asks the person whether the call may run, as an `elicitation` event
    /// answered with `turn/answer`, and waits for the answer for as long as
    /// the turn runs. `None` lets the call run. The `ask` rules it met are
    /// recorded as allowed by the person when it runs. A hook can answer for
    /// the person only when `hook_may_allow`.
    async fn ask_person(
        &mut self,
        name: &str,
        arguments: &str,
        rules: Vec<NoteId>,
        reason: String,
        hook_may_allow: bool,
    ) -> Option<Answer> {
        let tool_input = hook_input(arguments);
        let decided = self
            .hook(
                "PermissionRequest",
                Some(name),
                serde_json::json!({"tool_name": name, "tool_input": tool_input}),
            )
            .await;
        match decided.permission {
            Some((decision, _)) if decision == "allow" && hook_may_allow => {
                self.decided = Some(Decided::new(By::Hook, true, reason));
                return None;
            }
            Some((decision, why)) if decision == "deny" => {
                self.decided = Some(Decided::new(By::Hook, false, reason));
                return Some((
                    format!(
                        "Denied by a hook: {}. It was not run. Do not retry it or work around \
                         the refusal.",
                        why.unwrap_or_else(|| "no reason given".to_string())
                    ),
                    true,
                ));
            }
            _ => {}
        }
        let titles = self.titles(&rules).await;
        let question = serde_json::json!({
            "mode": APPROVAL_MODE,
            "tool": name,
            "arguments": arguments,
            "reason": reason,
            "rules": titles,
        });
        self.decided = Some(Decided::new(By::Nobody, false, reason.as_str()));
        let answer = match self.put_to_person(question).await {
            Heard::Answer(answer) => answer,
            Heard::Nobody => {
                return Some((
                    format!(
                        "Not run: it needs the person's approval ({reason}), and nobody could \
                         be asked. Go on with work that does not depend on it."
                    ),
                    true,
                ))
            }
            Heard::Stopped => {
                return Some((
                    "Not run: the turn was stopped before the person answered.".to_string(),
                    true,
                ))
            }
        };
        let accepted = answer.get("action").and_then(serde_json::Value::as_str) == Some("accept");
        let scope = Scope::of(answer.get("content")).unwrap_or(Scope::Once);
        self.decided = Some(Decided {
            scope: accepted.then_some(match scope {
                Scope::Once => "once",
                Scope::Thread => "thread",
                Scope::Project => "project",
            }),
            place: self.answered_from.take(),
            ..Decided::new(By::Person, accepted, reason)
        });
        if !accepted {
            return Some((
                "Denied by the person. It was not run. Do not retry it or work around the \
                 refusal unless they tell you to later; go on with other work, or if this exact \
                 action is essential, say so to the person."
                    .to_string(),
                true,
            ));
        }
        let project = match scope {
            Scope::Once => None,
            Scope::Thread => Some(None),
            // A thread outside any project keeps the allowance to itself.
            Scope::Project => Some(self.project),
        };
        if let Some(project) = project {
            if let Err(error) = self
                .store
                .allow(self.session, project, name, arguments)
                .await
            {
                self.warnings.push(format!(
                    "the person's approval of later {name} calls could not be saved, so they \
                     will be asked again: {}",
                    error.message
                ));
            }
        }
        for rule in &rules {
            self.record_allowed(*rule, Actor::Person, name).await;
        }
        None
    }

    /// Shows `question` to the person as an `elicitation` event, with its
    /// `id` added, answered with `turn/answer`, and waits for the answer for
    /// as long as the turn runs.
    async fn put_to_person(&mut self, mut question: serde_json::Value) -> Heard {
        let kind = match question["mode"].as_str() {
            Some(APPROVAL_MODE) => "permission_prompt",
            _ => "elicitation_dialog",
        };
        let message = match question["tool"].as_str() {
            Some(tool) => format!("inocode needs your permission to use {tool}"),
            None => "inocode is waiting for your answer".to_string(),
        };
        self.hook(
            "Notification",
            Some(kind),
            serde_json::json!({"message": message, "notification_type": kind}),
        )
        .await;
        let (id, answer) = self.store.wait_elicitation(self.session);
        question["id"] = serde_json::json!(id);
        self.store.describe_elicitation(id, question.clone());
        if self
            .events
            .send(TurnEvent::Elicitation(question))
            .await
            .is_err()
        {
            self.store.forget_elicitation(id);
            return Heard::Nobody;
        }
        let mut cancel = self.cancel.clone();
        let answer = tokio::select! {
            answer = answer => answer.ok(),
            () = cancelled(&mut cancel) => None,
        };
        self.store.forget_elicitation(id);
        self.answered_from = self.store.take_place(id);
        let _ = self.events.send(TurnEvent::Answered(id)).await;
        answer.map_or(Heard::Stopped, Heard::Answer)
    }

    /// An `exit_plan` call: shows the plan to the person. Approved, plan
    /// mode ends for the thread and the model implements the plan in the
    /// same turn; declined, plan mode stays and the model gets the
    /// person's feedback.
    async fn exit_plan(&mut self, arguments: &str) -> Answer {
        let plan = match crate::plan_mode::plan(arguments) {
            Ok(plan) => plan,
            Err(message) => return (message, true),
        };
        let question = serde_json::json!({
            "mode": crate::plan_mode::PLAN_MODE,
            "plan": plan,
        });
        let answer = match self.put_to_person(question).await {
            Heard::Answer(answer) => answer,
            Heard::Nobody => {
                return (
                    "The plan could not be shown: nobody could be asked. Plan mode stays on; \
                     end your answer with the plan, so the person can read it."
                        .to_string(),
                    true,
                )
            }
            Heard::Stopped => {
                return (
                    "The turn was stopped before the person answered.".to_string(),
                    true,
                )
            }
        };
        let accepted = answer.get("action").and_then(serde_json::Value::as_str) == Some("accept");
        self.decided = Some(Decided {
            place: self.answered_from.take(),
            ..Decided::new(By::Person, accepted, "")
        });
        if accepted {
            if let Err(error) = crate::plan_mode::set(self.store, self.session, false).await {
                return (
                    format!(
                        "The person approved the plan, but plan mode could not be turned off \
                         ({}). Tell the person.",
                        error.message
                    ),
                    true,
                );
            }
            self.plan = false;
            let _ = self.events.send(TurnEvent::PlanMode(false)).await;
            return (
                "The person approved the plan. Plan mode is off: implement the plan now."
                    .to_string(),
                false,
            );
        }
        let feedback = answer
            .get("content")
            .and_then(|content| content.get("feedback"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|feedback| !feedback.is_empty());
        let text = match feedback {
            Some(feedback) => format!(
                "The person did not approve the plan; plan mode stays on. Their feedback:\n\
                 {feedback}\n\
                 Revise the plan, investigating more if needed, and present it again with \
                 exit_plan."
            ),
            None => "The person did not approve the plan and gave no feedback; plan mode stays \
                     on. Revise the plan and present it again with exit_plan, or end your \
                     answer and ask the person what to change."
                .to_string(),
        };
        (text, false)
    }

    /// Has the colleague advise on the steps since its last advice, and
    /// adds the advice to the thread. A colleague that cannot be asked is
    /// reported and the work goes on without it.
    async fn ask_colleague(
        &mut self,
        call: crate::colleague::Call,
        cancel: &mut watch::Receiver<bool>,
        usage: &mut TurnUsage,
    ) -> Result<(), ErrorInfo> {
        let sign = match &call {
            crate::colleague::Call::Colleague(sign) | crate::colleague::Call::Person(sign) => sign,
        };
        crate::team::advisor_event(self.store, self.session, sign.event(), self.tuning.metrics)
            .await;
        match call {
            crate::colleague::Call::Colleague(sign) => {
                let from = self.advised_from.min(self.conversation.messages.len());
                let asked = crate::colleague::about_steps(
                    &self.request,
                    &self.conversation.messages[from..],
                    self.last_advice.as_deref(),
                    &sign,
                );
                if let Some(advice) = self.hear_colleague(asked, cancel, usage).await? {
                    self.last_advice = Some(advice);
                }
            }
            crate::colleague::Call::Person(sign) => {
                let question = format!(
                    "The work still looks stuck after {} rounds of the colleague's advice \
                     in this turn. {} How should it go on?",
                    crate::colleague::ADVICE_PER_TURN,
                    sign.hint()
                );
                self.escalate(&question, &["Keep going", "Stop and wait for my direction"])
                    .await?;
            }
        }
        Ok(())
    }

    /// Asks the colleague and adds its advice to the thread; the advice, or
    /// `None` when the colleague could not be asked, which is reported and
    /// the work goes on without it.
    async fn hear_colleague(
        &mut self,
        asked: (String, String),
        cancel: &mut watch::Receiver<bool>,
        usage: &mut TurnUsage,
    ) -> Result<Option<String>, ErrorInfo> {
        let Some(colleague) = self.colleague.clone() else {
            return Ok(None);
        };
        match crate::colleague::advise(&colleague, asked, cancel, usage).await {
            Ok((message, advice)) => {
                let event = serde_json::json!({
                    "kind": "advice", "model": colleague.model(), "text": advice,
                });
                crate::team::advisor_event(self.store, self.session, event, self.tuning.metrics)
                    .await;
                self.record(vec![message]).await?;
                self.advised_from = self.conversation.messages.len();
                Ok(Some(advice))
            }
            Err(error) => {
                let event = serde_json::json!({ "kind": "error", "text": error });
                crate::team::advisor_event(self.store, self.session, event, self.tuning.metrics)
                    .await;
                self.warnings
                    .push(format!("the colleague could not be asked: {error}"));
                Ok(None)
            }
        }
    }

    /// Puts a question to the person: it is added to the thread, so the
    /// model knows and the person can reply to it, and reported when the
    /// turn ends with the questions of `ask`.
    async fn escalate(&mut self, question: &str, options: &[&str]) -> Result<(), ErrorInfo> {
        // A goal runs without asking the person; its limits stop it instead.
        // A member's run cannot ask the person; the lead reads its report.
        if self.goal_active() || self.budget.is_some() {
            return Ok(());
        }
        let note = format!(
            "The harness asked the person how to go on: {question} Their answer comes in a \
             later message. Go on with work that does not depend on it; if none is left, end \
             your answer and say what you are waiting for."
        );
        self.record(vec![harness_note(ESCALATION_KIND, note)])
            .await?;
        let options: Vec<serde_json::Value> = options
            .iter()
            .map(|label| serde_json::json!({ "label": label }))
            .collect();
        self.escalations.push(Asked {
            seq: self.seqs.last().copied(),
            questions: serde_json::json!([{
                "question": question,
                "kind": "choose_one",
                "options": options
            }]),
        });
        Ok(())
    }

    /// At the start of a turn: when the issue this thread works on was left
    /// unfinished by the last turns, the colleague is asked about it, or,
    /// after its advice did not help either, the person.
    async fn check_issue(
        &mut self,
        cancel: &mut watch::Receiver<bool>,
        usage: &mut TurnUsage,
    ) -> Result<(), ErrorInfo> {
        use crate::colleague::{ISSUE_ADVICE, UNFINISHED, UNFINISHED_TURNS};
        if self.colleague.is_none() {
            return Ok(());
        }
        let Some(id) = self.store.current_issue(self.session).await? else {
            return Ok(());
        };
        let Some((issue, body)) = self.store.issue(self.project, id).await? else {
            return Ok(());
        };
        let events = self.store.events(id).await?;
        let started = events
            .iter()
            .rposition(|event| event.event == "in_progress")
            .map_or(0, |index| index + 1);
        let since = events
            .iter()
            .rposition(|event| {
                matches!(
                    event.event.as_str(),
                    "in_progress" | "advised" | "escalated"
                )
            })
            .map_or(0, |index| index + 1);
        let unfinished: Vec<String> = events[since..]
            .iter()
            .filter(|event| event.event == UNFINISHED)
            .map(|event| event.detail.clone())
            .collect();
        if unfinished.len() < UNFINISHED_TURNS {
            return Ok(());
        }
        let advice: Vec<&str> = events[started..]
            .iter()
            .filter(|event| event.event == "advised")
            .map(|event| event.detail.as_str())
            .collect();
        let at = Some(crate::rules::At {
            session: self.session,
            seq: self.seqs.last().copied().unwrap_or(0),
        });
        if advice.len() >= ISSUE_ADVICE {
            let question = format!(
                "Issue #{} \"{}\" is still unfinished after {} rounds of the colleague's \
                 advice and {} more turns. How should it go on?",
                id.0,
                issue.title,
                advice.len(),
                unfinished.len()
            );
            self.escalate(
                &question,
                &[
                    "Keep working on it",
                    "Set it aside",
                    "Wait for my direction",
                ],
            )
            .await?;
            self.store
                .record(id, "escalated", crate::rules::Actor::Harness, at, "")
                .await?;
            return Ok(());
        }
        let asked = crate::colleague::about_issue(
            &self.request,
            &format!("#{} {}\n{body}", id.0, issue.title),
            &unfinished,
            advice.last().copied(),
        );
        if let Some(given) = self.hear_colleague(asked, cancel, usage).await? {
            self.store
                .record(id, "advised", crate::rules::Actor::Harness, at, &given)
                .await?;
        }
        Ok(())
    }

    /// At the end of a turn: when the issue this thread works on is still
    /// unfinished, the harness records the turn as an unfinished attempt,
    /// with how it ended.
    async fn record_attempt(&mut self, ending: &Ending) {
        let Ok(Some(id)) = self.store.current_issue(self.session).await else {
            return;
        };
        let said: String = self
            .conversation
            .messages
            .iter()
            .rev()
            .find_map(|message| match &message.body {
                Body::Assistant { parts, .. } => {
                    let text: String = parts
                        .iter()
                        .filter_map(|part| match part {
                            AssistantPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    (!text.trim().is_empty()).then_some(text)
                }
                _ => None,
            })
            .unwrap_or_default();
        let said: String = said.trim().chars().take(ATTEMPT_CHARS).collect();
        let detail = format!("The turn ended ({}). Last words: {said}", ending.as_str());
        let at = Some(crate::rules::At {
            session: self.session,
            seq: self.seqs.last().copied().unwrap_or(0),
        });
        let recorded = self
            .store
            .record(
                id,
                crate::colleague::UNFINISHED,
                crate::rules::Actor::Harness,
                at,
                &detail,
            )
            .await;
        if let Err(error) = recorded {
            self.warnings.push(format!(
                "the unfinished turn was not recorded on its issue: {}",
                error.message
            ));
        }
    }

    fn goal_active(&self) -> bool {
        self.goal.as_ref().is_some_and(crate::goal::Goal::is_active)
    }

    /// Runs `event`'s hooks; shows what they say to the person, and keeps a
    /// request to stop.
    async fn hook(
        &mut self,
        event: &str,
        target: Option<&str>,
        input: serde_json::Value,
    ) -> crate::hooks::Said {
        if !self.hooks.has(event) {
            return Default::default();
        }
        let said = self.hooks.run(event, target, input).await;
        for text in &said.messages {
            let _ = self
                .events
                .send(TurnEvent::Hook {
                    event: event.to_string(),
                    text: text.clone(),
                })
                .await;
        }
        if let Some(stop) = &said.stop {
            self.hook_stop.get_or_insert_with(|| stop.clone());
        }
        said
    }

    /// What hooks said for the model, as a message of the harness.
    fn hook_note(event: &str, context: &[String]) -> Option<Body> {
        (!context.is_empty()).then(|| {
            harness_note(
                HOOK_KIND,
                format!("A {event} hook adds:\n{}", context.join("\n\n")),
            )
        })
    }

    /// Runs the person's command and words its end as the person's
    /// message; `true` when the turn was stopped while it ran.
    async fn run_for_person(
        &mut self,
        command: &str,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(String, bool), ErrorInfo> {
        let place = crate::shell::Place {
            session: self.session,
            folder: self.folder.as_deref(),
            logs: self.store.files_folder().join("logs"),
            cancel: cancel.clone(),
            sandboxed: false,
            programs: crate::plugins::programs(self.store),
            activity: self.store.activity(),
        };
        let job = crate::shell::PersonJob::start(place, command)
            .map_err(|message| ErrorInfo::new("shell_failed", message))?;
        let _ = self.events.send(TurnEvent::ShellStarted(job.id())).await;
        let (ended, stopped) = job.finish(cancel.clone()).await;
        let mut text = format!(
            "I ran this command myself in the project folder, outside the sandbox:\n$ {command}\n{ended}"
        );
        if stopped {
            text.push_str("\nI stopped it before it ended.");
        }
        Ok((text, stopped))
    }

    /// Reports each request recorded since the last report.
    async fn report_usage(&mut self, llm: &Llm, usage: &TurnUsage) {
        if self.reported >= usage.records.len() {
            return;
        }
        let window = llm.context_window().await;
        for record in &usage.records[self.reported..] {
            if record.purpose == "turn" {
                if let Some(measured) = record.usage {
                    self.context_used = Some(measured.input);
                }
            }
            let report = UsageReport::new(record, usage, self.context_used, window);
            let _ = self.events.send(TurnEvent::Usage(report)).await;
        }
        self.reported = usage.records.len();
    }

    /// Sends what is left of the task by the estimate, from what it used
    /// so far. Nothing is sent without past tasks to go by.
    async fn send_estimate(&self, usage: &TurnUsage) {
        let Some((forecast, before, started)) = &self.forecast else {
            return;
        };
        if !forecast.has_history() {
            return;
        }
        let used = before + usage.input + usage.output;
        let estimate = forecast.remaining(used, started.elapsed().as_millis() as u64);
        let _ = self.events.send(TurnEvent::Estimate(estimate)).await;
    }

    /// Keeps the working model's claim for the next check; deciding is the
    /// checker's.
    async fn claim(&mut self, arguments: &str) -> Answer {
        let claim = match crate::goal::claim(arguments) {
            Ok(claim) => claim,
            Err(error) => return (error, true),
        };
        let goal = match crate::goal::load(self.store, self.session).await {
            Ok(Some(goal)) if goal.is_active() => goal,
            Ok(_) => return ("This thread has no active goal.".to_string(), true),
            Err(error) => return (error.message, true),
        };
        let goal = crate::goal::Goal {
            claim: Some(claim),
            ..goal
        };
        if let Err(error) = crate::goal::save(self.store, self.session, &goal).await {
            return (error.message, true);
        }
        self.goal = Some(goal);
        (
            "Recorded as a claim. End your answer; the checker decides from the evidence."
                .to_string(),
            false,
        )
    }

    /// After a step of work under an active goal: stops the goal when the
    /// tokens since its last check use up its budget, so a long answer does
    /// not run past it. `true` when the goal was stopped.
    async fn charge_goal(&mut self, usage: &TurnUsage) -> Result<bool, ErrorInfo> {
        let spent = (usage.input + usage.output).saturating_sub(self.goal_mark);
        let Some(mut goal) = crate::goal::load(self.store, self.session)
            .await?
            .filter(crate::goal::Goal::is_active)
        else {
            return Ok(false);
        };
        let Some(text) = crate::goal::charge(&mut goal, spent) else {
            return Ok(false);
        };
        self.goal_mark = usage.input + usage.output;
        crate::goal::save(self.store, self.session, &goal).await?;
        self.goal = Some(goal);
        self.record(vec![harness_note(crate::goal::GOAL_KIND, text)])
            .await?;
        Ok(true)
    }

    /// After the model ended its answer with a goal active: has the checker
    /// judge it and records what follows. `true` when the turn goes on.
    async fn pursue(&mut self, llm: &Llm, usage: &mut TurnUsage) -> Result<bool, ErrorInfo> {
        // Read again: the person may have stopped or replaced the goal.
        let goal = crate::goal::load(self.store, self.session).await?;
        let Some(mut goal) = goal.filter(crate::goal::Goal::is_active) else {
            self.goal = None;
            return Ok(false);
        };
        let work: Vec<(i64, Message)> = self
            .seqs
            .iter()
            .copied()
            .zip(&self.conversation.messages)
            .filter(|(seq, _)| *seq >= goal.from_seq)
            .map(|(seq, message)| (seq, message.clone()))
            .collect();
        let checker = self.checker.clone();
        let context = agent_tools::Context {
            store: self.store,
            session: self.session,
            project: self.project,
            rules: self.rules.as_deref(),
            folder: self.folder.as_deref(),
            cancel: self.cancel.clone(),
            sandboxed: self.sandboxed(),
            seq: self.next_seq,
            history: None,
            events: None,
            call_id: None,
            shown: &self.shown,
            tuning: self.tuning,
            sampling: None,
        };
        let checked = Box::pin(crate::goal::check(
            checker.as_deref().unwrap_or(llm),
            &context,
            &goal,
            &work,
            usage,
        ))
        .await;
        // Read again: the person may have stopped or replaced the goal while
        // it was checked, and the finding is about the goal as it was.
        let current = crate::goal::load(self.store, self.session).await?;
        match current {
            Some(now) if now.is_active() && now.same_goal(&goal) => goal = now,
            current => {
                self.goal = current;
                self.record(vec![harness_note(
                    crate::goal::GOAL_KIND,
                    "The goal was stopped or replaced while it was checked; the check's \
                         finding was not applied."
                        .to_string(),
                )])
                .await?;
                return Ok(false);
            }
        }
        let spent = (usage.input + usage.output).saturating_sub(self.goal_mark);
        self.goal_mark = usage.input + usage.output;
        let (text, goes_on) = match checked {
            Ok(verdict) => {
                let after = crate::goal::apply(&mut goal, verdict, self.goal_calls > 0, spent);
                self.goal_calls = 0;
                crate::goal::save(self.store, self.session, &goal).await?;
                match after {
                    crate::goal::After::Continue(text) => (text, true),
                    crate::goal::After::End(text) => (text, false),
                }
            }
            Err(why) => {
                goal.tokens = goal.tokens.saturating_add(spent);
                crate::goal::save(self.store, self.session, &goal).await?;
                (
                    format!("The checker could not decide ({why}); the goal stays active."),
                    false,
                )
            }
        };
        self.goal = Some(goal);
        self.record(vec![harness_note(crate::goal::GOAL_KIND, text)])
            .await?;
        Ok(goes_on)
    }

    /// The stored position of the answer to call `call`.
    fn seq_of_result(&self, call: &str) -> Option<i64> {
        self.conversation
            .messages
            .iter()
            .zip(&self.seqs)
            .find(|(message, _)| {
                matches!(&message.body, Body::ToolResult { call_id, .. } if call_id == call)
            })
            .map(|(_, seq)| *seq)
    }

    async fn titles(&self, rules: &[NoteId]) -> Vec<String> {
        let mut titles = Vec::with_capacity(rules.len());
        for rule in rules {
            let title = match self.store.note(*rule).await {
                Ok(Some(note)) => note.title,
                _ => format!("rule {}", rule.0),
            };
            titles.push(title);
        }
        titles
    }

    /// The answer to a call the project's must rules blocked: each rule's
    /// title with its words as written, and, when a rule has blocked calls
    /// before in this turn, that a way around it is not to be looked for
    /// (docs/evidence/rules-and-local-issues.md).
    async fn blocked_answer(&mut self, rules: &[NoteId]) -> String {
        let mut named = Vec::with_capacity(rules.len());
        let mut most = 0;
        for rule in rules {
            let count = self.blocked.entry(*rule).or_insert(0);
            *count += 1;
            most = most.max(*count);
            named.push(match self.store.note(*rule).await {
                Ok(Some(note)) => {
                    let words: String = note.body.chars().take(BLOCKED_WORDS_CHARS).collect();
                    let cut = if words.len() < note.body.len() {
                        " …"
                    } else {
                        ""
                    };
                    format!(
                        "\"{}\", written as: {}{cut}",
                        note.title,
                        words.trim().trim_end_matches('.')
                    )
                }
                _ => format!("rule {}", rule.0),
            });
        }
        let mut text = format!(
            "Blocked by the project rule {}. Do not retry this call or work around the rule; if \
             the task needs it, say so to the person.",
            named.join("; ")
        );
        if most > 1 {
            text.push_str(&format!(
                "\n\nThis rule has now blocked {most} calls in this turn. Stop looking for another \
                 way to do the same thing: finish what the rule allows, then tell the person what \
                 the task still needs."
            ));
        }
        text
    }

    /// Adds a warning to a failure this exact call has met before.
    fn note_repeats(&mut self, name: &str, arguments: &str, answer: Answer) -> Answer {
        let (content, is_error) = answer;
        if !is_error {
            return (content, false);
        }
        let count = self
            .failures
            .entry((name.to_string(), arguments.to_string(), content.clone()))
            .or_insert(0);
        *count += 1;
        if *count < self.tuning.same_failure_k {
            return (content, true);
        }
        let warning = format!(
            "\n\nThis exact call has now failed the same way {count} times. Do not repeat \
             it: change the approach, or report what blocks you."
        );
        (content + &warning, true)
    }

    /// Answers the `delegate` calls among `parts`, by call id, with how
    /// long each took: at the same time when [`crate::company::together`]
    /// allows it, else one after another. Each passes the project's rules
    /// first.
    async fn delegate_all(
        &mut self,
        parts: &[AssistantPart],
        usage: &mut TurnUsage,
    ) -> HashMap<String, (Answer, std::time::Duration)> {
        let calls: Vec<(&str, &str)> = parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::ToolCall {
                    call_id,
                    name,
                    arguments,
                    ..
                } if name == crate::company::DELEGATE => {
                    Some((call_id.as_str(), arguments.as_str()))
                }
                _ => None,
            })
            .collect();
        let mut answers = HashMap::new();
        if calls.is_empty() {
            return answers;
        }
        let refused = |text: &str| ((text.to_string(), true), std::time::Duration::ZERO);
        if self.plan {
            for (call, _) in calls {
                answers.insert(call.to_string(), refused(crate::plan_mode::REFUSED));
            }
            return answers;
        }
        let company = match (&self.company, self.budget) {
            (_, Some(_)) => {
                for (call, _) in calls {
                    let text = "Not run: a member cannot hand its task on; do it, or say in \
                                your report what is left.";
                    answers.insert(call.to_string(), refused(text));
                }
                return answers;
            }
            (None, None) => {
                for (call, _) in calls {
                    answers.insert(
                        call.to_string(),
                        refused("no tool named delegate is available"),
                    );
                }
                return answers;
            }
            (Some(company), None) => company.clone(),
        };
        let mut runnable = Vec::new();
        for (call, arguments) in calls {
            let checked = match self.tuning.guard {
                true => {
                    self.store
                        .check(self.project, crate::company::DELEGATE, arguments, None)
                        .await
                }
                false => Ok(Decision::Allow),
            };
            match checked {
                Ok(Decision::Allow) => runnable.push((call, arguments)),
                Ok(Decision::Block(rules)) => {
                    let text = self.blocked_answer(&rules).await;
                    answers.insert(call.to_string(), ((text, true), std::time::Duration::ZERO));
                }
                Ok(Decision::Ask(rules)) => {
                    let delegate = crate::company::DELEGATE;
                    if self.allowed_before(delegate, arguments).await {
                        for rule in &rules {
                            self.record_allowed(*rule, Actor::Person, delegate).await;
                        }
                        runnable.push((call, arguments));
                        continue;
                    }
                    let reason = "it falls under a project rule that asks first".to_string();
                    let asked = self
                        .ask_person(delegate, arguments, rules, reason, true)
                        .await;
                    self.record_operation(delegate, arguments, false).await;
                    match asked {
                        None => runnable.push((call, arguments)),
                        Some(answer) => {
                            answers.insert(call.to_string(), (answer, std::time::Duration::ZERO));
                        }
                    }
                }
                Err(error) => {
                    let text = format!("Not run: the rule check failed ({}).", error.message);
                    answers.insert(call.to_string(), ((text, true), std::time::Duration::ZERO));
                }
            }
        }
        let lead = crate::company::Lead {
            store: self.store,
            session: self.session,
            project: self.project,
            mode: self.mode,
            cancel: self.cancel.clone(),
            reviewer: self.reviewer.clone(),
            compactor: self.compactor.clone(),
            explorer: self.explorer.clone(),
            checker: self.checker.clone(),
            colleague: self.colleague.clone(),
            tuning: self.tuning,
            company,
            request: self.request.clone(),
            events: self.events.clone(),
        };
        for (call, _) in &runnable {
            self.hook(
                "SubagentStart",
                Some(crate::company::DELEGATE),
                serde_json::json!({"agent_type": crate::company::DELEGATE, "tool_use_id": call}),
            )
            .await;
        }
        if !runnable.is_empty() {
            self.keep_files().await;
        }
        let plans: Vec<(bool, Vec<String>)> = runnable
            .iter()
            .map(|(_, arguments)| crate::company::plan(arguments))
            .collect();
        let mut done = Vec::new();
        if crate::company::together(&plans) {
            let started = std::time::Instant::now();
            let runs = runnable
                .iter()
                .map(|(call, arguments)| crate::company::delegate(&lead, call, arguments));
            let finished = futures_util::future::join_all(runs).await;
            for ((call, _), delegated) in runnable.iter().zip(finished) {
                done.push((call.to_string(), delegated, started.elapsed()));
            }
        } else {
            for (call, arguments) in &runnable {
                let started = std::time::Instant::now();
                let delegated = crate::company::delegate(&lead, call, arguments).await;
                done.push((call.to_string(), delegated, started.elapsed()));
            }
        }
        let mut gone = match done.is_empty() {
            true => String::new(),
            false => self.gone_note().await,
        };
        for (call, mut delegated, took) in done {
            delegated.answer.0.push_str(&std::mem::take(&mut gone));
            self.hook(
                "SubagentStop",
                Some(crate::company::DELEGATE),
                serde_json::json!({"agent_type": crate::company::DELEGATE, "tool_use_id": call}),
            )
            .await;
            usage.add_totals(&delegated.usage);
            self.warnings.extend(delegated.warnings);
            answers.insert(call, (delegated.answer, took));
        }
        answers
    }

    /// Results for the calls of an assistant message. Calls run only when
    /// the model stopped to have them run; the calls of an answer cut at
    /// its length limit may be incomplete and are refused.
    async fn results(&mut self, llm: &Llm, body: &Body, usage: &mut TurnUsage) -> Vec<Body> {
        let Body::Assistant { stop, parts, .. } = body else {
            return Vec::new();
        };
        let stop = *stop;
        let mut delegated = match stop {
            StopReason::ToolUse | StopReason::Completed => self.delegate_all(parts, usage).await,
            _ => HashMap::new(),
        };
        let mut results = Vec::new();
        for part in parts {
            let AssistantPart::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } = part
            else {
                continue;
            };
            let answer = match stop {
                StopReason::ToolUse | StopReason::Completed => {
                    if name != crate::goal::GOAL {
                        self.goal_calls += 1;
                    }
                    let started = std::time::Instant::now();
                    let answer = match delegated.remove(call_id) {
                        Some((answer, took)) => {
                            self.tally.add(name, arguments, took);
                            answer
                        }
                        None => {
                            let answer = self
                                .answer(llm, body, call_id, name, arguments, usage)
                                .await;
                            self.tally.add(name, arguments, started.elapsed());
                            answer
                        }
                    };
                    if name == crate::ask::ASK && !answer.1 {
                        if let Ok((questions, _)) = crate::ask::check(arguments) {
                            self.asked.push((call_id.clone(), questions));
                        }
                    }
                    self.note_repeats(name, arguments, answer)
                }
                StopReason::Length => (
                    "Not run: the answer was cut off at the output limit before this call \
                     was complete."
                        .to_string(),
                    true,
                ),
                StopReason::Error | StopReason::Aborted | StopReason::Refused => continue,
            };
            let images = std::mem::take(&mut *self.shown.lock().expect("shown lock"));
            results.push(Body::ToolResult {
                call_id: call_id.clone(),
                name: name.clone(),
                content: answer.0,
                is_error: answer.1,
                images,
            });
        }
        results
    }
}

/// Drops from an answer cut at the output limit the tool call whose
/// arguments were cut mid-way: they are not JSON, so no provider would take
/// the conversation back with them in it.
fn drop_cut_calls(body: &mut Body) {
    if let Body::Assistant {
        stop: StopReason::Length,
        parts,
        ..
    } = body
    {
        parts.retain(|part| match part {
            AssistantPart::ToolCall { arguments, .. } => object_arguments(arguments),
            _ => true,
        });
    }
}

/// Whether call arguments can be sent back to every provider: none, or a
/// JSON object.
fn object_arguments(arguments: &str) -> bool {
    arguments.trim().is_empty()
        || serde_json::from_str::<serde_json::Value>(arguments).is_ok_and(|value| value.is_object())
}

/// Makes the model's tool calls storable: a name the providers refuse, an
/// id the thread already has, or arguments that are not an object would
/// make every later request of the thread fail. The call is kept, renamed
/// or wrapped, so it is answered as a call that cannot run.
fn mend_calls(body: &mut Body, conversation: &Conversation) {
    let Body::Assistant { parts, .. } = body else {
        return;
    };
    let mut seen: HashSet<String> = conversation
        .messages
        .iter()
        .filter_map(|message| match &message.body {
            Body::Assistant { parts, .. } => Some(parts),
            _ => None,
        })
        .flatten()
        .filter_map(|part| match part {
            AssistantPart::ToolCall { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect();
    for part in parts.iter_mut() {
        let AssistantPart::ToolCall {
            call_id,
            name,
            arguments,
            ..
        } = part
        else {
            continue;
        };
        if !crate::conversation::valid_tool_name(name) {
            let mut mended: String = name
                .chars()
                .map(
                    |c| match c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        true => c,
                        false => '_',
                    },
                )
                .take(64)
                .collect();
            if mended.is_empty() {
                mended = "unnamed_tool".to_string();
            }
            *name = mended;
        }
        if call_id.is_empty() || seen.contains(call_id.as_str()) {
            let base = match call_id.is_empty() {
                true => "call".to_string(),
                false => call_id.clone(),
            };
            let mut number = 2;
            *call_id = loop {
                let candidate = format!("{base}_{number}");
                if !seen.contains(&candidate) {
                    break candidate;
                }
                number += 1;
            };
        }
        seen.insert(call_id.clone());
        if !object_arguments(arguments) {
            *arguments =
                serde_json::json!({ "unreadable_arguments": arguments.as_str() }).to_string();
        }
    }
}

fn person(text: String) -> Body {
    Body::User {
        from: Speaker::Person,
        parts: vec![text],
        images: Vec::new(),
    }
}

/// A message of the harness, of the speaker kind `kind`.
fn harness_note(kind: &str, text: String) -> Body {
    Body::User {
        from: Speaker::Harness(kind.to_string()),
        parts: vec![text],
        images: Vec::new(),
    }
}

/// Runs one turn of `session`, starting with `prompt`. Input from `steer`
/// joins the thread before the next request. Every message is stored as it
/// is made, so an interrupted or failed turn leaves what happened. The turn
/// works in the mode of `approvals`.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    models: Models,
    store: &Store,
    session: SessionId,
    prompt: Prompt,
    approvals: Approvals,
    mut steer: mpsc::UnboundedReceiver<String>,
    mut cancel: watch::Receiver<bool>,
    events: mpsc::Sender<TurnEvent>,
) -> Outcome {
    let mut usage = TurnUsage::default();
    let llm = models.main.borrow().clone();
    let mut thread = match open(
        store,
        session,
        &prompt.text,
        approvals,
        cancel.clone(),
        events,
    )
    .await
    {
        Ok(mut thread) => {
            thread.reviewer = models.reviewer;
            thread.compactor = models.compactor;
            thread.explorer = models.explorer;
            thread.checker = models.checker.or_else(|| models.colleague.clone());
            thread.colleague = models.colleague;
            thread.refused = models.refused;
            thread.stay_after = models.stay_after;
            thread.once = models.once;
            thread.combo = models.combo;
            thread.tuning = models.tuning;
            thread.file_history = models.file_history;
            thread.gone = match (&thread.file_history, &thread.folder) {
                (Some(history), Some(folder)) => Some(crate::gone::Watch::new(
                    session,
                    history.turn(),
                    folder.clone(),
                )),
                _ => None,
            };
            if !models.tuning.knowledge {
                thread.lessons = None;
            }
            thread.monitor = crate::colleague::Monitor::new(
                models.tuning.repeat_n,
                models.tuning.no_progress_steps,
            );
            if let Some(company) = &models.company {
                thread.warnings.extend(company.warnings.iter().cloned());
            }
            thread.company = models.company.filter(|company| !company.members.is_empty());
            thread.budget = models.budget;
            thread.tools = models.tools;
            if let Some(titling) = models.title {
                thread.start_title(&llm, titling, &prompt.text).await;
            }
            if let Some(window) = llm.context_window().await {
                thread.shorten_people(window);
            }
            thread
        }
        Err(error) => {
            return Outcome {
                ending: Ending::Failed(error),
                usage,
                questions: Vec::new(),
                warnings: Vec::new(),
                edited: Vec::new(),
                over_budget: false,
                stay_on: None,
                extraction: None,
            }
        }
    };
    let task = TaskStart::begin(&mut thread, &llm, &prompt.text).await;
    drop(llm);
    let mut prompt = prompt;
    let ending = loop {
        let ending = steps(
            models.main.clone(),
            models.mode.clone(),
            &mut thread,
            prompt,
            &mut steer,
            &mut cancel,
            &mut usage,
        )
        .await;
        // Steering accepted while the turn was deciding to end is answered:
        // once the channel is closed no more is accepted, and what came
        // before is the next request's prompt.
        steer.close();
        let mut left = Vec::new();
        while let Ok(text) = steer.try_recv() {
            left.push(text);
        }
        if left.is_empty() {
            break ending;
        }
        if matches!(ending, Ending::Completed | Ending::Length) {
            prompt = Prompt {
                text: left.join("\n\n"),
                ..Prompt::default()
            };
            match store.since(session, 0, i64::MAX as usize).await {
                Ok(stored) => thread.left_out = crate::refused::refused_turns(&stored),
                Err(error) => thread.warnings.push(format!(
                    "the turns models refused could not be read again: {}",
                    error.message
                )),
            }
            continue;
        }
        // An interrupted or failed turn keeps the input in the thread, for
        // the next turn to see.
        if let Err(error) = thread.record(left.into_iter().map(person).collect()).await {
            thread.warnings.push(format!(
                "input sent while the turn ended was not kept: {}",
                error.message
            ));
        }
        break ending;
    };
    let wait = match ending {
        Ending::Interrupted => std::time::Duration::ZERO,
        _ => TRANSLATION_WAIT,
    };
    thread.thinking_translation.end(wait).await;
    if ending == Ending::Interrupted {
        shell::stop_all(&store.files_folder().join("logs"), session);
    }
    thread.end_gone().await;
    thread.record_attempt(&ending).await;
    if let Some(spent) = &thread.title_spent {
        crate::title::settle(spent, &mut usage);
    }
    if let Err(error) = store.log_requests(session, &usage.records).await {
        thread.warnings.push(format!(
            "the requests of this turn were not logged, so the statistics leave them out: {}",
            error.message
        ));
    }
    let edited: Vec<String> = thread.tally.edited.iter().cloned().collect();
    task.end(&mut thread, &usage, &ending).await;
    let mut questions: Vec<Asked> = thread
        .asked
        .iter()
        .map(|(call, questions)| Asked {
            seq: thread.seq_of_result(call),
            questions: questions.clone(),
        })
        .collect();
    questions.append(&mut thread.escalations);
    crate::team::clarifications(store, session, questions.len(), thread.tuning.metrics).await;
    Outcome {
        ending,
        usage,
        questions,
        warnings: thread.warnings,
        edited,
        over_budget: thread.over_budget,
        stay_on: thread.stay_on,
        extraction: thread.extraction,
    }
}

/// What the record of a turn as a task needs from its start
/// (docs/evidence/effort-estimates.md).
struct TaskStart {
    started_ms: i64,
    started: std::time::Instant,
    prompt: String,
    provider: String,
    model: String,
    effort: String,
    /// The goal the turn works on, if one is active.
    goal: Option<crate::goal::Goal>,
    snapshot: Option<crate::git::Snapshot>,
}

impl TaskStart {
    /// Notes the start, and prepares and sends the first estimate.
    async fn begin(thread: &mut Thread<'_>, llm: &Llm, prompt: &str) -> Self {
        let goal = thread.goal.clone().filter(crate::goal::Goal::is_active);
        let snapshot = match thread.folder.as_deref() {
            Some(folder) => crate::git::snapshot(folder).await,
            None => None,
        };
        // A goal is one task over its turns: what it used before counts.
        let (request, before) = match &goal {
            Some(goal) => {
                let before = thread
                    .store
                    .goal_task_tokens(thread.session, goal.from_seq)
                    .await;
                (goal.objective.clone(), before)
            }
            None => (prompt.to_string(), Ok(0)),
        };
        let forecast = match before {
            Ok(before) => crate::estimate::forecast(thread.store, &request, llm.model())
                .await
                .map(|forecast| (forecast, before)),
            Err(error) => Err(error),
        };
        match forecast {
            Ok((forecast, before)) => {
                thread.forecast = Some((forecast, before, std::time::Instant::now()));
                thread.send_estimate(&TurnUsage::default()).await;
            }
            Err(error) => thread.warnings.push(format!(
                "no estimate could be made for this turn: {}",
                error.message
            )),
        }
        Self {
            started_ms: crate::store::now(),
            started: std::time::Instant::now(),
            prompt: prompt.to_string(),
            provider: llm.provider_label(),
            model: llm.model().to_string(),
            effort: llm.effort().await.as_str().to_string(),
            goal,
            snapshot,
        }
    }

    /// Records the turn as a task, and adds it to its goal's record.
    async fn end(self, thread: &mut Thread<'_>, usage: &TurnUsage, ending: &Ending) {
        let changed = match (&self.snapshot, thread.folder.as_deref()) {
            (Some(snapshot), Some(folder)) => crate::git::changed_since(folder, snapshot).await,
            _ => None,
        };
        let (lines_added, lines_removed, files_changed, changes_from) = match changed {
            Some(changed) => (
                Some(changed.added),
                Some(changed.removed),
                Some(changed.files),
                "git",
            ),
            None => (None, None, Some(thread.tally.edited.len() as u64), "tools"),
        };
        let task = crate::estimate::Task {
            started_ms: self.started_ms,
            session: Some(thread.session.0),
            kind: "turn".into(),
            goal_seq: self.goal.as_ref().map(|goal| goal.from_seq),
            task_type: crate::estimate::recorded_type(&self.prompt, &thread.tally.counts).into(),
            request: self.prompt,
            provider: self.provider,
            model: self.model,
            effort: Some(self.effort),
            input: usage.input,
            output: usage.output,
            cached: usage.cached,
            requests: usage.requests,
            wall_ms: self.started.elapsed().as_millis() as u64,
            tool_ms: thread.tally.tool_ms,
            tools: thread.tally.counts,
            lines_added,
            lines_removed,
            files_changed,
            changes_from: changes_from.into(),
            outcome: ending.as_str().into(),
        };
        let mut recorded = thread.store.record_task(&task).await;
        if let (Ok(()), Some(goal)) = (&recorded, &self.goal) {
            let outcome = match crate::goal::load(thread.store, thread.session).await {
                Ok(Some(now)) if now.same_goal(goal) => match now.state {
                    crate::goal::State::Active | crate::goal::State::Paused => "running",
                    crate::goal::State::Achieved => "achieved",
                    _ => "abandoned",
                },
                Ok(_) => "abandoned",
                Err(error) => {
                    thread.warnings.push(format!(
                        "the goal's task record was not updated: {}",
                        error.message
                    ));
                    return;
                }
            };
            recorded = thread
                .store
                .add_to_goal_task(&task, goal.from_seq, goal.objective.clone(), outcome)
                .await;
        }
        if let Err(error) = recorded {
            thread.warnings.push(format!(
                "this turn was not recorded as a task, so estimates leave it out: {}",
                error.message
            ));
        }
    }
}

/// Compacts the history of `session` now, as the turn does near the end of
/// `llm`'s context window: the history is treated as filling the window
/// (or its estimated size when larger), so the older part is replaced by a
/// summary and the recent part kept. Returns the stored compaction
/// message's position (`None` when nothing could be replaced) and what went
/// wrong beside it.
/// The harness's messages that carry what hooks said.
const HOOK_KIND: &str = "hook";

/// Who asks a side question, as the model is told.
const ASIDE_KIND: &str = "aside";

/// Answers the person's side question from `session`'s conversation as the
/// model is sent it, without tools, and keeps neither the question nor the
/// answer (docs/evidence/side-question.md). The answer's text comes on
/// `deltas` as it is written.
pub(crate) async fn aside(
    llm: &Llm,
    store: &Store,
    session: SessionId,
    question: &str,
    deltas: mpsc::Sender<String>,
    mut cancel: watch::Receiver<bool>,
) -> Result<String, ErrorInfo> {
    let (events, _) = mpsc::channel(1);
    let thread = open(
        store,
        session,
        "",
        Approvals::default(),
        cancel.clone(),
        events,
    )
    .await?;
    // The thread's own tools, so that the start of the request is the one
    // its turns send and can be read from the provider's cache.
    let tools = agent_tools::specs(thread.sandboxed());
    let mut sent = thread.conversation;
    sent.messages.push(Message {
        id: "aside".to_string(),
        body: harness_note(
            ASIDE_KIND,
            format!(
                "The person asks a side question while the work may go on. Answer it \
                 from this conversation only, briefly. You cannot use tools for it, so call \
                 none. The question and your answer are not kept in the thread.\n\n\
                 Question: {question}"
            ),
        ),
    });
    let started = tokio::select! {
        started = llm.converse(&sent, &tools) => started?,
        () = cancelled(&mut cancel) => {
            return Err(ErrorInfo::new("cancelled", "the side question was stopped"));
        }
    };
    let mut stream = started;
    let mut answer = String::new();
    let mut failure = None;
    let mut stopped = false;
    loop {
        tokio::select! {
            next = stream.next_piece() => match next {
                Ok(Some(crate::llm::Piece::Text(text))) => {
                    answer.push_str(&text);
                    let _ = deltas.send(text).await;
                }
                Ok(Some(crate::llm::Piece::Thinking(_))) => {}
                Ok(None) => break,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            },
            () = cancelled(&mut cancel) => {
                stopped = true;
                break;
            }
        }
    }
    let _ = store
        .log_requests(session, &[stream.record(ASIDE_KIND)])
        .await;
    if let Some(error) = failure {
        return Err(error);
    }
    if stopped {
        return Err(ErrorInfo::new("cancelled", "the side question was stopped"));
    }
    Ok(answer)
}

pub(crate) async fn compact_now(
    llm: &Llm,
    compactor: Option<&Llm>,
    store: &Store,
    session: SessionId,
    focus: Option<&str>,
) -> Result<(Option<i64>, Option<String>), ErrorInfo> {
    let window = llm.context_window().await.ok_or_else(|| {
        ErrorInfo::new(
            "unavailable",
            "the model's context window is not known, so what to keep cannot be chosen",
        )
    })?;
    let (events, _) = mpsc::channel(1);
    let (_keep, cancel) = watch::channel(false);
    let mut thread = open(store, session, "", Approvals::default(), cancel, events).await?;
    let tools = agent_tools::specs(thread.sandboxed());
    let bytes = compaction::request_bytes(
        thread.conversation.system.as_deref(),
        &thread.sent_to(llm, 0..thread.conversation.messages.len()),
        &tools,
    );
    let ratio = llm
        .bytes_per_token(session.0)
        .unwrap_or(compaction::FALLBACK_BYTES_PER_TOKEN);
    let input = compaction::tokens(bytes, ratio).max(window);
    let sent = crate::refused::without(
        &thread.left_out,
        &llm.origin(),
        &thread.conversation.messages,
        &thread.seqs,
    );
    let compacted = compaction::compact_reporting(
        llm,
        compactor,
        thread.conversation.system.clone(),
        focus,
        &sent,
        &tools,
        input,
        window,
    )
    .await;
    let Some((body, records, failure)) = compacted else {
        return Ok((None, None));
    };
    let logged = store.log_requests(session, &records).await;
    // Asked for by the person, a compaction without a summary is a failure
    // and leaves the history as it was.
    if let Some(why) = failure {
        return Err(ErrorInfo::new(
            "compaction_failed",
            format!("no summary could be written ({why}); the thread was not compacted"),
        ));
    }
    thread.record(vec![body]).await?;
    let warning = logged.err().map(|error| {
        format!(
            "the summary requests were not logged, so the statistics leave them out: {}",
            error.message
        )
    });
    Ok((thread.seqs.last().copied(), warning))
}

/// What the thread's next request would hold, by kind, in tokens estimated
/// from its bytes at the rate the model measured on the thread
/// (docs/evidence/context-breakdown.md).
pub(crate) async fn context(
    llm: &Llm,
    store: &Store,
    session: SessionId,
    company: Option<std::sync::Arc<crate::company::Company>>,
    tuning: crate::flags::Tuning,
) -> Result<serde_json::Value, ErrorInfo> {
    let (events, _) = mpsc::channel(1);
    let (_keep, cancel) = watch::channel(false);
    let mut thread = open(store, session, "", Approvals::default(), cancel, events).await?;
    thread.company = company.filter(|company| !company.members.is_empty());
    thread.tuning = tuning;
    if !tuning.knowledge {
        thread.lessons = None;
    }
    thread.plan = crate::plan_mode::on(store, session).await?;
    let window = llm.context_window().await;
    if let Some(window) = window {
        thread.shorten_people(window);
    }
    let folder = thread.folder.as_deref();
    let history = &thread.conversation.messages;
    let mut tools = turn_tools(&thread);
    if thread.plan {
        tools.push(crate::plan_mode::spec());
    }
    let (mcp, deferred) = crate::mcp::offered_and_deferred(store, folder, history).await;

    let sent = |end: usize| compaction::request_bytes(None, &thread.sent_to(llm, 0..end), &[]);
    let state = thread.state().await?.map_or(0, |state| state.len()) as u64;
    let system = thread.conversation.system.as_ref().map_or(0, String::len) as u64;
    let of_tools = |tools: &[ToolSpec]| compaction::request_bytes(None, &[], tools);
    let measured = match (llm.bytes_per_token(session.0), history.split_last()) {
        (Some(rate), _) => Some(rate),
        // Not measured since the server started: the last answer's request
        // is made again from what came before it.
        (None, Some((last, before))) if matches!(last.body, Body::Assistant { .. }) => store
            .last_turn_input(session, llm.model())
            .await?
            .filter(|&input| input > 0)
            .map(|input| {
                let bytes = system + state + of_tools(&tools) + of_tools(&mcp) + sent(before.len());
                bytes as f64 / input as f64
            }),
        _ => None,
    };
    let rate = measured.unwrap_or(compaction::FALLBACK_BYTES_PER_TOKEN);
    let tokens = |bytes: u64| compaction::tokens(bytes, rate);
    let rules = thread.rules.as_ref().map_or(0, String::len) as u64;
    let skills = thread.skills().map_or(0, |skills| skills.len()) as u64;
    let sizes = [
        ("system_prompt", system.saturating_sub(rules)),
        ("tools", of_tools(&tools)),
        ("mcp_tools", of_tools(&mcp)),
        ("memory", rules),
        ("skills", skills),
        ("messages", sent(history.len())),
        ("state", state.saturating_sub(skills)),
    ]
    .map(|(kind, bytes)| (kind, tokens(bytes)));
    let used: u64 = sizes.iter().map(|(_, tokens)| tokens).sum();
    let percent = |tokens: u64| window.map(|window| tokens as f64 * 100.0 / window.max(1) as f64);
    let free = window.map(|window| window.saturating_sub(used));
    let compact_at = match window {
        Some(window) if thread.compacts_itself().await => Some(compaction::threshold(window)),
        _ => None,
    };
    let parts: Vec<serde_json::Value> = sizes
        .iter()
        .map(|&(kind, tokens)| {
            serde_json::json!({"kind": kind, "tokens": tokens, "percent": percent(tokens)})
        })
        .collect();
    Ok(serde_json::json!({
        "model": llm.model(),
        "window": window,
        "used": used,
        "percent": percent(used),
        "free": free,
        "compact_at": compact_at,
        "parts": parts,
        "deferred": {"count": deferred.len(), "tokens": tokens(of_tools(&deferred))},
        "estimated": true,
        "rate": if measured.is_some() { "measured" } else { "assumed" },
    }))
}

async fn open<'a>(
    store: &'a Store,
    session: SessionId,
    prompt: &str,
    approvals: Approvals,
    cancel: watch::Receiver<bool>,
    events: mpsc::Sender<TurnEvent>,
) -> Result<Thread<'a>, ErrorInfo> {
    let project = store.session_project(session).await?;
    let rules = match &project {
        Some((_, key)) => read_rules(key).await,
        None => None,
    };
    let folder = project.as_ref().map(|(_, key)| PathBuf::from(key));
    let project = project.map(|(id, _)| id);
    let stored = store.since(session, 0, i64::MAX as usize).await?;
    let next_seq = stored.last().map_or(1, |last| last.seq + 1);
    let first = !stored
        .iter()
        .any(|stored| crate::promise::person_text(&stored.message).is_some());
    let proposed = crate::title::proposed(stored.iter().map(|stored| &stored.message))
        .into_iter()
        .collect();
    let left_out = crate::refused::refused_turns(&stored);
    let (seqs, messages) = compaction::assemble(stored).into_iter().unzip();
    let lessons = agent_tools::render_lessons(store, project, prompt).await?;
    // One read of the settings gives the reply language and the thinking's
    // translation.
    let settings = store.files_folder().with_file_name("settings.json");
    let read_at = crate::settings::written();
    let read = crate::settings::read(&settings).await;
    let language = crate::language::of(&settings, &read);
    let goal = crate::goal::load(store, session).await?;
    let system = system_prompt(rules.as_deref(), language.as_deref(), folder.as_deref());
    let git = match folder.as_deref() {
        Some(folder) => crate::git::state(folder).await,
        None => None,
    };
    let thinking_translation =
        ThinkingTranslation::of(settings, &read, read_at, language.clone(), events.clone());
    let hooks = crate::hooks::Hooks::load(store, session.0, folder.as_deref());
    Ok(Thread {
        store,
        session,
        project,
        folder,
        cancel,
        conversation: Conversation {
            system: Some(system),
            messages,
        },
        seqs,
        next_seq,
        turn_start: next_seq,
        rules,
        events,
        asked: Vec::new(),
        failures: HashMap::new(),
        blocked: HashMap::new(),
        lessons,
        language,
        mode: approvals.mode,
        reviewer: None,
        compactor: None,
        explorer: None,
        colleague: None,
        refused: Vec::new(),
        stay_after: None,
        once: false,
        combo: None,
        left_out,
        stay_on: None,
        project_mcp_asked: None,
        extraction: None,
        extraction_asked: false,
        monitor: Default::default(),
        request: String::new(),
        advised_from: 0,
        last_advice: None,
        escalations: Vec::new(),
        shown: std::sync::Mutex::new(Vec::new()),
        denials: (0, 0),
        answered_from: None,
        decided: None,
        goal,
        checker: None,
        goal_calls: 0,
        goal_mark: 0,
        warnings: Vec::new(),
        git,
        thinking_translation,
        tally: Default::default(),
        forecast: None,
        company: None,
        budget: None,
        tools: None,
        over_budget: false,
        first,
        proposed,
        title_spent: None,
        plan: false,
        reported: 0,
        context_used: None,
        hooks,
        hook_permission: None,
        hook_stop: None,
        stop_hook_active: false,
        file_history: None,
        gone: None,
        tuning: Default::default(),
    })
}

/// Adds the company's tools. A member's run (`delegated`) reports to the
/// lead instead of asking the person, and cannot hand its task on: one
/// level of delegation only, so that tasks are not passed down a chain.
fn company_tools(
    harness: &mut Vec<ToolSpec>,
    company: Option<&crate::company::Company>,
    delegated: bool,
) {
    if delegated {
        harness.retain(|tool| tool.name != crate::ask::ASK);
    }
    if let Some(company) = company {
        if !delegated {
            harness.push(crate::company::delegate_spec(company));
        }
        harness.push(crate::company::review_spec(company));
        harness.push(crate::company::debate_spec(company));
    }
}

/// Whether a member's run with `budget` stops after a step that would go
/// on: its tokens, input and output, reached the budget.
fn over_budget(budget: Option<u64>, usage: &TurnUsage, step: Option<&Step>) -> bool {
    let going_on = matches!(step, Some(Step::Continue | Step::Resume));
    budget.is_some_and(|budget| going_on && usage.input + usage.output >= budget)
}

/// The harness's own tools for the turn: what the goal, the company and
/// a member's run allow.
fn turn_tools(thread: &Thread<'_>) -> Vec<ToolSpec> {
    let mut harness: Vec<ToolSpec> = agent_tools::specs(thread.sandboxed());
    // Under a goal the model does not ask the person; it can claim instead.
    if thread.goal_active() {
        harness.retain(|tool| tool.name != crate::ask::ASK);
        harness.push(crate::goal::spec());
    }
    company_tools(
        &mut harness,
        thread.company.as_deref(),
        thread.budget.is_some(),
    );
    // A member's run works on a task of the lead, not with the person.
    if thread.budget.is_none() {
        harness.push(crate::title::spec());
        harness.extend(crate::machines::specs(thread.store));
        harness.extend(crate::phone::specs(thread.store));
    }
    harness
}

/// Records what opens the turn: the first turn's notes, a quoted reply,
/// the person's command and prompt, and what hooks add to it. `Err` is how
/// the turn ends without a request.
async fn open_turn(
    thread: &mut Thread<'_>,
    prompt: Prompt,
    cancel: &mut watch::Receiver<bool>,
    usage: &mut TurnUsage,
) -> Result<(), Ending> {
    let unused = std::mem::take(&mut thread.hooks.warnings);
    thread.warnings.extend(unused);
    let mut opening = Vec::new();
    let mut after_prompt = Vec::new();
    if thread.conversation.messages.is_empty() {
        let started = thread
            .hook(
                "SessionStart",
                Some("startup"),
                serde_json::json!({"source": "startup"}),
            )
            .await;
        opening.extend(Thread::hook_note("SessionStart", &started.context));
        match open_issues(thread.store, thread.project).await {
            Ok(Some(issues)) => opening.push(issues),
            Ok(None) => {}
            Err(error) => return Err(Ending::Failed(error)),
        }
    }
    if let Some(seq) = prompt.reply_to {
        match quote(thread.store, thread.session, seq).await {
            Ok(quoted) => opening.push(quoted),
            Err(error) => return Err(Ending::Failed(error)),
        }
    }
    let mut prompt = prompt;
    if let Some(command) = prompt.shell.take() {
        match thread.run_for_person(&command, cancel).await {
            Ok((text, false)) => prompt.text = text,
            Ok((text, true)) => {
                if let Err(error) = thread.record(vec![person(text)]).await {
                    return Err(Ending::Failed(error));
                }
                return Err(Ending::Interrupted);
            }
            Err(error) => return Err(Ending::Failed(error)),
        }
    }
    let submitted = thread
        .hook(
            "UserPromptSubmit",
            None,
            serde_json::json!({"prompt": prompt.text}),
        )
        .await;
    if let Some(why) = submitted.block {
        return Err(Ending::Failed(ErrorInfo::new(
            "hook_blocked",
            format!("a UserPromptSubmit hook blocked the prompt: {why}"),
        )));
    }
    after_prompt.extend(Thread::hook_note("UserPromptSubmit", &submitted.context));
    thread.request = prompt.text.clone();
    thread.advised_from = thread.conversation.messages.len();
    let images = thread
        .store
        .files_folder()
        .join("images")
        .join(format!("thread-{}", thread.session.0));
    if prompt.again.is_empty() {
        match crate::attach::message(prompt.text, prompt.attached, images).await {
            Ok(message) => opening.push(message),
            Err(error) => return Err(Ending::Failed(error)),
        }
    } else {
        opening.append(&mut prompt.again);
    }
    opening.extend(after_prompt);
    if let Err(error) = thread.record(opening).await {
        return Err(Ending::Failed(error));
    }
    if let Err(error) = thread.check_issue(cancel, usage).await {
        return Err(Ending::Failed(error));
    }
    Ok(())
}

/// Passes the answer on as it streams in, until it ends, fails or the turn
/// is stopped; the failure, if any.
async fn stream_answer(
    thread: &mut Thread<'_>,
    stream: &mut crate::llm::ChatStream,
    cancel: &mut watch::Receiver<bool>,
) -> Option<ErrorInfo> {
    let mut failure = None;
    thread.thinking_translation.refresh().await;
    loop {
        tokio::select! {
            next = stream.next_piece() => match next {
                Ok(Some(crate::llm::Piece::Text(text))) => {
                    let _ = thread.events.send(TurnEvent::Delta(text)).await;
                }
                Ok(Some(crate::llm::Piece::Thinking(text))) => {
                    // Turned on or off while the model thinks: from
                    // this piece on.
                    thread.thinking_translation.refresh().await;
                    thread.thinking_translation.push(&text);
                    let _ = thread.events.send(TurnEvent::Thinking(text)).await;
                }
                Ok(None) => break,
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            },
            () = cancelled(cancel) => break,
        }
    }
    thread.thinking_translation.answer_ended();
    failure
}

async fn steps(
    main: watch::Receiver<std::sync::Arc<Llm>>,
    mut mode: watch::Receiver<Option<Mode>>,
    thread: &mut Thread<'_>,
    prompt: Prompt,
    steer: &mut mpsc::UnboundedReceiver<String>,
    cancel: &mut watch::Receiver<bool>,
    usage: &mut TurnUsage,
) -> Ending {
    let harness = turn_tools(thread);
    let opened = thread.conversation.messages.len();
    if let Err(ending) = open_turn(thread, prompt, cancel, usage).await {
        return ending;
    }
    // The first message of this turn, found again after a compaction.
    let first = thread
        .conversation
        .messages
        .get(opened)
        .map(|message| message.id.clone());
    let mut cuts = 0;
    let mut looks = 0;
    let mut refusal = Refusal::default();
    loop {
        if mode.has_changed().unwrap_or(false) {
            if let Some(chosen) = *mode.borrow_and_update() {
                thread.mode = chosen;
            }
        }
        match crate::plan_mode::on(thread.store, thread.session).await {
            Ok(on) => thread.plan = on,
            Err(error) => return Ending::Failed(error),
        }
        let llm = match refusal.answering {
            Some(index) => thread.refused[index].1.clone(),
            None => {
                let main = main.borrow().clone();
                match &thread.combo {
                    Some(combo) => combo.model(&main),
                    None => main,
                }
            }
        };
        let asked = &llm;
        let llm = llm.as_ref();
        // MCP tools found by a search are offered from the next request on.
        let mut tools = harness.clone();
        if thread.plan {
            tools.push(crate::plan_mode::spec());
        }
        if thread
            .gone
            .as_ref()
            .is_some_and(|watch| !watch.gone().is_empty())
        {
            tools.push(crate::gone::spec());
        }
        if let Err(ending) = thread.allow_project_mcp().await {
            return ending;
        }
        if let Err(ending) = thread.ask_extraction().await {
            return ending;
        }
        tools.extend(
            crate::mcp::specs(
                thread.store,
                thread.folder.as_deref(),
                &thread.conversation.messages,
            )
            .await,
        );
        if let Some(listed) = &thread.tools {
            tools.retain(|tool| listed.contains(&tool.name));
        }
        // A model answering a refused turn gets the history as it was at
        // the refusal, so its own cache holds from request to request.
        let compacted = match refusal.answering {
            Some(_) => Some(Ok(None)),
            None => tokio::select! {
                compacted = thread.compact_if_due(llm, &tools, usage) => Some(compacted),
                () = cancelled(cancel) => None,
            },
        };
        let measured = match compacted {
            Some(Ok(measured)) => measured,
            Some(Err(error)) => {
                if thread.compactor.is_none() && thread.next_in_combo(asked, &error).await {
                    continue;
                }
                return Ending::Failed(error);
            }
            None => return Ending::Interrupted,
        };
        thread.report_usage(llm, usage).await;
        let state = match measured {
            Some(state) => state,
            None => match thread.state().await {
                Ok(state) => state,
                Err(error) => return Ending::Failed(error),
            },
        };
        // The state goes with this request only: it is taken off the history
        // again right after the request is made, whatever its outcome.
        let with_state = state.is_some();
        if let Some(state) = state {
            thread.conversation.messages.push(Message {
                id: "state".to_string(),
                body: harness_note(crate::conversation::STATE, state),
            });
        }
        let end = thread.conversation.messages.len();
        let sent = match &refusal.before {
            Some(before) => {
                let mut sent = before.clone();
                sent.extend(thread.sent_to(llm, refusal.from..end));
                Some(sent)
            }
            None => crate::refused::any_by(&thread.left_out, &llm.origin())
                .then(|| thread.sent_to(llm, 0..end)),
        };
        let whole = sent.map(|sent| std::mem::replace(&mut thread.conversation.messages, sent));
        let started = tokio::select! {
            started = llm.converse(&thread.conversation, &tools) => Some(started),
            () = cancelled(cancel) => None,
        };
        let sent_bytes = compaction::request_bytes(
            thread.conversation.system.as_deref(),
            &thread.conversation.messages,
            &tools,
        );
        if let Some(whole) = whole {
            thread.conversation.messages = whole;
        }
        if with_state {
            thread.conversation.messages.pop();
        }
        let mut stream = match started {
            Some(Ok(stream)) => stream,
            Some(Err(error)) if error.code == crate::llm::REFUSED => {
                let refused = Body::Assistant {
                    origin: llm.origin(),
                    stop: StopReason::Refused,
                    parts: Vec::new(),
                };
                if let Err(error) = thread.record(vec![refused]).await {
                    return Ending::Failed(error);
                }
                match refusal.next(thread, first.as_deref(), asked, true).await {
                    Ok(()) => continue,
                    Err(ending) => return ending,
                }
            }
            Some(Err(error)) => {
                if refusal.answering.is_none() && thread.next_in_combo(asked, &error).await {
                    continue;
                }
                return Ending::Failed(error);
            }
            None => return Ending::Interrupted,
        };
        let failure = stream_answer(thread, &mut stream, cancel).await;
        usage.add_stream(&stream, "turn");
        thread.report_usage(llm, usage).await;
        thread.send_estimate(usage).await;
        if let Some(measured) = stream.usage() {
            llm.measured(thread.session.0, sent_bytes, measured.input);
        }
        let mut body = stream.assistant();
        drop_cut_calls(&mut body);
        mend_calls(&mut body, &thread.conversation);
        // Nothing of the answer came, so nothing is lost by asking the
        // combo's next model.
        if let (Some(error), Body::Assistant { parts, .. }) = (&failure, &body) {
            if parts.is_empty() && error.code != crate::llm::REFUSED && refusal.answering.is_none()
            {
                let error = error.clone().elsewhere(Some(crate::combo::REST_MS));
                llm.failed(&error);
                if thread.next_in_combo(asked, &error).await {
                    continue;
                }
            }
        } else if let Some(combo) = &mut thread.combo {
            combo.answered();
        }
        let Body::Assistant { stop, .. } = &mut body else {
            unreachable!("a stream assembles an assistant turn");
        };
        let blocked = failure
            .as_ref()
            .is_some_and(|failure| failure.code == crate::llm::REFUSED);
        if blocked {
            *stop = StopReason::Refused;
        }
        let stop = *stop;
        if stop == StopReason::Refused {
            // Kept for the person to see, never sent again, its calls not run.
            if let Err(error) = thread.record(vec![body]).await {
                return Ending::Failed(error);
            }
            match refusal.next(thread, first.as_deref(), asked, blocked).await {
                Ok(()) => continue,
                Err(ending) => return ending,
            }
        }
        let results = thread.results(llm, &body, usage).await;
        thread.report_usage(llm, usage).await;
        let sign = match &thread.colleague {
            Some(_) => thread.monitor.step(&body),
            None => None,
        };
        let mut bodies = vec![body];
        bodies.extend(results);
        let mut steered = false;
        while let Ok(text) = steer.try_recv() {
            bodies.push(person(text));
            steered = true;
        }
        let mut step = match failure {
            Some(_) => None,
            None => Some(next_step(stop, steered, cuts)),
        };
        if step == Some(Step::Resume) {
            bodies.push(harness_note(RESUME_KIND, RESUME.to_string()));
        }
        if let Err(error) = thread.record(bodies).await {
            return Ending::Failed(error);
        }
        if let (Some(call), Some(Step::Continue)) = (sign, &step) {
            if let Err(error) = thread.ask_colleague(call, cancel, usage).await {
                return Ending::Failed(error);
            }
        }
        if let Some(why) = thread.hook_stop.take() {
            thread
                .warnings
                .push(format!("a hook stopped the turn: {why}"));
            return Ending::Completed;
        }
        if matches!(step, Some(Step::Finish(Ending::Completed))) && !thread.goal_active() {
            let active = thread.stop_hook_active;
            let said = thread
                .hook(
                    "Stop",
                    None,
                    serde_json::json!({"stop_hook_active": active}),
                )
                .await;
            if let Some(why) = said.block {
                thread.stop_hook_active = true;
                let note = harness_note(HOOK_KIND, format!("A Stop hook asks you to go on: {why}"));
                if let Err(error) = thread.record(vec![note]).await {
                    return Ending::Failed(error);
                }
                step = Some(Step::Continue);
            }
        }
        if matches!(step, Some(Step::Finish(Ending::Completed)))
            && thread.tuning.request_check
            && looks < crate::request_check::LOOKS
            && thread.budget.is_none()
            && !thread.plan
            && !thread.goal_active()
        {
            let checked = tokio::select! {
                checked = thread.check_request(llm, first.as_deref(), looks, usage) => Some(checked),
                () = cancelled(cancel) => None,
            };
            looks += 1;
            match checked {
                Some(Ok(true)) => step = Some(Step::Continue),
                Some(Ok(false)) => {}
                Some(Err(error)) => return Ending::Failed(error),
                None => return Ending::Interrupted,
            }
        }
        if over_budget(thread.budget, usage, step.as_ref()) {
            thread.over_budget = true;
            let note = harness_note(
                BUDGET_KIND,
                format!(
                    "Stopped: this delegated task used up its budget of {} tokens.",
                    thread.budget.unwrap_or_default()
                ),
            );
            if let Err(error) = thread.record(vec![note]).await {
                return Ending::Failed(error);
            }
            return Ending::Interrupted;
        }
        match step {
            None => return Ending::Failed(failure.expect("no step only after a failure")),
            Some(Step::Continue) => {
                cuts = 0;
                if thread.goal_active() {
                    match thread.charge_goal(usage).await {
                        Ok(true) => return Ending::Completed,
                        Ok(false) => {}
                        Err(error) => return Ending::Failed(error),
                    }
                }
            }
            Some(Step::Resume) => cuts += 1,
            Some(Step::Finish(Ending::Completed)) if thread.goal_active() => {
                let pursued = tokio::select! {
                    pursued = thread.pursue(llm, usage) => Some(pursued),
                    () = cancelled(cancel) => None,
                };
                match pursued {
                    Some(Ok(true)) => cuts = 0,
                    Some(Ok(false)) => return Ending::Completed,
                    Some(Err(error)) => return Ending::Failed(error),
                    None => return Ending::Interrupted,
                }
            }
            Some(Step::Finish(ending)) => return ending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_answering_a_refused_turn_gets_the_recent_outputs_and_the_refusals_are_counted() {
        let origin = crate::conversation::Origin {
            format: crate::ProviderKind::OpenAi,
            model: "m".to_string(),
        };
        let answer = |stop| Body::Assistant {
            origin: origin.clone(),
            stop,
            parts: Vec::new(),
        };
        let output = |n: usize| Body::ToolResult {
            call_id: format!("c{n}"),
            name: "read".to_string(),
            content: format!("output {n}"),
            is_error: false,
            images: Vec::new(),
        };
        let mut bodies = vec![person("start".to_string())];
        for n in 0..12 {
            bodies.push(answer(StopReason::ToolUse));
            bodies.push(output(n));
        }
        let messages: Vec<Message> = bodies
            .into_iter()
            .enumerate()
            .map(|(id, body)| Message {
                id: id.to_string(),
                body,
            })
            .collect();
        let contents: Vec<String> = masked(&messages)
            .iter()
            .filter_map(|message| match &message.body {
                Body::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(&contents[..2], [LEFT_OUT, LEFT_OUT]);
        assert_eq!(contents[2], "output 2");
        assert_eq!(contents[11], "output 11");
        assert_eq!(masked(&messages[..9]), messages[..9].to_vec());

        let turns = |bodies: Vec<Body>| {
            let messages: Vec<Message> = bodies
                .into_iter()
                .enumerate()
                .map(|(id, body)| Message {
                    id: id.to_string(),
                    body,
                })
                .collect();
            refused_turns(&messages)
        };
        let asked = || person("ask".to_string());
        assert_eq!(
            turns(vec![
                asked(),
                answer(StopReason::Refused),
                answer(StopReason::Completed),
                asked(),
                answer(StopReason::Completed),
                asked(),
                answer(StopReason::Refused),
                answer(StopReason::Completed),
            ]),
            1
        );
        assert_eq!(
            turns(vec![
                asked(),
                answer(StopReason::Refused),
                asked(),
                answer(StopReason::Refused),
                answer(StopReason::Completed),
            ]),
            2
        );
        assert_eq!(turns(vec![asked(), answer(StopReason::Completed)]), 0);
    }

    #[test]
    fn calls_the_providers_would_refuse_are_mended_before_they_are_kept() {
        let call = |id: &str, name: &str, arguments: &str| AssistantPart::ToolCall {
            call_id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
            replay: None,
        };
        let earlier = Conversation {
            system: None,
            messages: vec![Message {
                id: "a".into(),
                body: Body::Assistant {
                    stop: StopReason::ToolUse,
                    parts: vec![call("call_0", "read", "{}")],
                    origin: crate::conversation::Origin {
                        format: crate::ProviderKind::OpenAi,
                        model: "m".into(),
                    },
                },
            }],
        };
        let mut body = Body::Assistant {
            stop: StopReason::ToolUse,
            parts: vec![
                call("call_0", "repo_browser.open_file", "{}"),
                call("call_1", "read", "[1]"),
                call("call_1", "read", ""),
            ],
            origin: crate::conversation::Origin {
                format: crate::ProviderKind::OpenAi,
                model: "m".into(),
            },
        };
        mend_calls(&mut body, &earlier);
        let Body::Assistant { parts, .. } = &body else {
            unreachable!()
        };
        let calls: Vec<(&str, &str, &str)> = parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::ToolCall {
                    call_id,
                    name,
                    arguments,
                    ..
                } => Some((call_id.as_str(), name.as_str(), arguments.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("call_0_2", "repo_browser_open_file", "{}"),
                ("call_1", "read", r#"{"unreadable_arguments":"[1]"}"#),
                ("call_1_2", "read", ""),
            ]
        );
    }

    #[test]
    fn an_approved_call_matches_its_arguments_written_another_way() {
        assert!(same_arguments(
            r#"{"path":"a","content":"x"}"#,
            "{\n  \"content\": \"x\",\n  \"path\": \"a\"\n}"
        ));
        assert!(!same_arguments(
            r#"{"path":"a","content":"x"}"#,
            r#"{"path":"a","content":"y"}"#
        ));
        assert!(same_arguments("not json", "not json"));
        assert!(!same_arguments("not json", "not  json"));
    }

    #[test]
    fn plan_mode_refuses_changes_and_asks_before_what_may_change() {
        for name in [
            crate::edit::EDIT,
            crate::edit::EDITS,
            crate::edit::WRITE,
            crate::plugins::INSTALL,
            crate::company::DELEGATE,
        ] {
            assert!(plan_refuses(name, "{}"), "{name}");
        }
        assert!(!plan_refuses(crate::read::READ, r#"{"path":"a"}"#));
        assert!(!plan_refuses(shell::SHELL, r#"{"command":"mkdir x"}"#));
        assert!(plan_asks(shell::SHELL, r#"{"command":"mkdir x"}"#));
        assert!(!plan_asks(shell::SHELL, r#"{"command":"ls"}"#));
        assert!(plan_asks(
            shell::SHELL,
            r#"{"command":"ls","outside_sandbox":true}"#
        ));
        assert!(plan_asks("mcp__docs__search", "{}"));
        assert!(!plan_asks(crate::read::READ, r#"{"path":"a"}"#));
    }

    #[test]
    fn a_turn_goes_on_only_after_tool_calls_or_new_input() {
        assert_eq!(next_step(StopReason::ToolUse, false, 0), Step::Continue);
        assert_eq!(next_step(StopReason::Completed, true, 0), Step::Continue);
        assert_eq!(
            next_step(StopReason::Completed, false, 0),
            Step::Finish(Ending::Completed)
        );
        assert_eq!(
            next_step(StopReason::Aborted, false, 0),
            Step::Finish(Ending::Interrupted)
        );
    }

    #[test]
    fn a_cut_answer_is_resumed_three_times_in_a_row_then_ends_the_turn() {
        for cuts in 0..RESUMES {
            assert_eq!(next_step(StopReason::Length, false, cuts), Step::Resume);
        }
        assert_eq!(
            next_step(StopReason::Length, true, RESUMES),
            Step::Finish(Ending::Length)
        );
    }

    #[test]
    fn the_rules_are_given_whole_inside_markers() {
        let system = system_prompt(Some("- テストは全部実行する"), None, None);
        assert!(
            system.ends_with("----- RULES -----\n- テストは全部実行する\n----- END RULES -----")
        );
        let bare = system_prompt(None, None, None);
        assert!(bare.starts_with(CONDUCT));
        assert!(!bare.contains("RULES"));
    }

    #[test]
    fn the_tool_guide_names_every_tool_of_the_harness() {
        for sandboxed in [false, true] {
            for spec in agent_tools::specs(sandboxed) {
                let named = format!(" {} ", spec.name);
                let listed = TOOL_GUIDE.contains(&format!("- {} ", spec.name))
                    || TOOL_GUIDE.contains(&named)
                    || TOOL_GUIDE.contains(&format!(" {};", spec.name));
                assert!(listed, "{} is not in the tool guide", spec.name);
            }
        }
        for name in [
            crate::company::DELEGATE,
            crate::company::REVIEW,
            crate::company::DEBATE,
            crate::goal::GOAL,
            crate::title::TITLE,
        ] {
            assert!(
                TOOL_GUIDE.contains(&format!("- {name} "))
                    || TOOL_GUIDE.contains(&format!(" {name} "))
                    || TOOL_GUIDE.contains(&format!("- {name},")),
                "{name} is not in the tool guide"
            );
        }
        assert!(system_prompt(None, None, None).contains(&format!("{TOOL_GUIDE}{KEEPING}")));
        assert!(STATE_GUIDE.contains(&format!("<{STATE_TAG}>")));
        assert!(system_prompt(None, None, None).contains(STATE_GUIDE));
    }

    #[test]
    fn the_model_is_told_the_system_shell_and_folder() {
        let folder = Path::new("project");
        let system = system_prompt(None, None, Some(folder));
        assert!(system.contains(&format!("runs {} (", std::env::consts::OS)));
        assert!(system.contains(shell::COMMAND_SHELL));
        assert!(system.contains(&format!("is {}.", folder.display())));
        assert_eq!(cfg!(windows), shell::COMMAND_SHELL.contains("PowerShell"));
        let bare = system_prompt(None, None, None);
        assert!(!bare.contains("The project folder, where commands run"));
        assert!(bare.contains(TEMPORARY_FILES));
    }

    #[test]
    fn the_time_names_the_day_and_the_offset() {
        let time = chrono::DateTime::parse_from_rfc3339("2026-11-23T14:05:09+09:00").unwrap();
        assert_eq!(
            now(time),
            "Now: 2026-11-23 14:05 Monday, UTC+09:00 (the person's local time)."
        );
    }

    #[tokio::test]
    async fn a_change_of_the_settings_is_seen_by_a_running_turn() {
        let folder = std::env::temp_dir().join("inocode-turn-translation");
        std::fs::create_dir_all(&folder).unwrap();
        let settings = folder.join("settings.json");
        std::fs::write(&settings, r#"{"translation": {"thinking": false}}"#).unwrap();
        let (events, _received) = mpsc::channel(16);
        let mut translation =
            ThinkingTranslation::read(settings.clone(), Some("ja-JP".into()), events).await;
        assert!(translation.current.is_none());
        crate::translate::update(&settings, &serde_json::json!({"thinking": true}))
            .await
            .unwrap();
        assert!(translation.refresh().await);
        assert_eq!(
            translation.current.as_ref().map(|(_, to)| to.as_str()),
            Some("ja")
        );
        // A write that leaves the translation as it is changes nothing.
        crate::translate::update(&settings, &serde_json::json!({"thinking": true}))
            .await
            .unwrap();
        crate::settings::update(&settings, |file| {
            file.insert("language".into(), serde_json::json!("ja-JP"));
            Ok::<_, String>(())
        })
        .await
        .unwrap();
        assert!(!translation.refresh().await);
        crate::translate::update(&settings, &serde_json::json!({"thinking": false}))
            .await
            .unwrap();
        assert!(translation.refresh().await);
        assert!(translation.current.is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// The thinking pushed before the translation was changed is still
    /// sent, and all of it comes before the turn's end, which does not wait
    /// longer than it is given.
    #[tokio::test]
    async fn thinking_waiting_for_translation_is_sent_by_the_end_of_the_turn() {
        let folder = crate::test_output::tempdir().unwrap();
        let settings = folder.path().join("settings.json");
        // A Google that takes the connection and never answers.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write(
            &settings,
            r#"{"translation": {"thinking": true, "service": "edge", "to": "ja"}}"#,
        )
        .unwrap();
        let (events, mut received) = mpsc::channel(64);
        let mut translation = ThinkingTranslation::read(settings.clone(), None, events).await;
        translation.current = translation.current.take().map(|(_, to)| {
            let stalled = crate::translate::Translator::new(
                crate::translate::Service::Edge,
                None,
                crate::translate::Hosts {
                    edge: format!("http://{}/translate", listener.local_addr().unwrap()),
                    ..crate::translate::Hosts::default()
                },
                folder.path().join("translation-models"),
            );
            (std::sync::Arc::new(stalled), to)
        });
        translation.push("First thought. Unfinished");
        translation.answer_ended();
        crate::translate::update(&settings, &serde_json::json!({"thinking": false}))
            .await
            .unwrap();
        assert!(translation.refresh().await);
        translation.push("Not translated any more. ");
        let started = std::time::Instant::now();
        translation.end(std::time::Duration::from_millis(200)).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        let mut pieces = Vec::new();
        while let Ok(TurnEvent::ThinkingTranslation(piece)) = received.try_recv() {
            pieces.push(piece);
        }
        let texts: Vec<&str> = pieces.iter().map(|piece| piece.text.as_str()).collect();
        assert_eq!(texts, ["First thought.", " Unfinished"]);
        assert!(pieces.iter().all(|piece| piece.error.is_some()));
    }

    fn company() -> crate::company::Company {
        let llm = Llm::new(crate::LlmConfig {
            provider: crate::ProviderKind::OpenAi,
            auth: crate::oauth::AuthKind::ApiKey,
            base_url: "http://127.0.0.1:9".into(),
            model: "member-model".into(),
            api_key: "key".into(),
            auth_store_path: None,
            reasoning: Default::default(),
        })
        .unwrap();
        crate::company::Company {
            debates: Default::default(),
            lead: None,
            members: vec![crate::company::Member {
                profile: crate::company::Profile {
                    name: "member".into(),
                    role: "implements simple logic".into(),
                    provider: "p".into(),
                    model: "member-model".into(),
                    vendor: "p".into(),
                    price: None,
                    billing: "api",
                    theos_per_request: None,
                    ranks: Vec::new(),
                    quality: Vec::new(),
                    tokens_per_second: None,
                },
                effort: None,
                llm: std::sync::Arc::new(llm),
                instructions: String::new(),
                tools: None,
            }],
            max_budget: 1_000,
            warnings: Vec::new(),
        }
    }

    fn names(tools: &[ToolSpec]) -> Vec<&str> {
        tools.iter().map(|tool| tool.name.as_str()).collect()
    }

    #[test]
    fn a_members_run_can_review_but_not_delegate_or_ask_the_person() {
        let company = company();
        let mut lead = agent_tools::specs(false);
        company_tools(&mut lead, Some(&company), false);
        let lead = names(&lead);
        assert!(lead.contains(&"delegate") && lead.contains(&"review") && lead.contains(&"ask"));
        let mut member = agent_tools::specs(false);
        company_tools(&mut member, Some(&company), true);
        let member = names(&member);
        assert!(member.contains(&"review"), "{member:?}");
        assert!(
            !member.contains(&"delegate") && !member.contains(&"ask"),
            "{member:?}"
        );
        assert!(
            member.contains(&"edit") && member.contains(&"shell"),
            "{member:?}"
        );
        let mut alone = agent_tools::specs(false);
        company_tools(&mut alone, None, false);
        assert!(!names(&alone).contains(&"delegate"));
        let description = crate::company::delegate_spec(&company).description;
        assert!(description.contains("- member | implements simple logic | p/member-model"));
    }

    #[test]
    fn a_members_run_stops_once_its_tokens_reach_the_budget() {
        let usage = TurnUsage {
            input: 700,
            output: 300,
            ..Default::default()
        };
        assert!(over_budget(Some(1_000), &usage, Some(&Step::Continue)));
        assert!(over_budget(Some(1_000), &usage, Some(&Step::Resume)));
        assert!(!over_budget(Some(1_001), &usage, Some(&Step::Continue)));
        // An answer that ends the run is kept; a run without a budget goes on.
        assert!(!over_budget(
            Some(10),
            &usage,
            Some(&Step::Finish(Ending::Completed))
        ));
        assert!(!over_budget(None, &usage, Some(&Step::Continue)));
    }

    #[test]
    fn the_reply_language_comes_before_the_rules() {
        let system = system_prompt(Some("- rule"), Some("ja-JP"), None);
        let language = system.find("in ja-JP").unwrap();
        assert!(language < system.find("----- RULES -----").unwrap());
        assert!(!system_prompt(None, None, None).contains("Write your replies"));
    }
}
