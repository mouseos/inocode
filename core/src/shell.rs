//! The `shell` and `job` tools: commands run in a pseudo terminal, so they
//! can be answered and driven like a person at a terminal. All output goes
//! to a log file; the model sees the start, the end, and the screen. Design
//! and approval: docs/evidence/harness-tools.md.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{broadcast, watch};

use crate::conversation::ToolSpec;
use crate::store::SessionId;

pub(crate) const SHELL: &str = "shell";
pub(crate) const JOB: &str = "job";

const ROWS: u16 = 40;
const COLUMNS: u16 = 120;
const DEFAULT_WAIT: f64 = 30.0;
const MAX_WAIT: f64 = 600.0;
/// Lines shown from the start and from the end of a finished command.
const EDGE_LINES: usize = 20;
const LINE_CHARS: usize = 500;
/// Bytes of a command's output written to its log at most: a command that
/// never stops printing must not fill the disk. The screen keeps showing the
/// latest output.
const LOG_LIMIT: u64 = 64 * 1024 * 1024;
const LOG_CUT: &str = "\n[inocode: the log stops here at 64 MiB; the output went on]\n";

/// The tools; `sandboxed` is whether commands run confined in this turn.
pub(crate) fn specs(sandboxed: bool) -> Vec<ToolSpec> {
    let mut shell = "Run a command in a terminal in the project folder. It is never \
        killed for taking long: if it has not finished after wait_seconds, it keeps \
        running as a job and you get its screen. A finished command returns its exit \
        code, the first and last lines of its output, and the path of a log with all \
        of it; read the log for the rest. Use job to answer prompts, press keys, wait \
        longer, or stop it."
        .to_string();
    let mut properties = json!({
        "command": {"type": "string"},
        "wait_seconds": {"type": "number", "minimum": 0, "maximum": MAX_WAIT}
    });
    if sandboxed {
        shell.push_str(
            " The command can write only in the project folder and the temporary folder \
            in TMP. When the task needs a write elsewhere, do not try another way around \
            the denial: run the command again with outside_sandbox and a justification, \
            which asks for approval to run it outside the sandbox.",
        );
        properties["outside_sandbox"] = json!({
            "type": "boolean",
            "description": "Ask to run this command outside the sandbox. It runs only once approved."
        });
        properties["justification"] = json!({
            "type": "string",
            "description": "Why the command must run outside the sandbox."
        });
    }
    vec![
        ToolSpec {
            name: SHELL.into(),
            description: shell,
            parameters: json!({
                "type": "object",
                "required": ["command"],
                "properties": properties
            }),
        },
        ToolSpec {
            name: JOB.into(),
            description: "Work with a running command started by shell: type input, press \
                keys, wait for it, or stop it. Returns its screen while it runs and its \
                output once it has finished. Keys: Enter, Tab, Escape, Backspace, Delete, Up, \
                Down, Left, Right, Home, End, PageUp, PageDown, Space, Ctrl+<letter>."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {"type": "integer"},
                    "input": {"type": "string", "description": "Text typed as is, before keys."},
                    "keys": {"type": "array", "items": {"type": "string"}},
                    "wait_seconds": {"type": "number", "minimum": 0, "maximum": MAX_WAIT},
                    "stop": {"type": "boolean"}
                }
            }),
        },
    ]
}

struct Job {
    id: u64,
    command: String,
    log: PathBuf,
    started: Instant,
    screen: Mutex<vt100::Parser>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// The terminal's controlling end, kept to resize it; closed once the
    /// command has ended.
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    /// The exit code and the run time, once the command has ended and all
    /// of its output is in the log.
    ended: watch::Sender<Option<(i64, Duration)>>,
    /// Whether the model has been shown how it ended.
    reported: Mutex<bool>,
    /// The terminal's output as it comes, for the screens that watch the
    /// job; sent while `screen` is locked, so a watcher that reads the
    /// screen and subscribes under that lock misses and repeats nothing.
    output: broadcast::Sender<Vec<u8>>,
}

/// The output chunks a watcher may fall behind by before it misses some.
const OUTPUT_KEPT: usize = 1024;

/// A job as the screens list it (docs/evidence/background-jobs.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobInfo {
    pub id: u64,
    pub command: String,
    pub running: bool,
    pub exit_code: Option<i64>,
    /// How long it ran, or has run so far.
    pub duration_ms: u64,
    pub log: String,
}

impl JobInfo {
    fn of(job: &Job) -> Self {
        let ended = *job.ended.borrow();
        Self {
            id: job.id,
            command: job.command.clone(),
            running: ended.is_none(),
            exit_code: ended.map(|(code, _)| code),
            duration_ms: ended
                .map_or_else(|| job.started.elapsed(), |(_, took)| took)
                .as_millis() as u64,
            log: job.log.display().to_string(),
        }
    }
}

/// A part of a job's log, without terminal control sequences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobLog {
    pub job: JobInfo,
    pub text: String,
    /// Where `text` starts and the next part starts, in bytes of the log.
    pub offset: u64,
    pub next_offset: u64,
    /// The log's size when it was read.
    pub size: u64,
}

/// What a screen needs to follow a job: its screen now, as terminal text
/// that draws it, and the output from then on.
pub struct JobWatch {
    pub job: JobInfo,
    pub screen: String,
    pub output: broadcast::Receiver<Vec<u8>>,
    pub ended: watch::Receiver<Option<(i64, Duration)>>,
}

/// The jobs of a thread, oldest first.
pub(crate) fn list(logs: &Path, session: SessionId) -> Vec<JobInfo> {
    let Ok(registry) = registry().lock() else {
        return Vec::new();
    };
    registry
        .get(&(logs.to_path_buf(), session))
        .map(|jobs| jobs.jobs.iter().map(|job| JobInfo::of(job)).collect())
        .unwrap_or_default()
}

fn job_of(logs: &Path, session: SessionId, id: u64) -> Result<Arc<Job>, String> {
    find(&(logs.to_path_buf(), session), id).ok_or_else(|| format!("no job {id} in this thread"))
}

/// `limit` bytes of a job's log from `offset`, ending before a character
/// cut in two.
pub(crate) fn read_log(
    logs: &Path,
    session: SessionId,
    id: u64,
    offset: u64,
    limit: u64,
) -> Result<JobLog, String> {
    use std::io::Seek;
    let job = job_of(logs, session, id)?;
    let info = JobInfo::of(&job);
    let mut file = File::open(&job.log)
        .map_err(|error| format!("could not open {}: {error}", job.log.display()))?;
    let size = file
        .metadata()
        .map_err(|error| format!("could not read {}: {error}", job.log.display()))?
        .len();
    let offset = offset.min(size);
    file.seek(std::io::SeekFrom::Start(offset))
        .map_err(|error| format!("could not read {}: {error}", job.log.display()))?;
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read {}: {error}", job.log.display()))?;
    let whole = complete_utf8(&bytes);
    let next_offset = offset + whole as u64;
    Ok(JobLog {
        job: info,
        text: String::from_utf8_lossy(&bytes[..whole]).into_owned(),
        offset,
        next_offset,
        size,
    })
}

/// How many bytes of `bytes` leave no character cut at the end.
pub fn complete_utf8(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        // An invalid sequence is kept, to be replaced; only an unfinished
        // one at the end waits for the rest.
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        Err(_) => bytes.len(),
    }
}

/// Types `bytes` into a running job.
pub(crate) async fn write_to(
    logs: &Path,
    session: SessionId,
    id: u64,
    bytes: &[u8],
) -> Result<(), String> {
    let job = job_of(logs, session, id)?;
    if job.ended.borrow().is_some() {
        return Err(format!("job {id} has already ended"));
    }
    send(job, bytes.to_vec()).await
}

/// How long typing into a job may take; a program that does not read its
/// input fills the terminal's buffer and the write waits.
const SEND_WAIT: Duration = Duration::from_secs(10);

/// Writes `bytes` to the job's terminal off the runtime's threads.
async fn send(job: Arc<Job>, bytes: Vec<u8>) -> Result<(), String> {
    let id = job.id;
    let write = tokio::task::spawn_blocking(move || {
        let mut writer = job
            .writer
            .lock()
            .map_err(|_| "the job is unusable".to_string())?;
        writer
            .write_all(&bytes)
            .and_then(|()| writer.flush())
            .map_err(|error| format!("could not send to job {id}: {error}"))
    });
    match tokio::time::timeout(SEND_WAIT, write).await {
        Ok(Ok(sent)) => sent,
        Ok(Err(error)) => Err(format!("could not send to job {id}: {error}")),
        Err(_) => Err(format!(
            "job {id} did not take the input within {}s; it may not be reading it",
            SEND_WAIT.as_secs()
        )),
    }
}

