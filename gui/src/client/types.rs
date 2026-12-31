//! Protocol-level types: events sent to the UI, commands from it, settings and model data.

use serde_json::Value;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Msg {
    pub id: String,
    pub role: String,
    pub text: String,
    /// Body of an expandable tool row.
    pub detail: String,
    /// The turn the message belongs to (its Turn.id) and its position in that turn's items:
    /// what inocode/messages/resolve takes to name the message.
    pub turn_id: String,
    pub item_index: i32,
    /// An answer's output tokens and speed ("81 トークン · 45 tok/s"); empty when not known.
    pub stats: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuestionInfo {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<String>,
    pub secret: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadInfo {
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// In the server-side "Pinned" section.
    pub pinned: bool,
    /// `readStates[id].firstUnread` is set.
    pub unread: bool,
    /// Revision of the read state, needed to mark it read or unread.
    pub revision: String,
    /// 0 idle, 1 running, 3 system error, 4 waiting for approval or input.
    pub status: i32,
    /// parentThreadId (a child session), empty for top-level sessions.
    pub parent: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    /// The provider that serves the model (`modelProvider` of model/list); "openai" when it names none.
    pub provider: String,
    pub name: String,
    pub description: String,
    pub efforts: Vec<String>,
    pub default_effort: String,
    pub hidden: bool,
    pub is_default: bool,
    /// `availableAccessPrograms.cyber` as advertised by model/list for this caller
    /// ("standard", "daybreakBlue", "daybreakRed").
    pub programs: Vec<String>,
    /// Service tiers (id, name, description); the first speed option is always "standard".
    pub service_tiers: Vec<(String, String, String)>,
    pub default_service_tier: Option<String>,
    /// Set for models only found by probing a newer client version: the lowest version
    /// that listed them. Such models are "unverified" in InoCode.
    pub min_version: Option<String>,
}

impl ModelInfo {
    /// The model advertises a Daybreak access program for this caller.
    pub fn daybreak(&self) -> bool {
        self.programs.iter().any(|p| p.starts_with("daybreak"))
    }

    /// Program to request for a turn: the Daybreak program when the choice is on,
    /// "standard" when off, and nothing when the model advertises no programs.
    pub fn cyber_program(&self, daybreak: bool) -> Option<&'static str> {
        let has = |p: &str| self.programs.iter().any(|x| x == p);
        if daybreak {
            if has("daybreakBlue") {
                Some("daybreakBlue")
            } else if has("daybreakRed") {
                Some("daybreakRed")
            } else {
                None
            }
        } else if has("standard") {
            Some("standard")
        } else {
            None
        }
    }

    /// The service tier that the "Fast" row selects (the model's single faster tier).
    pub fn fast_tier(&self) -> Option<&str> {
        match self.service_tiers.as_slice() {
            [(id, _, _)] => Some(id.as_str()),
            _ => None,
        }
    }

    /// The model can run with or without Daybreak: a standard mode plus a Daybreak program, so
    /// the Daybreak switch means something. A Daybreak-only model (no "standard") has no switch.
    pub fn has_daybreak_variant(&self) -> bool {
        self.programs.iter().any(|p| p == "standard") && self.daybreak()
    }

    /// Program for a turn: the Daybreak program when the choice is on, "standard" when it is
    /// off, and for a model that only has a Daybreak program, that program.
    pub fn program_for(&self, daybreak: bool) -> Option<&'static str> {
        self.cyber_program(daybreak).or_else(|| {
            if self.programs.iter().any(|p| p == "standard") {
                None
            } else {
                self.cyber_program(true)
            }
        })
    }
}

/// Permission modes of the composer's permission dropdown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Perm {
    /// "Custom (config.toml)": no override, the server's own configuration applies.
    Server,
    /// "Ask for approval"
    Ask,
    /// "Approve for me": an automatic reviewer answers approval requests.
    Guardian,
    /// "Full access"
    Full,
}

impl Perm {
    pub(super) fn policy(self) -> Option<&'static str> {
        match self {
            Perm::Server => None,
            Perm::Ask | Perm::Guardian => Some("on-request"),
            Perm::Full => Some("never"),
        }
    }
    pub(super) fn sandbox_mode(self) -> Option<&'static str> {
        match self {
            Perm::Server => None,
            Perm::Ask | Perm::Guardian => Some("workspace-write"),
            Perm::Full => Some("danger-full-access"),
        }
    }
    /// Reviewer as spelled in thread/settings/update and in turn/start.
    pub(super) fn reviewer(self, turn: bool) -> Option<&'static str> {
        match self {
            Perm::Server => None,
            Perm::Guardian => Some(if turn {
                "auto_review"
            } else {
                "guardian_subagent"
            }),
            Perm::Ask | Perm::Full => Some("user"),
        }
    }
    /// What the server reports (policy, sandbox type, reviewer) mapped back to a mode.
    pub fn from_server(approval: &str, sandbox: &str, reviewer: &str) -> Perm {
        match (approval, sandbox, reviewer) {
            ("never", "dangerFullAccess", _) => Perm::Full,
            ("on-request", "workspaceWrite", "auto_review") => Perm::Guardian,
            ("on-request", "workspaceWrite", _) => Perm::Ask,
            _ => Perm::Server,
        }
    }
}