/// The bytes of `input` and then of each key, by the names the `job` tool
/// takes.
pub(crate) fn typed(input: Option<&str>, keys: &[String]) -> Result<Vec<u8>, String> {
    let mut bytes = input.unwrap_or_default().as_bytes().to_vec();
    for key in keys {
        bytes.extend(key_bytes(key)?);
    }
    Ok(bytes)
}

/// Stops a job; `false` when it had already ended.
pub(crate) fn stop_job(logs: &Path, session: SessionId, id: u64) -> Result<bool, String> {
    let job = job_of(logs, session, id)?;
    if job.ended.borrow().is_some() {
        return Ok(false);
    }
    let mut killer = job.killer.lock().map_err(|_| "the job is unusable")?;
    let killed = killer.kill();
    // portable-pty 0.9.0 reports a Windows kill that succeeded as an error
    // and one that failed as success, so there the result says nothing.
    if cfg!(not(windows)) {
        killed.map_err(|error| format!("could not stop job {id}: {error}"))?;
    }
    Ok(true)
}

pub(crate) fn watch_job(logs: &Path, session: SessionId, id: u64) -> Result<JobWatch, String> {
    let job = job_of(logs, session, id)?;
    let screen = job.screen.lock().map_err(|_| "the job is unusable")?;
    let output = job.output.subscribe();
    let drawn = screen.screen().contents_formatted();
    drop(screen);
    Ok(JobWatch {
        job: JobInfo::of(&job),
        screen: drawn,
        output,
        ended: job.ended.subscribe(),
    })
}

/// A command the person runs from the input box, outside the sandbox
/// (docs/evidence/person-shell.md).
pub(crate) struct PersonJob(Arc<Job>);

impl PersonJob {
    pub(crate) fn start(place: Place<'_>, command: &str) -> Result<Self, String> {
        let folder = place
            .folder
            .filter(|folder| folder.is_dir())
            .ok_or("commands need a project folder, and this thread has none")?;
        let job = start(
            (place.logs, place.session),
            folder,
            command.to_string(),
            false,
            place.programs,
            place.activity,
        )?;
        Ok(Self(job))
    }

    pub(crate) fn id(&self) -> u64 {
        self.0.id
    }

    /// Waits for the command to end, or stops it when `cancel` is raised;
    /// gives how it ended as the model is shown a job's end, and whether it
    /// was stopped.
    pub(crate) async fn finish(self, mut cancel: watch::Receiver<bool>) -> (String, bool) {
        let job = self.0;
        let mut ended = job.ended.subscribe();
        let stopped = tokio::select! {
            () = async { drop(ended.wait_for(Option::is_some).await) } => false,
            () = cancelled(&mut cancel) => true,
        };
        if stopped && job.ended.borrow().is_none() {
            if let Ok(mut killer) = job.killer.lock() {
                let _ = killer.kill();
            }
            let mut ended = job.ended.subscribe();
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                drop(ended.wait_for(Option::is_some).await)
            })
            .await;
        }
        if let Ok(mut reported) = job.reported.lock() {
            *reported = true;
        }
        let state = *job.ended.borrow();
        let text = match state {
            Some((code, took)) => finished(&job, code, took),
            None => running(&job),
        };
        (text, stopped)
    }
}

/// Tells the thread's watchers what its jobs now are.
fn announce(key: &Key, activity: &broadcast::Sender<(SessionId, crate::Activity)>) {
    let jobs = list(&key.0, key.1);
    let _ = activity.send((key.1, crate::Activity::Jobs(jobs)));
}

/// Jobs are kept per log folder (one per database) and thread, so threads
/// of different databases in one process never see each other's jobs.
type Key = (PathBuf, SessionId);

#[derive(Default)]
struct Jobs {
    next: u64,
    jobs: Vec<Arc<Job>>,
}

fn registry() -> &'static Mutex<HashMap<Key, Jobs>> {
    static JOBS: OnceLock<Mutex<HashMap<Key, Jobs>>> = OnceLock::new();
    JOBS.get_or_init(Default::default)
}

fn find(key: &Key, id: u64) -> Option<Arc<Job>> {
    let registry = registry().lock().ok()?;
    registry
        .get(key)?
        .jobs
        .iter()
        .find(|job| job.id == id)
        .cloned()
}

/// What a tool call needs from the thread.
pub(crate) struct Place<'a> {
    pub session: SessionId,
    /// The project folder, where commands run.
    pub folder: Option<&'a Path>,
    /// Where logs are written; it also tells the database apart.
    pub logs: PathBuf,
    pub cancel: watch::Receiver<bool>,
    /// Whether commands run confined; a call that asked to run outside the
    /// sandbox reaches [`shell`] only once approved.
    pub sandboxed: bool,
    /// Folders put at the end of the command's `PATH`: the programs of the
    /// installed plugins ([`crate::plugins::programs`]).
    pub programs: Vec<PathBuf>,
    pub activity: broadcast::Sender<(SessionId, crate::Activity)>,
}

#[derive(Deserialize)]
pub(crate) struct ShellArguments {
    pub command: String,
    #[serde(default)]
    wait_seconds: Option<f64>,
    #[serde(default)]
    pub outside_sandbox: bool,
}

/// The `shell` arguments, when they parse.
pub(crate) fn shell_arguments(arguments: &str) -> Option<ShellArguments> {
    serde_json::from_str(arguments).ok()
}

/// A program whose runs only read, with the flags known not to write,
/// run another program or open a pager. A flag in `flags` ending in `*`
/// takes any rest (`--format=*`, which also allows `--format` with its value
/// as the next word); `short` lists the letters that may be
/// combined after one `-`. `positional` says whether words that are not
/// flags may follow.
struct Reader {
    name: &'static str,
    short: &'static str,
    flags: &'static [&'static str],
    positional: bool,
}

const READERS: &[Reader] = &[
    Reader {
        name: "ls",
        short: "1aAlhRrtSdFiGgnopsuvx",
        flags: &[
            "--all",
            "--almost-all",
            "--human-readable",
            "--recursive",
            "--reverse",
            "--color*",
            "--classify",
            "--directory",
            "--sort=*",
            "--time=*",
            "--full-time",
            "--group-directories-first",
            "--inode",
            "--size",
        ],
        positional: true,
    },
    Reader {
        name: "dir",
        short: "1aAlhRrtSdF",
        flags: &["--all", "--human-readable", "--recursive"],
        positional: true,
    },
    Reader {
        name: "pwd",
        short: "LP",
        flags: &[],
        positional: false,
    },
    Reader {
        name: "cat",
        short: "nAbeEsTtv",
        flags: &[
            "--number",
            "--show-all",
            "--number-nonblank",
            "--squeeze-blank",
            "--show-ends",
            "--show-tabs",
        ],
        positional: true,
    },
    Reader {
        name: "head",
        short: "nc0123456789qvz",
        flags: &["--lines=*", "--bytes=*", "--quiet", "--silent", "--verbose"],
        positional: true,
    },
    Reader {
        name: "tail",
        short: "nc0123456789qvz",
        flags: &["--lines=*", "--bytes=*", "--quiet", "--silent", "--verbose"],
        positional: true,
    },
    Reader {
        name: "wc",
        short: "lwcmL",
        flags: &[
            "--lines",
            "--words",
            "--bytes",
            "--chars",
            "--max-line-length",
        ],
        positional: true,
    },
    Reader {
        name: "grep",
        short: "rRinvwxclLoqsHhEFGzZ0123456789ABCe",
        flags: &[
            "--recursive",
            "--ignore-case",
            "--line-number",
            "--invert-match",
            "--word-regexp",
            "--line-regexp",
            "--count",
            "--files-with-matches",
            "--files-without-match",
            "--only-matching",
            "--quiet",
            "--no-messages",
            "--with-filename",
            "--no-filename",
            "--extended-regexp",
            "--fixed-strings",
            "--include=*",
            "--exclude=*",
            "--exclude-dir=*",
            "--color*",
            "--context=*",
            "--after-context=*",
            "--before-context=*",
            "--regexp=*",
            "--max-count=*",
            "-A*",
            "-B*",
            "-C*",
            "-m*",
            "-e*",
        ],
        positional: true,
    },
    Reader {
        name: "rg",
        short: "iSFwxvcClLnNHIuo0123456789ABCetgsM",
        flags: &[
            "--ignore-case",
            "--smart-case",
            "--case-sensitive",
            "--fixed-strings",
            "--word-regexp",
            "--line-regexp",
            "--invert-match",
            "--count",
            "--count-matches",
            "--files",
            "--files-with-matches",
            "--files-without-match",
            "--line-number",
            "--no-line-number",
            "--with-filename",
            "--no-filename",
            "--hidden",
            "--no-ignore",
            "--no-ignore-vcs",
            "--follow",
            "--glob=*",
            "--iglob=*",
            "--type=*",
            "--type-not=*",
            "--type-list",
            "--max-count=*",
            "--max-depth=*",
            "--max-columns=*",
            "--context=*",
            "--after-context=*",
            "--before-context=*",
            "--regexp=*",
            "--multiline",
            "--only-matching",
            "--json",
            "--color=*",
            "--heading",
            "--no-heading",
            "--trim",
            "--sort=*",
            "--sortr=*",
            "--stats",
            "--column",
            "--vimgrep",
            "--unrestricted",
            "-A*",
            "-B*",
            "-C*",
            "-m*",
            "-g*",
            "-t*",
            "-T*",
            "-e*",
            "-M*",
        ],
        positional: true,
    },
    Reader {
        name: "find",
        short: "LHP",
        flags: &[
            "-name",
            "-iname",
            "-path",
            "-ipath",
            "-wholename",
            "-iwholename",
            "-regex",
            "-iregex",
            "-type",
            "-xtype",
            "-maxdepth",
            "-mindepth",
            "-size",
            "-mtime",
            "-mmin",
            "-atime",
            "-amin",
            "-ctime",
            "-cmin",
            "-newer",
            "-empty",
            "-print",
            "-print0",
            "-printf",
            "-not",
            "-and",
            "-or",
            "-a",
            "-o",
            "-prune",
            "-follow",
            "-depth",
            "-xdev",
            "-mount",
            "-user",
            "-group",
            "-perm",
            "-readable",
            "-writable",
            "-executable",
            "-samefile",
            "-links",
            "-inum",
            "-true",
            "-false",
            "-ls",
        ],
        positional: true,
    },
    Reader {
        name: "fd",
        short: "HIiFsgLadpelt0123456789",
        flags: &[
            "--hidden",
            "--no-ignore",
            "--ignore-case",
            "--case-sensitive",
            "--fixed-strings",
            "--glob",
            "--follow",
            "--absolute-path",
            "--full-path",
            "--type=*",
            "--extension=*",
            "--max-depth=*",
            "--min-depth=*",
            "--exact-depth=*",
            "--exclude=*",
            "--size=*",
            "--changed-within=*",
            "--changed-before=*",
            "--max-results=*",
            "--color=*",
            "--list-details",
            "-t*",
            "-e*",
            "-d*",
            "-E*",
        ],
        positional: true,
    },
    Reader {
        name: "tree",
        short: "adfFLilpshDCnJ0123456789",
        flags: &[
            "--gitignore",
            "--noreport",
            "--dirsfirst",
            "-I*",
            "-P*",
            "-L*",
        ],
        positional: true,
    },
    Reader {
        name: "stat",
        short: "Lt",
        flags: &["--dereference", "--terse"],
        positional: true,
    },
    Reader {
        name: "file",
        short: "biLzk",
        flags: &["--brief", "--mime", "--mime-type", "--dereference"],
        positional: true,
    },
    Reader {
        name: "which",
        short: "a",
        flags: &["--all"],
        positional: true,
    },
    Reader {
        name: "du",
        short: "ahsckmxLd0123456789",
        flags: &[
            "--all",
            "--human-readable",
            "--summarize",
            "--total",
            "--max-depth=*",
            "--apparent-size",
            "-d*",
        ],
        positional: true,
    },
    Reader {
        name: "df",
        short: "ahHkTiPl",
        flags: &[
            "--all",
            "--human-readable",
            "--si",
            "--print-type",
            "--inodes",
            "--local",
        ],
        positional: true,
    },
    Reader {
        name: "date",
        short: "uRI",
        flags: &[
            "--utc",
            "--universal",
            "--rfc-email",
            "--iso-8601*",
            "--rfc-3339=*",
            "-I*",
        ],
        positional: false,
    },
    Reader {
        name: "whoami",
        short: "",
        flags: &[],
        positional: false,
    },
];

/// PowerShell's reading cmdlets (and their usual aliases), whose
/// parameters do not write files or run programs. `where` is
/// `Where-Object` and `type` is `Get-Content` there.
const POWERSHELL_READERS: &[&str] = &[
    "get-childitem",
    "gci",
    "get-content",
    "gc",
    "get-location",
    "gl",
    "get-item",
    "gi",
    "select-string",
    "sls",
    "test-path",
    "resolve-path",
    "rvpa",
    "get-command",
    "gcm",
    "where",
    "type",
];

/// Git's reading subcommands with their flags. Options before the
/// subcommand (`-c`, `--exec-path`, ...) are never taken as reading.
const GIT_READERS: &[Reader] = &[
    Reader {
        name: "status",
        short: "sbvzu",
        flags: &[
            "--short",
            "--branch",
            "--porcelain*",
            "--long",
            "--verbose",
            "--untracked-files*",
            "--ignored*",
            "--show-stash",
            "--no-renames",
            "--ahead-behind",
            "--no-ahead-behind",
            "-u*",
        ],
        positional: true,
    },
    Reader {
        name: "diff",
        short: "pubwRWM0123456789",
        flags: DIFF_FLAGS,
        positional: true,
    },
    Reader {
        name: "log",
        short: "pnuiEFwM0123456789",
        flags: LOG_FLAGS,
        positional: true,
    },
    Reader {
        name: "show",
        short: "puswM0123456789",
        flags: LOG_FLAGS,
        positional: true,
    },
    Reader {
        name: "blame",
        short: "wesltcfnbM",
        flags: &[
            "--porcelain",
            "--line-porcelain",
            "--root",
            "--show-name",
            "--show-number",
            "--show-email",
            "--date=*",
            "-L*",
            "-M*",
            "-C*",
        ],
        positional: true,
    },
    Reader {
        name: "rev-parse",
        short: "q",
        flags: &[
            "--show-toplevel",
            "--show-prefix",
            "--show-cdup",
            "--abbrev-ref*",
            "--short*",
            "--verify",
            "--quiet",
            "--git-dir",
            "--absolute-git-dir",
            "--git-common-dir",
            "--is-inside-work-tree",
            "--is-inside-git-dir",
            "--is-bare-repository",
            "--is-shallow-repository",
            "--symbolic",
            "--symbolic-full-name",
            "--all",
            "--branches*",
            "--tags*",
            "--remotes*",
        ],
        positional: true,
    },
    Reader {
        name: "ls-files",
        short: "cdmoiskutvfz",
        flags: &[
            "--cached",
            "--deleted",
            "--modified",
            "--others",
            "--ignored",
            "--stage",
            "--killed",
            "--unmerged",
            "--exclude=*",
            "--exclude-standard",
            "--full-name",
            "--directory",
            "--error-unmatch",
            "--recurse-submodules",
            "-x*",
        ],
        positional: true,
    },
    Reader {
        name: "grep",
        short: "nivwlLcEFPhHoqzpW0123456789ABCe",
        flags: &[
            "--line-number",
            "--ignore-case",
            "--invert-match",
            "--word-regexp",
            "--files-with-matches",
            "--files-without-match",
            "--count",
            "--extended-regexp",
            "--fixed-strings",
            "--perl-regexp",
            "--cached",
            "--untracked",
            "--no-index",
            "--heading",
            "--break",
            "--show-function",
            "--function-context",
            "--only-matching",
            "--max-depth=*",
            "--max-count=*",
            "--context=*",
            "--after-context=*",
            "--before-context=*",
            "--and",
            "--or",
            "--not",
            "--all-match",
            "--name-only",
            "--no-color",
            "--color*",
            "-A*",
            "-B*",
            "-C*",
            "-e*",
            "-m*",
        ],
        positional: true,
    },
];

const DIFF_FLAGS: &[&str] = &[
    "--stat*",
    "--numstat",
    "--shortstat",
    "--dirstat*",
    "--name-only",
    "--name-status",
    "--cached",
    "--staged",
    "--patch",
    "--no-patch",
    "--unified=*",
    "--ignore-all-space",
    "--ignore-space-change",
    "--ignore-blank-lines",
    "--color*",
    "--no-color",
    "--word-diff*",
    "--check",
    "--summary",
    "--find-renames*",
    "--find-copies*",
    "--no-renames",
    "--minimal",
    "--patience",
    "--histogram",
    "--relative*",
    "--diff-filter=*",
    "--merge-base",
    "--no-index",
    "--no-ext-diff",
    "--no-textconv",
    "--raw",
    "--abbrev*",
    "--full-index",
    "--binary",
    "--quiet",
    "--exit-code",
    "-U*",
    "-M*",
    "--",
];