/// Thread settings chosen in the UI (the desktop client keeps these as the thread's
/// "latest thread settings" and pushes changes with thread/settings/update).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Settings {
    pub model: Option<String>,
    /// The provider of `model` (sent as modelProvider).
    pub model_provider: Option<String>,
    pub effort: Option<String>,
    /// None: not chosen. Some(None): Standard speed. Some(Some(id)): that service tier.
    pub service_tier: Option<Option<String>>,
    pub perm: Option<Perm>,
    pub daybreak: bool,
    /// Model catalog from model/list, used to resolve the program sent with each turn.
    pub programs: Vec<ModelInfo>,
    pub cwd: Option<String>,
    /// approval_policy / sandbox_mode of the server's own configuration (config/read). What
    /// "Custom" sends, so that the thread runs with the values the user configured.
    pub server_policy: Option<String>,
    pub server_sandbox: Option<String>,
    /// configRequirements/read: what the server allows (None = unrestricted).
    pub allowed_policies: Option<Vec<String>>,
    pub allowed_sandboxes: Option<Vec<String>>,
    /// model_reasoning_summary of the server's configuration; "auto" is sent when it has none
    /// (the model's own default is "none", which asks for no summary of the thinking).
    pub summary: Option<String>,
    /// (provider, model id) of a light model per provider: what makes the title of a thread.
    pub title_models: Vec<(String, String)>,
    /// Plan mode (collaborationMode "plan" is sent with each turn).
    pub plan_mode: bool,
}

impl Settings {
    /// Permissions to send with a new thread / a turn: (approval policy, sandbox mode, reviewer).
    /// Not chosen: "Ask for approval" (workspace-write), so that coding works out of the box,
    /// unless the server's requirements do not allow it, then the server's own values.
    /// "Custom": the values read from the server's configuration.
    /// Writing is meant: workspace-write or full access.
    pub fn wants_write(&self) -> bool {
        matches!(
            self.permission(false).1.as_deref(),
            Some("workspace-write") | Some("danger-full-access")
        )
    }

    pub(super) fn permission(
        &self,
        turn: bool,
    ) -> (Option<String>, Option<String>, Option<&'static str>) {
        let ok = |list: &Option<Vec<String>>, v: &str| {
            list.as_ref()
                .map(|l| l.iter().any(|x| x == v))
                .unwrap_or(true)
        };
        let perm = match self.perm {
            Some(p) => p,
            None if ok(&self.allowed_policies, "on-request")
                && ok(&self.allowed_sandboxes, "workspace-write") =>
            {
                Perm::Ask
            }
            None => Perm::Server,
        };
        match perm {
            Perm::Server => (
                self.server_policy.clone(),
                self.server_sandbox.clone(),
                None,
            ),
            p => (
                p.policy().map(str::to_string),
                p.sandbox_mode().map(str::to_string),
                p.reviewer(turn),
            ),
        }
    }
}