const LOG_FLAGS: &[&str] = &[
    "--oneline",
    "--max-count=*",
    "--skip=*",
    "--graph",
    "--decorate*",
    "--no-decorate",
    "--all",
    "--branches*",
    "--tags*",
    "--remotes*",
    "--format=*",
    "--pretty*",
    "--author=*",
    "--committer=*",
    "--since=*",
    "--until=*",
    "--after=*",
    "--before=*",
    "--grep=*",
    "--follow",
    "--name-only",
    "--name-status",
    "--reverse",
    "--first-parent",
    "--merges",
    "--no-merges",
    "--abbrev-commit",
    "--no-abbrev-commit",
    "--date=*",
    "--relative-date",
    "--color*",
    "--no-color",
    "--stat*",
    "--numstat",
    "--shortstat",
    "--patch",
    "--no-patch",
    "--left-right",
    "--cherry-pick",
    "--no-walk*",
    "--topo-order",
    "--date-order",
    "--ignore-case",
    "--regexp-ignore-case",
    "--all-match",
    "--no-ext-diff",
    "--no-textconv",
    "--word-diff*",
    "--unified=*",
    "--diff-filter=*",
    "--find-renames*",
    "--summary",
    "--raw",
    "--full-history",
    "--simplify-by-decoration",
    "--show-signature",
    "-L*",
    "-U*",
    "-S*",
    "-G*",
    "--",
];

/// The words of a command with its quotes removed, as the shell that runs
/// it splits them: PowerShell keeps a backslash as a letter, sh takes it as an
/// escape. `None` when a quote is not closed, when sh would expand a word
/// (an unquoted `*`, `?`, `[` or a leading `~`) into file names that can
/// read as options, or when the command holds a typographic quote, which
/// PowerShell takes as a quote.
fn words(command: &str, powershell: bool) -> Option<Vec<String>> {
    if command.contains([
        '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}', '\u{201C}', '\u{201D}', '\u{201E}',
    ]) {
        return None;
    }
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                words.extend(word.take());
            }
            '\'' => {
                let text = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => text.push(c),
                    }
                }
            }
            '"' => {
                let text = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' if !powershell => text.push(chars.next()?),
                        c => text.push(c),
                    }
                }
            }
            '\\' if !powershell => word.get_or_insert_with(String::new).push(chars.next()?),
            '*' | '?' | '[' if !powershell => return None,
            '~' if !powershell && word.is_none() => return None,
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    Some(words)
}

/// Whether every word after the program is allowed for `reader`.
fn allowed(reader: &Reader, arguments: &[String]) -> bool {
    arguments.iter().all(|word| {
        let flag = word.starts_with('-') && word.len() > 1;
        if !flag {
            return reader.positional;
        }
        let listed = reader
            .flags
            .iter()
            .any(|allowed| match allowed.strip_suffix('*') {
                Some(prefix) => {
                    word.starts_with(prefix) || prefix.strip_suffix('=') == Some(word.as_str())
                }
                None => word == allowed,
            });
        let short = !word.starts_with("--")
            && word[1..]
                .chars()
                .all(|letter| reader.short.contains(letter));
        listed || short
    })
}

/// Whether `command` only reads: one plain command (no chaining, pipes,
/// redirections, substitutions, groups or variables) whose program, and
/// for git its subcommand, is on a list of reading commands, with only
/// flags known not to write, run another program or open a pager.
/// Anything else counts as a change (docs/evidence/approval-modes.md).
pub(crate) fn reads_only(command: &str) -> bool {
    reads_only_in(command, cfg!(windows))
}

fn reads_only_in(command: &str, powershell: bool) -> bool {
    if command.chars().any(|c| {
        matches!(
            c,
            ';' | '&' | '|' | '>' | '<' | '`' | '$' | '(' | ')' | '{' | '}' | '@' | '\n' | '\r'
        )
    }) {
        return false;
    }
    let Some(words) = words(command, powershell) else {
        return false;
    };
    let Some((program, arguments)) = words.split_first() else {
        return false;
    };
    let program = program.to_ascii_lowercase();
    if program == "git" {
        let Some((sub, arguments)) = arguments.split_first() else {
            return false;
        };
        return GIT_READERS
            .iter()
            .find(|reader| reader.name == sub)
            .is_some_and(|reader| allowed(reader, arguments));
    }
    if powershell && POWERSHELL_READERS.contains(&program.as_str()) {
        return true;
    }
    READERS
        .iter()
        .find(|reader| reader.name == program)
        .is_some_and(|reader| allowed(reader, arguments))
}

/// Whether `command` deletes or discards files or history: `rm`, `del`,
/// `Remove-Item` and the like, `find -delete`, and the git commands that
/// throw away work (`clean`, `reset --hard`, `checkout --`, `restore`,
/// `stash drop`, `branch -D`, forced pushes). Every program in the text is
/// looked at, also after `&&`, `|`, `xargs`, `sudo` or inside `bash -c`, so
/// a quoted mention may be taken for a command: this errs on the side of
/// asking (docs/evidence/approval-modes.md).
pub(crate) fn deletes(command: &str) -> bool {
    const BREAKS: &[char] = &[';', '&', '|', '(', ')', '{', '}', '`', '\n', '\r'];
    const DELETERS: &[&str] = &[
        "rm",
        "rmdir",
        "rd",
        "del",
        "erase",
        "unlink",
        "shred",
        "remove-item",
        "ri",
        "rimraf",
    ];
    // Words after which the next word is a program again.
    const LEADS: &[&str] = &[
        "sudo",
        "doas",
        "env",
        "exec",
        "nohup",
        "time",
        "command",
        "xargs",
        "then",
        "do",
        "else",
        "-c",
        "/c",
        "/k",
        "-command",
        "-encodedcommand",
    ];
    let spaced: String = command
        .chars()
        .map(|c| match c {
            '"' | '\'' => ' ',
            c if BREAKS.contains(&c) => '\n',
            c => c,
        })
        .collect();
    let program = |word: &str| {
        let word = word
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(word)
            .to_ascii_lowercase();
        word.strip_suffix(".exe")
            .map(str::to_string)
            .unwrap_or(word)
    };
    for segment in spaced.split('\n') {
        let words: Vec<&str> = segment.split_whitespace().collect();
        for (at, word) in words.iter().enumerate() {
            let starts = at == 0
                || LEADS.contains(&words[at - 1].to_ascii_lowercase().as_str())
                || words[at - 1].contains('=') && at == 1;
            if !starts {
                continue;
            }
            let name = program(word);
            let rest = &words[at + 1..];
            if DELETERS.contains(&name.as_str()) {
                return true;
            }
            if name == "find"
                && rest
                    .iter()
                    .any(|w| *w == "-delete" || (*w == "-exec" || *w == "-execdir"))
                && rest
                    .iter()
                    .any(|w| *w == "-delete" || DELETERS.contains(&program(w).as_str()))
            {
                return true;
            }
            if name == "git" && git_discards(rest) {
                return true;
            }
        }
    }
    false
}

/// Whether the git command with these words after `git` throws away work.
fn git_discards(words: &[&str]) -> bool {
    // Options before the subcommand, such as `-C dir`, are skipped.
    let mut words = words.iter().copied().peekable();
    while let Some(word) = words.peek() {
        if *word == "-C" || *word == "-c" {
            words.next();
            words.next();
        } else if word.starts_with('-') {
            words.next();
        } else {
            break;
        }
    }
    let Some(sub) = words.next() else {
        return false;
    };
    let rest: Vec<&str> = words.collect();
    let has = |flags: &[&str]| rest.iter().any(|word| flags.contains(word));
    let short = |letter: char| {
        rest.iter()
            .any(|word| word.starts_with('-') && !word.starts_with("--") && word.contains(letter))
    };
    match sub {
        "clean" => !has(&["-n", "--dry-run"]) && !short('n'),
        "rm" => !has(&["--cached", "-n", "--dry-run"]),
        "reset" => has(&["--hard", "--merge", "--keep"]),
        "checkout" => has(&["--", ".", "-f", "--force"]),
        "restore" => !has(&["--staged", "-S"]) || has(&["--worktree", "-W"]),
        "switch" => has(&["-f", "--force", "--discard-changes"]),
        "stash" => rest
            .first()
            .is_some_and(|word| matches!(*word, "drop" | "clear")),
        "branch" => has(&["-D", "--delete"]) || short('D'),
        "push" => {
            has(&[
                "--force",
                "--force-with-lease",
                "--delete",
                "-d",
                "--mirror",
                "--prune",
            ]) || short('f')
                || rest
                    .iter()
                    .any(|word| word.starts_with("--force") || word.starts_with('+'))
                || rest.iter().any(|word| word.starts_with(':'))
        }
        "worktree" => rest.first().is_some_and(|word| *word == "remove"),
        "filter-branch" | "filter-repo" => true,
        _ => false,
    }
}

/// Whether a `job` call types into its command, which is a change like a
/// command of its own.
pub(crate) fn job_types(arguments: &str) -> bool {
    parse::<JobArguments>(arguments).map_or(true, |arguments| {
        arguments.input.is_some_and(|input| !input.is_empty()) || !arguments.keys.is_empty()
    })
}

#[derive(Deserialize)]
struct JobArguments {
    id: u64,
    #[serde(default)]
    input: Option<String>,
    #[serde(default)]
    keys: Vec<String>,
    #[serde(default)]
    wait_seconds: Option<f64>,
    #[serde(default)]
    stop: bool,
}

fn parse<T: for<'de> Deserialize<'de>>(arguments: &str) -> Result<T, String> {
    serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))
}

fn wait_time(seconds: Option<f64>, default: f64) -> Duration {
    Duration::from_secs_f64(seconds.unwrap_or(default).clamp(0.0, MAX_WAIT))
}

pub(crate) async fn shell(place: Place<'_>, arguments: &str) -> Result<String, String> {
    let arguments: ShellArguments = parse(arguments)?;
    if arguments.command.trim().is_empty() {
        return Err("command must not be empty".into());
    }
    let folder = place
        .folder
        .filter(|folder| folder.is_dir())
        .ok_or("commands need a project folder, and this thread has none")?;
    let confined = place.sandboxed && !arguments.outside_sandbox;
    let job = start(
        (place.logs, place.session),
        folder,
        arguments.command,
        confined,
        place.programs,
        place.activity,
    )?;
    let wait = wait_time(arguments.wait_seconds, DEFAULT_WAIT);
    Ok(settle(&job, wait, place.cancel).await)
}

pub(crate) async fn job(place: Place<'_>, arguments: &str) -> Result<String, String> {
    let arguments: JobArguments = parse(arguments)?;
    let job = find(&(place.logs, place.session), arguments.id)
        .ok_or_else(|| format!("no job {} in this thread", arguments.id))?;
    let mut bytes = arguments.input.unwrap_or_default().into_bytes();
    for key in &arguments.keys {
        bytes.extend(key_bytes(key)?);
    }
    if !bytes.is_empty() {
        if job.ended.borrow().is_some() {
            return Err(format!("job {} has already ended", job.id));
        }
        send(Arc::clone(&job), bytes.clone()).await?;
    }
    if arguments.stop && job.ended.borrow().is_none() {
        let mut killer = job.killer.lock().map_err(|_| "the job is unusable")?;
        let killed = killer.kill();
        // portable-pty 0.9.0 reports a Windows kill that succeeded as an
        // error and one that failed as success, so there the result says
        // nothing.
        if cfg!(not(windows)) {
            killed.map_err(|error| format!("could not stop job {}: {error}", job.id))?;
        }
    }
    let default = if arguments.stop || !bytes.is_empty() {
        2.0
    } else {
        DEFAULT_WAIT
    };
    let wait = wait_time(arguments.wait_seconds, default);
    Ok(settle(&job, wait, place.cancel).await)
}

/// The jobs of a thread the model has not yet seen end, and the ones still
/// running, for the state shown with each request.
pub(crate) fn render_jobs(logs: &Path, session: SessionId) -> Option<String> {
    let registry = registry().lock().ok()?;
    let jobs = &registry.get(&(logs.to_path_buf(), session))?.jobs;
    let mut lines = Vec::new();
    for job in jobs {
        let reported = job.reported.lock().map(|r| *r).unwrap_or(true);
        match *job.ended.borrow() {
            Some((code, _)) if !reported => lines.push(format!(
                "- job {} ended with exit code {code}: {} (call job with its id for the output)",
                job.id,
                cut(&job.command, 200)
            )),
            Some(_) => {}
            None => lines.push(format!(
                "- job {} is running: {}",
                job.id,
                cut(&job.command, 200)
            )),
        }
    }
    (!lines.is_empty()).then(|| format!("Jobs:\n{}\n", lines.join("\n")))
}

/// Stops every command a thread still runs.
pub(crate) fn stop_all(logs: &Path, session: SessionId) {
    let Ok(registry) = registry().lock() else {
        return;
    };
    let Some(jobs) = registry.get(&(logs.to_path_buf(), session)) else {
        return;
    };
    for job in &jobs.jobs {
        if job.ended.borrow().is_none() {
            if let Ok(mut killer) = job.killer.lock() {
                let _ = killer.kill();
            }
        }
    }
}

fn start(
    key: Key,
    folder: &Path,
    command: String,
    confined: bool,
    programs: Vec<PathBuf>,
    activity: broadcast::Sender<(SessionId, crate::Activity)>,
) -> Result<Arc<Job>, String> {
    let id = {
        let mut registry = registry().lock().map_err(|_| "the job list is unusable")?;
        let jobs = registry.entry(key.clone()).or_default();
        jobs.next += 1;
        jobs.next
    };
    let logs = key.0.join(format!("thread-{}", key.1 .0));
    std::fs::create_dir_all(&logs)
        .map_err(|error| format!("could not create {}: {error}", logs.display()))?;
    let log = new_log(&logs, id)?;
    let temp = logs.join("tmp");
    std::fs::create_dir_all(&temp)
        .map_err(|error| format!("could not create {}: {error}", temp.display()))?;
    let roots = crate::sandbox::Roots {
        folder: folder.to_path_buf(),
        temp: temp.clone(),
        programs: programs.clone(),
    };
    let argv = if confined {
        crate::sandbox::confine(&shell_command(&command), &roots)?
    } else {
        shell_command(&command)
    };
    let mut env: Vec<(String, OsString)> = vec![("TERM".into(), "xterm-256color".into())];
    // A pager would wait for keys, and `less` runs commands typed into it.
    for (name, value) in [("GIT_PAGER", "cat"), ("PAGER", "cat"), ("LESSSECURE", "1")] {
        env.push((name.into(), value.into()));
    }
    for name in ["TMP", "TEMP", "TMPDIR"] {
        env.push((name.into(), temp.clone().into_os_string()));
    }
    let (registered, announced) = (key.clone(), activity.clone());
    launch(
        Launch {
            id,
            command,
            argv,
            folder,
            env,
            programs,
            size: (ROWS, COLUMNS),
            log,
            answers_cursor: true,
        },
        move |job| {
            registry()
                .lock()
                .map_err(|_| "the job list is unusable")?
                .entry(registered.clone())
                .or_default()
                .jobs
                .push(Arc::clone(job));
            announce(&registered, &announced);
            Ok(())
        },
        move || announce(&key, &activity),
    )
}

/// What a command in a pseudo terminal is started with.
struct Launch<'a> {
    id: u64,
    /// The command as it is shown.
    command: String,
    argv: Vec<String>,
    folder: &'a Path,
    env: Vec<(String, OsString)>,
    /// Folders put at the end of `PATH`.
    programs: Vec<PathBuf>,
    /// Rows and columns.
    size: (u16, u16),
    log: (PathBuf, File),
    /// Whether the terminal's questions for the cursor position are
    /// answered here; a terminal shown on a screen has its emulator answer.
    answers_cursor: bool,
}

/// `path` with `programs` after it, so that a plugin's program never takes
/// the place of one the person has.
fn path_with(path: Option<&OsStr>, programs: &[PathBuf]) -> Result<OsString, String> {
    let folders = std::env::split_paths(path.unwrap_or_default());
    std::env::join_paths(folders.chain(programs.iter().cloned()))
        .map_err(|error| format!("could not add the plugins' programs to PATH: {error}"))
}