/// What an approval card shows (see approval.rs).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ApprovalInfo {
    pub key: String,
    /// The thread the request belongs to (the card is shown only on that thread).
    pub thread: String,
    pub title: String,
    pub detail: String,
    /// One line over the body ("3 ファイル  +12 −4").
    pub summary: String,
    /// Body lines with their kind: 0 plain, 1 added, 2 removed, 3 file header, 4 note.
    pub lines: Vec<(String, i32)>,
    /// The body is long: it can be opened to read all of it.
    pub long: bool,
    pub simple: bool,
    /// An MCP tool approval the server can remember for good ("always" is among its persist choices).
    pub persist_always: bool,
    /// Allowed this one time only.
    pub once: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Models(Vec<ModelInfo>),
    Account {
        logged_in: bool,
        label: String,
    },
    /// Context usage of the active thread (percent of the window) and a text summary.
    Usage {
        percent: i32,
        text: String,
    },
    RateLimits(String),
    /// Cumulative token totals of the thread (total, last).
    TokenTotals {
        total: i64,
        last_total: i64,
        last_output: i64,
        /// How long the latest model call took; 0 when the server does not say.
        last_ms: i64,
    },
    /// The same report, split: the thread's totals of input, cached input and output tokens.
    TokenSplit {
        input: i64,
        cached: i64,
        output: i64,
        total: i64,
    },
    /// configRequirements/read: allowed approval policies / sandbox modes (None = unrestricted).
    Requirements {
        policies: Option<Vec<String>>,
        sandboxes: Option<Vec<String>>,
    },
    /// thread.daybreakEnabled as stored by the server.
    Daybreak(bool),
    /// What the server reports for the thread that was just started or resumed.
    Applied {
        model: String,
        /// The provider the thread records; "" when the server names none.
        provider: String,
        effort: String,
        approval: String,
        sandbox: String,
        reviewer: String,
        cwd: String,
        /// The thread's Fast and Daybreak switches, from a server that keeps them per thread.
        modes: Option<(bool, bool)>,
    },
    Status(String, Level),
    Threads(Vec<ThreadInfo>),
    /// The open thread got another title (a new one is named while its first turn runs).
    ThreadTitle(String),
    ThreadActive {
        id: String,
        title: String,
    },
    /// Replace the conversation (new or resumed thread).
    History(Vec<Msg>),
    /// The answer to the last message of the person is taken back, to be written again.
    AnswerTakenBack,
    AssistantStart,
    Delta(String),
    /// Insert or update a command / tool row.
    Tool {
        id: String,
        text: String,
        detail: String,
    },
    /// Streamed text for the body of a tool row (command output, reasoning summary, plan text).
    ToolDelta {
        id: String,
        delta: String,
    },
    /// A row that is not an item: the turn's plan, the turn's file diff, a warning.
    Note {
        id: String,
        text: String,
        detail: String,
    },
    TurnStarted,
    /// The output tokens and speed of the answer just stored, for the answer on the screen.
    AnswerStats(String),
    TurnDone {
        interrupted: bool,
    },
    /// A request that needs an answer: command, file change, extra permissions, or an MCP
    /// server asking for input (decline or continue only).
    Approval(ApprovalInfo),
    /// Questions from the agent (item/tool/requestUserInput).
    Questions {
        key: String,
        items: Vec<QuestionInfo>,
    },
    ApprovalResolved(String),
    Error(String),
    /// `Command::SwitchHost` was carried out: what comes after this is of that machine.
    HostChanged,
    /// The other machine refused the password, or refuses to hear another for a while: nothing is
    /// tried again until the person acts.
    HostRefused(String),
    /// Whether this window started the server it works with, and so can restart it.
    OwnServer(bool),
    /// The machine has no folder to work in yet: the person chooses one.
    NeedFolder,
    /// The connection ended before it was known whether this message arrived, and it did not (or
    /// that cannot be told): it is the person's to send again. The items are the ones of
    /// `Command::PromptWith`; `why` is what to tell.
    Unsent {
        text: String,
        items: Vec<Value>,
        why: String,
    },
    /// Which transport is in use ("WS" or "stdio").
    Transport(String),
    /// Response to a Command::Rpc (the tag is the caller's); the error is the JSON-RPC message.
    Rpc {
        tag: String,
        result: Result<Value, String>,
    },
    /// A server notification the client does not handle itself (the `inocode/*` ones).
    Notify {
        method: String,
        params: Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decision {
    Accept,
    AcceptForSession,
    /// Allow, and the server remembers it (MCP tool approvals: persist "always").
    AcceptAlways,
    Decline,
    Cancel,
}

impl Decision {
    pub fn parse(s: &str) -> Decision {
        match s {
            "accept" => Decision::Accept,
            "session" => Decision::AcceptForSession,
            "always" => Decision::AcceptAlways,
            "cancel" => Decision::Cancel,
            _ => Decision::Decline,
        }
    }
    pub(super) fn wire(self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::AcceptForSession => "acceptForSession",
            Decision::AcceptAlways => "accept",
            Decision::Decline => "decline",
            Decision::Cancel => "cancel",
        }
    }
}

pub enum Command {
    Prompt(String),
    /// A prompt with extra UserInput items (images, mentions, skills).
    PromptWith(String, Vec<Value>),
    NewThread,
    NewThreadIn(String),
    SetSettings(Box<Settings>),
    SetDaybreak(bool),
    Login,
    OpenThread(String),
    Interrupt,
    /// Send a message into the running turn (turn/steer).
    /// Approve the last action the automatic approval review refused (thread/approveGuardianDeniedAction);
    /// the answer comes back as the rpc event "slash.approve".
    ApproveDenied,
    /// `key` names the answer: it comes back as the rpc event "prompt.steer:<key>".
    Steer {
        key: String,
        text: String,
    },
    /// Answers to an item/tool/requestUserInput request: (question id, answers).
    Answer {
        key: String,
        answers: Vec<(String, Vec<String>)>,
    },
    Approve {
        key: String,
        decision: Decision,
    },
    SwitchTransport,
    /// Work with the server of another machine, or of this one (None).
    SwitchHost(Option<crate::hosts::Host>),
    /// Stop the server this window started and start it again, with the settings saved since.
    RestartServer,
    /// Reconnect now (do not wait for the retry timer).
    Reconnect,
    /// Generic request for the screen tabs; answered with Event::Rpc.
    #[allow(dead_code)]
    Rpc {
        tag: String,
        method: String,
        params: Value,
    },
    Quit,
}

pub struct Handle {
    pub(super) tx: Sender<Command>,
    pub(super) thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Handle {
    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(cmd);
    }

    /// Stop the client and wait until the app-server child it started is gone.
    pub fn shutdown(&self) {
        let _ = self.tx.send(Command::Quit);
        if let Some(t) = self.thread.lock().ok().and_then(|mut g| g.take()) {
            let _ = t.join();
        }
    }
}

#[derive(Clone)]
pub struct Config {
    pub ws_url: String,
    pub stdio_program: String,
    pub use_stdio: bool,
    /// The other machine to start with; none for this one.
    pub host: Option<crate::hosts::Host>,
}