/// Starts `launch` in a pseudo terminal. `register` is given the job before
/// any of its output is read; `ended` runs once it has ended and all of its
/// output is in the log.
fn launch(
    launch: Launch<'_>,
    register: impl FnOnce(&Arc<Job>) -> Result<(), String>,
    ended: impl FnOnce() + Send + 'static,
) -> Result<Arc<Job>, String> {
    let (rows, cols) = launch.size;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| format!("could not open a terminal: {error:#}"))?;
    let mut builder = CommandBuilder::from_argv(launch.argv.into_iter().map(Into::into).collect());
    builder.cwd(launch.folder);
    for (name, value) in launch.env {
        builder.env(name, value);
    }
    if !launch.programs.is_empty() {
        let path = path_with(builder.get_env("PATH"), &launch.programs)?;
        builder.env("PATH", path);
    }
    let mut child = pair
        .slave
        .spawn_command(builder)
        .map_err(|error| format!("could not start the command: {error:#}"))?;
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| format!("could not read the terminal: {error:#}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| format!("could not write to the terminal: {error:#}"))?;
    let (ended_tx, _) = watch::channel(None);
    let (log, file) = launch.log;
    let job = Arc::new(Job {
        id: launch.id,
        command: launch.command,
        log,
        started: Instant::now(),
        screen: Mutex::new(vt100::Parser::new(nonzero(rows), nonzero(cols), 0)),
        writer: Mutex::new(writer),
        killer: Mutex::new(child.clone_killer()),
        master: Mutex::new(Some(pair.master)),
        ended: ended_tx,
        reported: Mutex::new(false),
        output: broadcast::channel(OUTPUT_KEPT).0,
    });
    if let Err(error) = register(&job) {
        let _ = child.kill();
        return Err(error);
    }

    let copier = {
        let job = Arc::clone(&job);
        let answers_cursor = launch.answers_cursor;
        std::thread::spawn(move || copy(reader, file, &job, answers_cursor))
    };
    let waiter = Arc::clone(&job);
    std::thread::spawn(move || {
        let code = child
            .wait()
            .map(|status| i64::from(status.exit_code()))
            .unwrap_or(-1);
        // The terminal stays open until the command ends; closing it then
        // lets the copier see the end of the output on every platform.
        std::thread::sleep(Duration::from_millis(100));
        let master = waiter
            .master
            .lock()
            .ok()
            .and_then(|mut master| master.take());
        drop(master);
        let _ = copier.join();
        waiter
            .ended
            .send_replace(Some((code, waiter.started.elapsed())));
        ended();
    });
    Ok(job)
}

/// The terminals the person opened on a screen, by their handle; kept per
/// log folder like the jobs (docs/evidence/gui-thread-features.md).
type Terminals = Mutex<HashMap<(PathBuf, String), Arc<Job>>>;

fn terminals() -> &'static Terminals {
    static TERMINALS: OnceLock<Terminals> = OnceLock::new();
    TERMINALS.get_or_init(Default::default)
}

fn terminal(logs: &Path, handle: &str) -> Result<Arc<Job>, String> {
    terminals()
        .lock()
        .map_err(|_| "the terminal list is unusable")?
        .get(&(logs.to_path_buf(), handle.to_string()))
        .cloned()
        .ok_or_else(|| format!("no running terminal {handle}"))
}

/// A terminal the person opens on a screen.
pub(crate) struct TerminalStart {
    /// The screen's name for it, unique among the running terminals.
    pub handle: String,
    pub argv: Vec<String>,
    pub folder: PathBuf,
    pub env: Vec<(String, String)>,
    pub rows: u16,
    pub columns: u16,
}

/// Starts a terminal outside the sandbox and outside any thread. Its output
/// and its end are sent as `process_outputDelta` and `process_exited`
/// activity; it is forgotten once it has ended.
pub(crate) fn start_terminal(
    logs: &Path,
    start: TerminalStart,
    activity: broadcast::Sender<(SessionId, crate::Activity)>,
) -> Result<(), String> {
    let key = (logs.to_path_buf(), start.handle.clone());
    let folder = logs.join("terminals");
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("could not create {}: {error}", folder.display()))?;
    let id = {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    };
    let log = new_log(&folder, id)?;
    let mut output = None;
    let registered = key.clone();
    let job = launch(
        Launch {
            id,
            command: start.argv.join(" "),
            argv: start.argv,
            folder: &start.folder,
            env: start
                .env
                .into_iter()
                .map(|(name, value)| (name, value.into()))
                .collect(),
            programs: Vec::new(),
            size: (start.rows, start.columns),
            log,
            answers_cursor: false,
        },
        |job| {
            let mut terminals = terminals()
                .lock()
                .map_err(|_| "the terminal list is unusable")?;
            if terminals.contains_key(&registered) {
                return Err(format!("a terminal {} is already running", registered.1));
            }
            output = Some(job.output.subscribe());
            terminals.insert(registered, Arc::clone(job));
            Ok(())
        },
        || {},
    )?;
    let Some(mut output) = output else {
        return Ok(());
    };
    let mut ended = job.ended.subscribe();
    let handle = start.handle;
    tokio::spawn(async move {
        use tokio::sync::broadcast::error::{RecvError, TryRecvError};
        let send = |bytes: Vec<u8>| {
            use base64::Engine;
            let params = serde_json::json!({
                "processHandle": handle,
                "deltaBase64": base64::engine::general_purpose::STANDARD.encode(bytes),
            });
            let _ = activity.send((
                SessionId(0),
                crate::Activity::Notify {
                    event: "process_outputDelta",
                    params,
                },
            ));
        };
        let code = loop {
            tokio::select! {
                chunk = output.recv() => match chunk {
                    Ok(bytes) => send(bytes),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break None,
                },
                state = ended.wait_for(Option::is_some) => {
                    let code = state.ok().and_then(|state| (*state).map(|(code, _)| code));
                    // All output was sent before the end was set.
                    loop {
                        match output.try_recv() {
                            Ok(bytes) => send(bytes),
                            Err(TryRecvError::Lagged(_)) => {}
                            Err(_) => break,
                        }
                    }
                    break code;
                }
            }
        };
        // Forgotten before its end is told, so the handle can be used again.
        if let Ok(mut terminals) = terminals().lock() {
            if terminals
                .get(&key)
                .is_some_and(|kept| Arc::ptr_eq(kept, &job))
            {
                terminals.remove(&key);
            }
        }
        // Its screen has shown the output, and nothing else reads the log.
        let _ = tokio::fs::remove_file(&job.log).await;
        let _ = activity.send((
            SessionId(0),
            crate::Activity::Notify {
                event: "process_exited",
                params: serde_json::json!({ "processHandle": handle, "exitCode": code.unwrap_or(-1) }),
            },
        ));
    });
    Ok(())
}

/// Types `bytes` into a running terminal.
pub(crate) async fn write_terminal(
    logs: &Path,
    handle: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    send(terminal(logs, handle)?, bytes).await
}

/// Gives a running terminal a new size.
pub(crate) fn resize_terminal(
    logs: &Path,
    handle: &str,
    rows: u16,
    columns: u16,
) -> Result<(), String> {
    let job = terminal(logs, handle)?;
    let master = job.master.lock().map_err(|_| "the terminal is unusable")?;
    let Some(master) = master.as_ref() else {
        return Err(format!("terminal {handle} has ended"));
    };
    master
        .resize(PtySize {
            rows,
            cols: columns,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| format!("could not resize terminal {handle}: {error:#}"))?;
    if let Ok(mut screen) = job.screen.lock() {
        screen.set_size(nonzero(rows), nonzero(columns));
    }
    Ok(())
}

/// Stops a running terminal.
pub(crate) fn kill_terminal(logs: &Path, handle: &str) -> Result<(), String> {
    let job = terminal(logs, handle)?;
    let mut killer = job.killer.lock().map_err(|_| "the terminal is unusable")?;
    let killed = killer.kill();
    // As in stop_job: on Windows portable-pty's result says nothing.
    if cfg!(not(windows)) {
        killed.map_err(|error| format!("could not stop terminal {handle}: {error}"))?;
    }
    Ok(())
}

/// A new log file for job `id`. Job numbers start again with each process,
/// so the name also carries the start time, and an existing log is never
/// replaced: the logs named in stored conversations keep their output.
fn new_log(logs: &Path, id: u64) -> Result<(PathBuf, File), String> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    for attempt in 0u32.. {
        let name = match attempt {
            0 => format!("job-{id}-{stamp}.log"),
            n => format!("job-{id}-{stamp}-{n}.log"),
        };
        let log = logs.join(name);
        match File::options().write(true).create_new(true).open(&log) {
            Ok(file) => return Ok((log, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("could not create {}: {error}", log.display())),
        }
    }
    unreachable!("some name is free")
}

/// The shell commands run in, as the model is told.
#[cfg(windows)]
pub(crate) const COMMAND_SHELL: &str =
    "Windows PowerShell (powershell.exe); use PowerShell commands \
    and syntax, not Unix ones";

#[cfg(not(windows))]
pub(crate) const COMMAND_SHELL: &str = "sh (sh -c); use POSIX shell syntax";

#[cfg(windows)]
pub(crate) fn shell_command(command: &str) -> Vec<String> {
    [
        "powershell.exe",
        "-NoLogo",
        "-NoProfile",
        "-Command",
        command,
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(not(windows))]
pub(crate) fn shell_command(command: &str) -> Vec<String> {
    ["sh", "-c", command].map(String::from).to_vec()
}

/// Copies the terminal's output to the screen and, without terminal
/// control sequences, to the log.
fn copy(mut reader: Box<dyn Read + Send>, file: File, job: &Job, answers_cursor: bool) {
    let mut log = CappedLog {
        out: strip_ansi_escapes::Writer::new(file),
        written: 0,
        limit: LOG_LIMIT,
    };
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let chunk = &buffer[..read];
                let cursor = job.screen.lock().ok().map(|mut screen| {
                    screen.process(chunk);
                    let _ = job.output.send(chunk.to_vec());
                    screen.screen().cursor_position()
                });
                // Windows' pseudo console asks where the cursor is and
                // waits for the answer before it runs the command.
                if let Some((row, column)) = cursor.filter(|_| answers_cursor && asks_cursor(chunk))
                {
                    if let Ok(mut writer) = job.writer.lock() {
                        let answer = format!("[{};{}R", row + 1, column + 1);
                        let _ = writer.write_all(answer.as_bytes());
                        let _ = writer.flush();
                    }
                }
                log.write(chunk);
            }
        }
    }
    let _ = log.out.flush();
}

/// A log that takes `limit` bytes at most, then notes that it stopped.
struct CappedLog<W: Write> {
    out: W,
    written: u64,
    limit: u64,
}

impl<W: Write> CappedLog<W> {
    fn write(&mut self, chunk: &[u8]) {
        if self.written >= self.limit {
            return;
        }
        self.written += chunk.len() as u64;
        let _ = self.out.write_all(chunk);
        if self.written >= self.limit {
            let _ = self.out.write_all(LOG_CUT.as_bytes());
        }
    }
}

fn asks_cursor(chunk: &[u8]) -> bool {
    chunk.windows(4).any(|window| window == b"[6n")
}

/// Waits for the job to end, at most `wait` and never past a cancelled
/// turn, then describes it.
async fn settle(job: &Job, wait: Duration, mut cancel: watch::Receiver<bool>) -> String {
    let mut ended = job.ended.subscribe();
    tokio::select! {
        _ = tokio::time::timeout(wait, ended.wait_for(Option::is_some)) => {}
        () = cancelled(&mut cancel) => {}
    }
    let state = *job.ended.borrow();
    match state {
        Some((code, took)) => {
            if let Ok(mut reported) = job.reported.lock() {
                *reported = true;
            }
            finished(job, code, took)
        }
        None => running(job),
    }
}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    loop {
        if *cancel.borrow_and_update() {
            return;
        }
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

fn finished(job: &Job, code: i64, took: Duration) -> String {
    let log = LogEdges::read(&job.log);
    let mut answer = format!(
        "Job {} ended with exit code {code} after {:.1}s. Its {} lines of output are in {}.",
        job.id,
        took.as_secs_f64(),
        log.count,
        job.log.display()
    );
    let first: Vec<&str> = log.first.iter().map(String::as_str).collect();
    if log.count <= EDGE_LINES * 2 {
        answer.push_str(&edges(&first));
    } else {
        let last: Vec<&str> = log.last.iter().map(String::as_str).collect();
        answer.push_str(&format!(
            "\n{}\n… {} lines not shown …\n{}",
            show(&first[..EDGE_LINES]),
            log.count - EDGE_LINES * 2,
            show(&last)
        ));
    }
    answer
}

/// A log's line count and its first and last lines, read a buffer at a
/// time so a long log is never held whole. `\r\n` and a lone `\r` end a
/// line as `\n` does.
struct LogEdges {
    count: usize,
    first: Vec<String>,
    last: std::collections::VecDeque<String>,
}

impl LogEdges {
    fn read(path: &Path) -> Self {
        use std::io::Read;
        let mut log = LogEdges {
            count: 0,
            first: Vec::new(),
            last: std::collections::VecDeque::new(),
        };
        let Ok(mut file) = std::fs::File::open(path) else {
            return log;
        };
        // Bytes kept of one line; a line is cut to `LINE_CHARS` when shown.
        let keep = LINE_CHARS * 4;
        let mut line: Vec<u8> = Vec::new();
        let mut open = false;
        let mut after_cr = false;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            for &byte in &buffer[..read] {
                match byte {
                    b'\n' if after_cr => after_cr = false,
                    b'\n' | b'\r' => {
                        log.push(&line);
                        line.clear();
                        open = false;
                        after_cr = byte == b'\r';
                    }
                    byte => {
                        after_cr = false;
                        open = true;
                        if line.len() < keep {
                            line.push(byte);
                        }
                    }
                }
            }
        }
        if open {
            log.push(&line);
        }
        log
    }

    fn push(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        self.count += 1;
        if self.first.len() < EDGE_LINES * 2 {
            self.first.push(text.clone().into_owned());
        }
        // The line that falls out of the window holds the new one, so a
        // long log is not one allocation per line.
        let mut kept = if self.last.len() == EDGE_LINES {
            self.last.pop_front().unwrap_or_default()
        } else {
            String::new()
        };
        kept.clear();
        kept.push_str(&text);
        self.last.push_back(kept);
    }
}

fn show(lines: &[&str]) -> String {
    lines
        .iter()
        .map(|line| cut(line, LINE_CHARS))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The whole output when it is short; otherwise its first and last lines.
fn edges(lines: &[&str]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    if lines.len() <= EDGE_LINES * 2 {
        return format!("\n{}", show(lines));
    }
    format!(
        "\n{}\n… {} lines not shown …\n{}",
        show(&lines[..EDGE_LINES]),
        lines.len() - EDGE_LINES * 2,
        show(&lines[lines.len() - EDGE_LINES..])
    )
}

fn running(job: &Job) -> String {
    let screen = job
        .screen
        .lock()
        .map(|parser| parser.screen().contents())
        .unwrap_or_default();
    let screen = screen.trim_end();
    format!(
        "Job {} is still running after {:.1}s (output so far in {}). Its screen:\n{}",
        job.id,
        job.started.elapsed().as_secs_f64(),
        job.log.display(),
        if screen.is_empty() { "(empty)" } else { screen }
    )
}

const fn nonzero(value: u16) -> std::num::NonZeroU16 {
    match std::num::NonZeroU16::new(value) {
        Some(value) => value,
        None => std::num::NonZeroU16::MIN,
    }
}

fn key_bytes(key: &str) -> Result<Vec<u8>, String> {
    let bytes: &[u8] = match key {
        "Enter" => b"\r",
        "Tab" => b"\t",
        "Escape" => b"\x1b",
        "Backspace" => b"\x7f",
        "Delete" => b"\x1b[3~",
        "Up" => b"\x1b[A",
        "Down" => b"\x1b[B",
        "Right" => b"\x1b[C",
        "Left" => b"\x1b[D",
        "Home" => b"\x1b[H",
        "End" => b"\x1b[F",
        "PageUp" => b"\x1b[5~",
        "PageDown" => b"\x1b[6~",
        "Space" => b" ",
        _ => {
            if let Some(letter) = key.strip_prefix("Ctrl+") {
                let mut chars = letter.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    if c.is_ascii_alphabetic() {
                        return Ok(vec![c.to_ascii_lowercase() as u8 & 0x1f]);
                    }
                }
            }
            return Err(format!("unknown key {key}"));
        }
    };
    Ok(bytes.to_vec())
}

/// `text` cut to its first `chars` characters, with `…` when it was longer.
pub(crate) fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn plugins_programs_come_after_the_persons_own() {
        let folders = ["own", "press"].map(PathBuf::from);
        let path = path_with(Some(OsStr::new("own")), &folders[1..]).expect("path");
        assert_eq!(std::env::split_paths(&path).collect::<Vec<_>>(), folders);
    }

    #[test]
    fn commands_that_delete_or_discard_are_told_apart() {
        for command in [
            "rm -rf build",
            "cd src && rm old.rs",
            "find . -name '*.tmp' -delete",
            "find . -name '*.o' -exec rm {} +",
            "ls | xargs rm",
            "sudo rm /tmp/x",
            "bash -c \"rm -rf out\"",
            "cmd /c del /q out\\*",
            "Remove-Item -Recurse dist",
            "/bin/rm a",
            "git clean -fd",
            "git -C repo clean -xdf",
            "git reset --hard HEAD~1",
            "git checkout -- src/main.rs",
            "git checkout .",
            "git restore src/main.rs",
            "git stash drop",
            "git branch -D topic",
            "git push --force origin main",
            "git push -f",
            "git push origin +main",
            "git push origin :old",
            "git rm notes.txt",
        ] {
            assert!(deletes(command), "{command}");
        }
        for command in [
            "ls -la",
            "cargo build",
            "git status",
            "git clean -n",
            "git reset HEAD file",
            "git restore --staged file",
            "git checkout main",
            "git push origin main",
            "git rm --cached notes.txt",
            "git branch topic",
            "find . -name '*.rs'",
            "npm run format",
            "echo done",
        ] {
            assert!(!deletes(command), "{command}");
        }
    }
    use super::*;

    #[test]
    fn a_log_stops_at_its_limit_with_a_note() {
        let mut log = CappedLog {
            out: Vec::new(),
            written: 0,
            limit: 10,
        };
        log.write(b"123456");
        log.write(b"789012");
        log.write(b"never");
        let text = String::from_utf8(log.out).expect("text");
        assert_eq!(text, format!("123456789012{LOG_CUT}"));
    }

    #[test]
    fn only_plain_reading_commands_count_as_reading() {
        for powershell in [false, true] {
            for command in [
                "ls -la",
                "git status",
                "git log --oneline -5",
                "git diff --stat HEAD~1",
                "git grep -n TODO",
                "rg -n TODO src",
                "rg 'a b' --glob '*.rs'",
                "find . -name '*.rs' -type f",
                "fd -e rs src",
                "head -n 20 README.md",
            ] {
                assert!(reads_only_in(command, powershell), "{command}");
            }
            for command in [
                "mkdir x",
                "git push",
                "git branch -D old",
                "git -c core.pager=sh log",
                "git diff --output=x",
                "git diff --ext-diff",
                "git grep -O TODO",
                "git grep -Ovim TODO",
                "rg --pre ./evil TODO",
                "rg --pre=./evil TODO",
                "rg -z TODO",
                "fd -x rm",
                "fd --exec rm",
                "find . -name x -delete",
                "find . -exec rm {} ;",
                "find . -fprint out",
                "file -C -m x",
                "date 010100002030",
                "cat a > b",
                "ls | xargs rm",
                "ls; rm -rf .",
                "cat $(echo x)",
                "Get-Content (Remove-Item x)",
                "Get-Content @(Remove-Item x)",
                "Get-Content $env:USERPROFILE\\.ssh\\id_rsa",
                "rg 'unclosed",
                "",
            ] {
                assert!(!reads_only_in(command, powershell), "{command}");
            }
        }
        assert!(reads_only_in("Get-ChildItem -Recurse -Filter *.rs", true));
        assert!(reads_only_in("Get-Content src\\main.rs", true));
        assert!(!reads_only_in("Get-ChildItem -Recurse", false));
        assert!(
            !reads_only_in("rg -\\-pre=x TODO", false),
            "an escape makes --pre"
        );
        assert!(
            !reads_only_in("rg --'pre'=x TODO", true),
            "quotes make --pre"
        );
        // sh expands these into file names, which can be options.
        for command in ["rg TODO *", "git diff src/?", "cat [a]*", "cat ~/x"] {
            assert!(!reads_only_in(command, false), "{command}");
        }
        assert!(reads_only_in("rg 'a.*b' src", false));
        assert!(
            !reads_only_in("rg \u{201C}--pre=./evil\u{201D} TODO", true),
            "PowerShell takes typographic quotes as quotes"
        );
    }

    #[test]
    fn typing_into_a_job_is_a_change_and_waiting_is_not() {
        assert!(job_types(r#"{"id": 1, "input": "!sh\n"}"#));
        assert!(job_types(r#"{"id": 1, "keys": ["Enter"]}"#));
        assert!(!job_types(r#"{"id": 1, "wait_seconds": 5}"#));
        assert!(!job_types(r#"{"id": 1, "stop": true, "input": ""}"#));
        assert!(job_types("not json"));
    }

    #[test]
    fn a_log_is_never_replaced() {
        let dir = crate::test_output::tempdir().expect("dir");
        std::fs::write(dir.path().join("old.log"), "kept").expect("write");
        let (first, _) = new_log(dir.path(), 1).expect("log");
        let (second, _) = new_log(dir.path(), 1).expect("log");
        assert_ne!(first, second);
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("job-1-") && name.ends_with(".log"),
            "{name}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("old.log")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn keys_become_terminal_bytes() {
        assert_eq!(key_bytes("Enter").unwrap(), b"\r");
        assert_eq!(key_bytes("Up").unwrap(), b"\x1b[A");
        assert_eq!(key_bytes("Ctrl+C").unwrap(), vec![3]);
        assert_eq!(key_bytes("Ctrl+c").unwrap(), vec![3]);
        assert_eq!(key_bytes("F13").unwrap_err(), "unknown key F13");
    }

    #[test]
    fn long_output_shows_its_first_and_last_lines() {
        let owned: Vec<String> = (1..=50).map(|n| format!("line {n}")).collect();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let shown = edges(&lines);
        assert!(shown.starts_with("\nline 1\n"));
        assert!(shown.contains("line 20\n… 10 lines not shown …\nline 31\n"));
        assert!(shown.ends_with("line 50"));
        assert_eq!(edges(&lines[..3]), "\nline 1\nline 2\nline 3");
    }

    #[test]
    fn a_log_is_read_in_parts_with_the_lines_text_lines_gives() {
        let dir = crate::test_output::tempdir().expect("dir");
        let path = dir.path().join("job.log");
        for text in ["", "a", "a\n", "a\r\nb\rc\n\nd", "\n", "x\r\n\r\ny"] {
            std::fs::write(&path, text).expect("write");
            let log = LogEdges::read(&path);
            let normal = text.replace("\r\n", "\n").replace('\r', "\n");
            let expected: Vec<&str> = normal.lines().collect();
            assert_eq!(log.count, expected.len(), "{text:?}");
            assert_eq!(log.first, expected, "{text:?}");
        }
        let long: String = (1..=50).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, long).expect("write");
        let log = LogEdges::read(&path);
        assert_eq!(log.count, 50);
        assert_eq!(log.first.len(), EDGE_LINES * 2);
        assert_eq!(log.last.front().map(String::as_str), Some("line 31"));
    }

    #[tokio::test]
    async fn a_terminal_takes_input_and_a_new_size_and_reports_its_end() {
        use base64::Engine;
        let dir = crate::test_output::tempdir().expect("dir");
        let (activity, mut seen) = broadcast::channel(1024);
        let argv: Vec<String> = match cfg!(windows) {
            true => vec!["cmd.exe".into(), "/q".into()],
            false => vec!["sh".into()],
        };
        let start = |handle: &str| TerminalStart {
            handle: handle.to_string(),
            argv: argv.clone(),
            folder: dir.path().to_path_buf(),
            env: Vec::new(),
            rows: 10,
            columns: 40,
        };
        start_terminal(dir.path(), start("t1"), activity.clone()).expect("start");
        let twice = start_terminal(dir.path(), start("t1"), activity.clone());
        assert!(twice.unwrap_err().contains("already running"));
        resize_terminal(dir.path(), "t1", 30, 100).expect("resize");
        assert_eq!(
            terminal(dir.path(), "t1")
                .unwrap()
                .screen
                .lock()
                .unwrap()
                .screen()
                .size(),
            (nonzero(30), nonzero(100))
        );
        write_terminal(dir.path(), "t1", b"echo marker-ok\rexit\r".to_vec())
            .await
            .expect("write");
        let mut output = Vec::new();
        let code = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let (_, crate::Activity::Notify { event, params }) = seen.recv().await.unwrap()
                else {
                    continue;
                };
                assert_eq!(params["processHandle"], "t1");
                if event != "process_outputDelta" {
                    break params["exitCode"].clone();
                }
                let chunk = base64::engine::general_purpose::STANDARD
                    .decode(params["deltaBase64"].as_str().unwrap())
                    .unwrap();
                // The screen's emulator answers where the cursor is; on
                // Windows the terminal waits for that answer.
                if asks_cursor(&chunk) {
                    write_terminal(dir.path(), "t1", b"\x1b[1;1R".to_vec())
                        .await
                        .expect("answer");
                }
                output.extend(chunk);
            }
        })
        .await
        .expect("the terminal ends");
        assert_eq!(code, 0);
        assert!(String::from_utf8_lossy(&output).contains("marker-"));
        assert!(terminal(dir.path(), "t1").is_err());
        assert!(kill_terminal(dir.path(), "t1").is_err());
    }
}
