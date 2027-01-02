//! Client for inocode-server: JSON frames over TCP (README "プロトコル"), opened with the token
//! the server writes to `~/.inocode/server-token` when it starts. When no server answers on the
//! port of `~/.inocode/settings.json`, one is started and stopped again with the GUI.
//!
//! The screens were written against another server's methods; the ones the inocode server has
//! are translated here (`translate`), and the others are answered with an error that names them.

use super::ino_rpc::{
    convert, gui_provider, models_in_codex_shape, server_provider, translate, Conv, Ctx,
    Translation, NOTICES,
};
use super::mock::mock_rpc;
use super::remote::{self, Failure, Remote};
use super::*;
use crate::hosts::Host;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command as Proc, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HEADER: usize = 16;
const MAX_FRAME: usize = 16 * 1024 * 1024;
const SERVER_START: Duration = Duration::from_secs(30);

/// The data folder of the server this window starts and connects to.
pub(crate) fn home() -> PathBuf {
    #[cfg(target_os = "android")]
    return crate::platform::home().join(".inocode");
    #[cfg(not(target_os = "android"))]
    crate::home::folder().unwrap_or_default()
}

/// The port of `settings.json` (`server.port`), else the data folder's.
pub(crate) fn port() -> u16 {
    std::fs::read_to_string(home().join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.pointer("/server/port").and_then(Value::as_u64))
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or_else(crate::home::default_port)
}

/// `inocode-server` to start: `INOCODE_SERVER`, next to this executable, the build folders of
/// this workspace, then PATH.
fn server_binary() -> Result<PathBuf, String> {
    let name = if cfg!(windows) {
        "inocode-server.exe"
    } else {
        "inocode-server"
    };
    if let Some(p) = std::env::var_os("INOCODE_SERVER").map(PathBuf::from) {
        return if p.is_file() {
            Ok(p)
        } else {
            Err(crate::i18n::trf(
                "INOCODE_SERVER のファイルがありません: {}",
                &[&p.display()],
            ))
        };
    }
    let exe = std::env::current_exe().ok();
    // Installed, the server is beside the GUI.
    if let Some(beside) = exe.as_ref().and_then(|e| e.parent()).map(|d| d.join(name)) {
        if beside.is_file() {
            return Ok(beside);
        }
    }
    // In a build folder, the most recently built of the profiles near the GUI, so an old
    // build of another profile is not started instead.
    let built = exe
        .iter()
        .flat_map(|e| e.ancestors().skip(2).take(2))
        .flat_map(|dir| ["release", "debug", "gui"].map(|profile| dir.join(profile).join(name)))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, p)| p);
    if let Some(p) = built {
        return Ok(p);
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| {
            std::env::split_paths(&path)
                .map(|d| d.join(name))
                .collect::<Vec<_>>()
        })
        .find(|p| p.is_file())
        .ok_or_else(|| {
            crate::i18n::trf(
                "{} が見つかりません（INOCODE_SERVER で場所を指定できます）",
                &[&name],
            )
        })
}

/// The file the server the GUI starts writes its output to: `~/.inocode/logs/server.log`. A log
/// past [`LOG_KEPT`] bytes is moved to `server.log.1` (replacing the one before) at the start.
fn server_log() -> Option<std::fs::File> {
    let folder = home().join("logs");
    std::fs::create_dir_all(&folder).ok()?;
    let path = folder.join("server.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_KEPT) {
        let _ = std::fs::rename(&path, folder.join("server.log.1"));
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let _ = writeln!(file, "--- server started {}", utc_now());
    Some(file)
}

const LOG_KEPT: u64 = 5 * 1024 * 1024;

/// The time now as `YYYY-MM-DD hh:mm:ss UTC`.
fn utc_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, of_day) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to a civil date (Howard Hinnant's `civil_from_days`).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        of_day / 3600,
        of_day / 60 % 60,
        of_day % 60
    )
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn start_server() -> Result<Child, String> {
    let binary = server_binary()?;
    let mut command = Proc::new(&binary);
    command
        .env(crate::home::VARIABLE, home())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The server is a console program: without this, Windows opens a console window for it,
    // and the commands it runs show in that window.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|e| crate::i18n::trf("{} を起動できません: {}", &[&binary.display(), &e]))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| crate::i18n::tr("サーバーの出力を読み取れません"))?;
    let log = server_log().map(|file| std::sync::Arc::new(std::sync::Mutex::new(file)));
    // Each line goes to the log; reading on keeps the server from blocking on a full pipe.
    let keep = |log: Option<std::sync::Arc<std::sync::Mutex<std::fs::File>>>, line: &str| {
        if let Some(log) = log {
            if let Ok(mut file) = log.lock() {
                let _ = writeln!(file, "{line}");
            }
        }
    };
    let (tx, rx) = mpsc::channel();
    let out_log = log.clone();
    std::thread::spawn(move || {
        for (index, line) in BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .enumerate()
        {
            keep(out_log.clone(), &line);
            if index == 0 {
                let _ = tx.send(line);
            }
        }
    });
    let stderr = child.stderr.take();
    let (etx, erx) = mpsc::channel();
    std::thread::spawn(move || {
        let lines = stderr
            .into_iter()
            .flat_map(|e| BufReader::new(e).lines().map_while(Result::ok));
        for (index, line) in lines.enumerate() {
            keep(log.clone(), &line);
            if index == 0 {
                let _ = etx.send(line);
            }
        }
    });
    match rx.recv_timeout(SERVER_START) {
        Ok(line) if line.contains("listening") => Ok(child),
        Ok(line) => {
            let _ = child.kill();
            let said = erx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
            Err(crate::i18n::trf(
                "サーバーが起動しませんでした: {}",
                &[&if said.is_empty() { line } else { said }],
            ))
        }
        Err(_) => {
            let _ = child.kill();
            Err(crate::i18n::tr(
                "サーバーの起動が時間内に終わりませんでした",
            ))
        }
    }
}

/// A connection to a server: this PC's over TCP, another machine's over WebSocket.
pub(crate) enum Frames {
    Tcp(Tcp),
    Remote(Box<Remote>),
}

pub(crate) struct Tcp {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl Frames {
    pub(crate) fn connect(port: u16) -> Result<Frames, String> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let stream =
            TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
        let _ = stream.set_nodelay(true);
        stream
            .set_read_timeout(Some(POLL))
            .map_err(|e| e.to_string())?;
        Ok(Frames::Tcp(Tcp {
            stream,
            buf: Vec::new(),
        }))
    }

    /// The same connection read without the poll interval, for a thread that only waits for
    /// frames; reads of both share the socket, so only one of them may read.
    fn blocking_reader(&mut self) -> Result<Frames, String> {
        match self {
            Frames::Tcp(tcp) => {
                let stream = tcp.stream.try_clone().map_err(|e| e.to_string())?;
                stream.set_read_timeout(None).map_err(|e| e.to_string())?;
                Ok(Frames::Tcp(Tcp {
                    stream,
                    buf: std::mem::take(&mut tcp.buf),
                }))
            }
            Frames::Remote(remote) => Ok(Frames::Remote(Box::new(remote.reader()))),
        }
    }

    fn close(&self) {
        match self {
            Frames::Tcp(tcp) => {
                let _ = tcp.stream.shutdown(std::net::Shutdown::Both);
            }
            Frames::Remote(remote) => remote.close(),
        }
    }

    pub(crate) fn send(&mut self, id: u64, value: &Value) -> Result<(), String> {
        match self {
            Frames::Tcp(tcp) => tcp.send(id, value),
            Frames::Remote(remote) => remote.send(id, value),
        }
    }

    /// The JSON frames that arrived within the poll interval.
    pub(crate) fn poll(&mut self) -> Result<Vec<Value>, String> {
        match self {
            Frames::Tcp(tcp) => tcp.poll(),
            Frames::Remote(remote) => remote.poll(),
        }
    }
}

impl Tcp {
    fn send(&mut self, id: u64, value: &Value) -> Result<(), String> {
        let mut frame = vec![0, 0, 0, 0, 1, 0, 0, 0];
        frame.extend_from_slice(&id.to_be_bytes());
        serde_json::to_writer(&mut frame, value).map_err(|e| e.to_string())?;
        let len = u32::try_from(frame.len() - 4)
            .map_err(|_| crate::i18n::tr("送る内容が大きすぎます"))?;
        frame[..4].copy_from_slice(&len.to_be_bytes());
        self.stream.write_all(&frame).map_err(|e| e.to_string())
    }

    fn poll(&mut self) -> Result<Vec<Value>, String> {
        let mut chunk = [0u8; 65536];
        match self.stream.read(&mut chunk) {
            Ok(0) => return Err(crate::i18n::tr("サーバーとの接続が切れました")),
            Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) => return Err(e.to_string()),
        }
        let mut out = Vec::new();
        // The frames read are dropped from the buffer once, after the loop.
        let mut at = 0;
        loop {
            let rest = &self.buf[at..];
            if rest.len() < HEADER {
                break;
            }
            let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            if !(12..=MAX_FRAME + 12).contains(&len) {
                self.buf.drain(..at);
                return Err(crate::i18n::tr("サーバーから不正なフレームを受信しました"));
            }
            let total = len + 4;
            if rest.len() < total {
                break;
            }
            let kind = rest[4];
            if kind == 1 {
                if let Ok(v) = serde_json::from_slice(&rest[HEADER..total]) {
                    out.push(v);
                }
            }
            at += total;
        }
        self.buf.drain(..at);
        Ok(out)
    }
}

fn text_of_parts(parts: Option<&Value>) -> String {
    parts
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| match p {
            Value::String(s) => Some(s.as_str()),
            other => other.get("text").and_then(Value::as_str),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A message of the person as they wrote it: what the server added for the files that went with it
/// (attach.rs of core) is told by their names.
fn person_text(parts: Option<&Value>) -> String {
    let mut parts = parts.and_then(Value::as_array).into_iter().flatten();
    let written = text_of_parts(parts.next().map(|p| json!([p])).as_ref());
    parts.filter_map(Value::as_str).fold(written, |text, part| {
        let part = match attached_name(part) {
            Some(name) => crate::i18n::trf("添付: {}", &[&name]),
            None => part.to_string(),
        };
        format!("{text}\n{part}")
    })
}

fn attached_name(part: &str) -> Option<&str> {
    let line = part.lines().next()?;
    let of = line
        .strip_prefix("The person attached ")
        .or_else(|| line.strip_prefix("The person mentioned "))?;
    if let Some(image) = of.strip_prefix("an image. Image ") {
        image.split_once(": ").map(|(name, _)| name)
    } else if let Some(folder) = of.strip_prefix("the folder ") {
        folder.split_once(". Its entries").map(|(name, _)| name)
    } else {
        of.strip_suffix(':')
    }
}

fn argument(args: &str, keys: &[&str]) -> String {
    let v: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(|s| s.lines().map(str::trim).collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// One line for a tool call: what it does, and how it ended (`None` while it runs).
fn tool_line(name: &str, args: &str, ended: Option<bool>) -> String {
    let head = tool_head(name, args);
    match ended {
        None => crate::i18n::trf("{} — 実行中…", &[&head]),
        Some(false) => crate::i18n::trf("{} — 完了", &[&head]),
        Some(true) => crate::i18n::trf("{} — 失敗", &[&head]),
    }
}

/// What a tool call does: its verb and its main argument.
fn tool_head(name: &str, args: &str) -> String {
    let (verb, keys) = tool_words(name);
    let what = argument(args, keys);
    let what: String = what.chars().take(HEAD_CHARS).collect();
    if what.is_empty() {
        verb
    } else {
        format!("{verb}: {what}")
    }
}

/// Characters of the main argument shown in a tool's line.
const HEAD_CHARS: usize = 120;

/// The verb of a tool, and the arguments one of which is its main one.
fn tool_words(name: &str) -> (String, &'static [&'static str]) {
    match name {
        "shell" => (crate::i18n::tr("実行"), &["command"]),
        "job" => (crate::i18n::tr("ジョブ"), &["action", "id"]),
        "read" => (crate::i18n::tr("読み込み"), &["path"]),
        "edit" | "edits" | "write" => (crate::i18n::tr("編集"), &["path"]),
        "find" => (crate::i18n::tr("ファイルを検索"), &["pattern", "query"]),
        "search" => (crate::i18n::tr("ウェブを検索"), &["query"]),
        "fetch" => (crate::i18n::tr("取得"), &["url"]),
        "explore" => (crate::i18n::tr("調査"), &["question", "task"]),
        "recall" => (crate::i18n::tr("記録を検索"), &["query"]),
        "plan" => (crate::i18n::tr("計画を更新"), &[]),
        "ask" => (crate::i18n::tr("質問"), &[]),
        "delegate" => (crate::i18n::tr("委任"), &["member", "task"]),
        "review" => (crate::i18n::tr("レビューを依頼"), &["member", "what"]),
        "debate" => (crate::i18n::tr("議論"), &["member", "question"]),
        _ => (name.to_string(), &[]),
    }
}

/// The text of a question whether a call may run: the arguments its title does not show whole, and
/// why it is asked.
fn approval_text(tool: &str, args: &str, reason: &str) -> String {
    let mut rest: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    if let Some(rest) = rest.as_object_mut() {
        let (_, keys) = tool_words(tool);
        let main = keys
            .iter()
            .find(|k| rest.get(**k).is_some_and(Value::is_string));
        if let Some(main) = main {
            let whole = rest[*main]
                .as_str()
                .is_some_and(|v| v.lines().count() < 2 && v.chars().count() <= HEAD_CHARS);
            if whole {
                rest.remove(*main);
            }
        }
    }
    let shown = match &rest {
        Value::Object(rest) if rest.is_empty() => String::new(),
        Value::Null => args.to_string(),
        rest => serde_json::to_string_pretty(rest).unwrap_or_default(),
    };
    let reason = reason_text(reason);
    [shown, reason]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Why the server asks, in the language of the screen; words it does not know stay as they are.
fn reason_text(reason: &str) -> String {
    use crate::i18n::{tr, trf};
    match reason {
        "it falls under a project rule that asks first" => {
            return tr("プロジェクトのルールで、先に確認することになっています。")
        }
        "it asks to run outside the sandbox" => return tr("サンドボックスの外で実行します。"),
        "it asks to run outside the other machine's sandbox" => {
            return tr("別の PC のサンドボックスの外で実行します。")
        }
        "it sets up work that later runs by itself" => {
            return tr("あとで自動で実行される作業を登録します。")
        }
        "it deletes or discards files or history, which cannot be undone" => {
            return tr("ファイルや履歴を削除または破棄します。元に戻せません。")
        }
        "every change waits for the person in this mode" => {
            return tr("このモードでは、変更のたびに確認します。")
        }
        "what is sent out waits for the person in this mode" => {
            return tr("このモードでは、外部への送信のたびに確認します。")
        }
        "photos and videos are taken only with the person's approval" => {
            return tr("写真や動画の撮影には、許可が必要です。")
        }
        "sound is recorded only with the person's approval" => {
            return tr("録音には、許可が必要です。")
        }
        "the reviewer refused too many calls in this turn" => {
            return tr("自動審査が、このターンで何度も拒否しました。")
        }
        _ => {}
    }
    let inside = |start: &str, end: &str| reason.strip_prefix(start)?.strip_suffix(end);
    if let Some(paths) = inside("it writes outside the project folder (", ")") {
        trf("プロジェクトの外に書き込みます: {}", &[&paths])
    } else if let Some(paths) = inside("it reads outside the project folder (", ")") {
        trf("プロジェクトの外を読み取ります: {}", &[&paths])
    } else if let Some(paths) = inside(
        "it reads a place outside the project that holds secrets (",
        ")",
    ) {
        trf(
            "プロジェクトの外の、秘密の情報がある場所を読み取ります: {}",
            &[&paths],
        )
    } else if let Some(why) = inside(
        "the reviewer refused it (",
        "); you wrote after its last refusal, so you decide",
    ) {
        trf(
            "自動審査は拒否しましたが、あなたが決められます: {}",
            &[&why],
        )
    } else if let Some(why) = inside("the reviewer could not decide (", ")") {
        trf("自動審査が判断できませんでした: {}", &[&why])
    } else if let Some(rest) =
        reason.strip_prefix("plugins are installed only with the person's approval")
    {
        format!(
            "{}{rest}",
            tr("プラグインのインストールには、許可が必要です。")
        )
    } else {
        reason.to_string()
    }
}

/// The title and the text of a question about files that hold secrets, which the server tells apart
/// by its reason; `None` for the other ones.
fn secret_question(q: &Value) -> Option<(String, String)> {
    let text = |key: &str| q[key].as_str().unwrap_or_default();
    let (files, _) = text("reason")
        .strip_prefix("it reads a file that holds secrets (")?
        .split_once("), and what is in it is sent")?;
    let title = crate::i18n::trf("{} の読み取りを許可しますか？", &[&files]);
    let note =
        crate::i18n::tr("秘密の情報が入ったファイルです。許可すると、内容がモデルに送信されます。");
    // A command does more than read them.
    Some(match text("tool") {
        "shell" => (
            title,
            format!("{}\n\n{note}", argument(text("arguments"), &["command"])),
        ),
        _ => (title, note),
    })
}

fn pretty(args: &str) -> String {
    serde_json::from_str::<Value>(args)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| args.to_string())
}

/// A call of an imported conversation that inocode has no tool for, which the importer writes as
/// the text "(Called name with arguments)": its name and arguments.
fn imported_call(text: &str) -> Option<(&str, &str)> {
    let (name, args) = text
        .strip_prefix("(Called ")?
        .strip_suffix(')')?
        .split_once(" with ")?;
    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some((name, args))
}

/// The result of such a call, "(The result of name: content)" or "(The failed of name: content)":
/// its name, whether it failed, and the content.
fn imported_result(text: &str) -> Option<(&str, bool, &str)> {
    let (rest, failed) = match text.strip_prefix("(The result of ") {
        Some(rest) => (rest, false),
        None => (text.strip_prefix("(The failed of ")?, true),
    };
    let (name, content) = rest.strip_suffix(')')?.split_once(": ")?;
    (!name.is_empty() && !name.contains(char::is_whitespace)).then_some((name, failed, content))
}

/// The conversation of `thread/read` as rows of the chat.
pub(super) fn history(messages: &Value) -> Vec<Msg> {
    let mut out: Vec<Msg> = Vec::new();
    let mut calls: HashMap<String, (usize, String, String)> = HashMap::new();
    // Imported calls written as text, still waiting for their result: (row, name, arguments).
    let mut as_text: Vec<(usize, String, String)> = Vec::new();
    for item in messages
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let seq = item.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let body = item.pointer("/message/body").unwrap_or(&Value::Null);
        let row = |id: String, role: &str, text: String, detail: String| Msg {
            id,
            role: role.into(),
            text,
            detail,
            turn_id: seq.to_string(),
            item_index: 0,
            stats: String::new(),
        };
        match body.get("role").and_then(Value::as_str) {
            Some("user") if body.get("from").and_then(Value::as_str) == Some("person") => {
                out.push(row(
                    format!("m{seq}"),
                    "user",
                    person_text(body.get("parts")),
                    String::new(),
                ));
            }
            Some("assistant") => {
                let mut text = String::new();
                for (i, part) in body
                    .get("parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    match part.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let t = part.get("text").and_then(Value::as_str).unwrap_or("");
                            if let Some((name, args)) = imported_call(t) {
                                if !text.trim().is_empty() {
                                    out.push(row(
                                        format!("m{seq}-{i}"),
                                        "assistant",
                                        std::mem::take(&mut text),
                                        String::new(),
                                    ));
                                }
                                as_text.push((out.len(), name.to_string(), args.to_string()));
                                out.push(row(
                                    format!("t{seq}-{i}"),
                                    "tool",
                                    tool_line(name, args, None),
                                    pretty(args),
                                ));
                            } else if let Some((name, failed, content)) = imported_result(t) {
                                if let Some(k) = as_text.iter().position(|(_, n, _)| n == name) {
                                    let (at, name, args) = as_text.remove(k);
                                    out[at].text = tool_line(&name, &args, Some(failed));
                                    out[at].detail = format!("{}\n\n{content}", pretty(&args));
                                }
                            } else {
                                text.push_str(t);
                            }
                        }
                        Some("reasoning") => {
                            if !text.trim().is_empty() {
                                out.push(row(
                                    format!("m{seq}-{i}"),
                                    "assistant",
                                    std::mem::take(&mut text),
                                    String::new(),
                                ));
                            }
                            let t = part.get("text").and_then(Value::as_str).unwrap_or("");
                            if !t.trim().is_empty() {
                                out.push(row(
                                    format!("think{seq}-{i}"),
                                    "tool",
                                    crate::i18n::tr("思考しました"),
                                    t.to_string(),
                                ));
                            }
                        }
                        Some("tool_call") => {
                            if !text.trim().is_empty() {
                                out.push(row(
                                    format!("m{seq}-{i}"),
                                    "assistant",
                                    std::mem::take(&mut text),
                                    String::new(),
                                ));
                            }
                            let call = part
                                .get("call_id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let name = part
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let args = part
                                .get("arguments")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let (line, detail) = (tool_line(&name, &args, None), pretty(&args));
                            calls.insert(call.clone(), (out.len(), name, args));
                            out.push(row(call, "tool", line, detail));
                        }
                        _ => {}
                    }
                }
                if !text.trim().is_empty() {
                    out.push(row(format!("m{seq}"), "assistant", text, String::new()));
                }
                // The answer's tokens and speed go under its last text.
                if let Some(answer) = item.get("answer") {
                    let output = answer.get("output").and_then(Value::as_i64).unwrap_or(0);
                    let turn_id = seq.to_string();
                    let last = out
                        .iter_mut()
                        .rev()
                        .take_while(|m| m.turn_id == turn_id)
                        .find(|m| m.role == "assistant");
                    if let (Some(last), true) = (last, output > 0) {
                        last.stats = crate::metrics::answer_label(
                            output,
                            answer.get("tokensPerSecond").and_then(Value::as_f64),
                        );
                    }
                }
            }
            Some("tool_result") => {
                let call = body.get("call_id").and_then(Value::as_str).unwrap_or("");
                if let Some((at, name, args)) = calls.get(call) {
                    let failed = body
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
                    out[*at].text = tool_line(name, args, Some(failed));
                    out[*at].detail = format!("{}\n\n{content}", pretty(args));
                }
            }
            _ => {}
        }
    }
    edited_files(&mut out, messages);
    for gone in messages["gone"].as_array().into_iter().flatten() {
        let until = gone["until"].as_i64().unwrap_or(i64::MAX);
        let (id, text, detail) = gone_note(gone);
        let row = Msg {
            id,
            role: "tool".into(),
            text,
            detail,
            turn_id: until.to_string(),
            item_index: 0,
            stats: String::new(),
        };
        under_turn(&mut out, until, row);
    }
    out
}

/// Puts `row` under the turn that ends with the message `until`; not when
/// that turn is not among the messages read.
fn under_turn(out: &mut Vec<Msg>, until: i64, row: Msg) {
    let seq = |m: &Msg| m.turn_id.parse::<i64>().unwrap_or(0);
    if until < out.first().map_or(i64::MAX, seq) {
        return;
    }
    let at = out
        .iter()
        .rposition(|m| seq(m) <= until)
        .map_or(0, |i| i + 1);
    out.insert(at, row);
}

/// The row of the files that went missing in a turn: its id, which carries
/// the turn's number, its text and the files.
fn gone_note(gone: &Value) -> (String, String, String) {
    let files: Vec<&str> = gone["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let count = gone["count"].as_u64().unwrap_or(0);
    let mut detail = files.join("\n");
    let more = count.saturating_sub(files.len() as u64);
    if more > 0 {
        detail.push_str(&crate::i18n::trf("\n（ほか {} 件）", &[&more]));
    }
    let megabytes = gone["bytes"].as_u64().unwrap_or(0) as f64 / (1024.0 * 1024.0);
    let text = crate::i18n::trf(
        "{} 件のファイルがフォルダからなくなりました（バックアップ {} MB）",
        &[&count, &format!("{megabytes:.1}")],
    );
    (format!("{GONE}{}", gone["seq"]), text, detail)
}

/// What the comparison with the person's request found, as a row.
fn request_check_note(checked: &Value) -> (String, String) {
    let text = match checked["state"].as_str() {
        Some("redo") => crate::i18n::tr("依頼と違う点があるため、直します"),
        Some("left") => crate::i18n::tr("依頼と違う点が残っています"),
        _ => {
            return (
                crate::i18n::tr("依頼どおりかを確認できませんでした"),
                checked["error"].as_str().unwrap_or("").to_string(),
            )
        }
    };
    let found = checked["differences"].as_array().into_iter().flatten();
    let found: Vec<&str> = found.filter_map(Value::as_str).collect();
    (text, found.join("\n"))
}

/// Puts what each turn edited under it, as it was told while the turn ran.
fn edited_files(out: &mut Vec<Msg>, read: &Value) {
    for turn in read["diffs"].as_array().into_iter().flatten() {
        let until = turn["until"].as_i64().unwrap_or(0);
        let files = changed_files(&turn["files"]);
        if files.is_empty() {
            continue;
        }
        under_turn(
            out,
            until,
            Msg {
                id: format!("turn-diff-{}", turn["seq"]),
                role: "tool".into(),
                text: crate::i18n::trf("{} 件のファイルを編集しました", &[&files.len()]),
                detail: files.join("\n"),
                turn_id: until.to_string(),
                item_index: 0,
                stats: String::new(),
            },
        );
    }
}

/// The files of a diff, each with how many lines came and went.
fn changed_files(files: &Value) -> Vec<String> {
    files
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| {
            let n = |k: &str| f[k].as_i64().unwrap_or(0);
            let path = f["path"].as_str().unwrap_or("");
            format!("{path} (+{} -{})", n("added"), n("removed"))
        })
        .collect()
}

#[derive(Clone)]
enum Pending {
    Rpc(String, Conv),
    /// One answer of a `Translation::Gather`: the gather and the answer's place.
    Part(u64, usize),
    /// thread/jobs/list of `thread/backgroundTerminals/clean`.
    StopJobs(String, i64),
    /// thread/start; the prompt waiting for it, if any.
    ThreadStart(Option<(String, Vec<Value>)>),
    /// thread/read of the opened thread; true when it is an empty one opened as a new chat.
    ThreadRead(i64, bool),
    /// thread/list to find an empty thread of the project to open instead of starting one.
    FindEmpty(String),
    /// thread/settings of the opened thread; true when it has no messages yet, so the model chosen
    /// on the screen is given to it rather than taken from it.
    ThreadSettings(bool),
    /// thread/settings change before a turn: the prompt to start after it.
    SettingsThenTurn(String, Vec<Value>),
    Answer(String),
    /// command/run of a slash command the screens do not run themselves: its name.
    Command(String),
    /// fs/getMetadata of a folder of another machine a new thread could work in, and the ones to
    /// try after it.
    Folder(String, Vec<String>),
    /// thread/list to find the folder worked in last.
    LatestFolder,
    /// thread/read of the thread a message was sent to when the connection ended.
    Sent,
    Defaults,
    DefaultModels,
    /// A panel's data, passed on as a notification named after the method.
    Panel(&'static str),
    /// A sign-in's progress: what to tell when it ends.
    LoginStatus(Watched),
    Ignore,
}

/// A sign-in the screens wait to hear the end of.
#[derive(Clone)]
enum Watched {
    Account,
    Mcp(String),
}

struct Gather {
    tag: String,
    conv: Conv,
    answers: Vec<Option<Result<Value, String>>>,
}

/// Questions the agent asked with its `ask` tool: answered by a new turn that replies to them.
struct Asked {
    thread: i64,
    seq: i64,
    questions: Vec<String>,
}

/// A message of the person until the server is known to have it.
struct Sent {
    /// None while its thread is being started.
    thread: Option<i64>,
    text: String,
    items: Vec<Value>,
    /// The request that carried it; none while something before it is still asked.
    request: Option<u64>,
    /// The text as it was sent.
    wire: String,
    /// The last message of the thread known before it.
    after: Option<i64>,
}

impl Sent {
    /// Whether the thread, as `thread/read` gives it, has the message.
    fn is_in(&self, read: &Value) -> bool {
        read.get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|m| m.get("seq").and_then(Value::as_i64) > self.after)
            .filter_map(|m| m.pointer("/message/body"))
            .filter(|b| b.get("from").and_then(Value::as_str) == Some("person"))
            .any(|b| text_of_parts(b.get("parts")).contains(self.wire.trim()))
    }

    /// Whether the thread's latest messages, as `thread/read` gives them, reach back to the one
    /// before this.
    fn covered_by(&self, read: &Value) -> bool {
        let first = read.pointer("/messages/0/seq").and_then(Value::as_i64);
        self.after
            .is_some_and(|after| first.is_none_or(|first| first <= after + 1))
    }

    fn give_back(self, why: String) -> Event {
        Event::Unsent {
            text: self.text,
            items: self.items,
            why,
        }
    }
}

/// Provider, model, effort and plan mode.
type Told = (
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
    bool,
);

/// The queue of the active thread, followed to tell which message the server took out to send.
#[derive(Default)]
struct Queue {
    messages: Vec<(i64, String)>,
    /// The last status told was idle.
    idle: bool,
    /// A turn this client did not ask for was claimed and has not started: the server takes a
    /// queued message out in between, and at no other time.
    starting: bool,
}

struct Session<'a, F: Fn(Event)> {
    frames: Frames,
    /// The server is another machine's: its folders and files are not this one's.
    remote: bool,
    on_event: &'a F,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    active: &'a mut Option<i64>,
    /// The folder a new thread is started in.
    cwd: &'a mut Option<String>,
    settings: &'a mut Settings,
    ctx: Ctx,
    /// What the active thread was last told (provider, model, effort, plan, fast, Daybreak).
    told: Option<Told>,
    /// The thread its running turn moves to another model, after its own refused.
    moved: Option<i64>,
    /// `thread/subscribe` of the active thread: the request id and the thread.
    sub: Option<(u64, i64)>,
    /// `thread/status/subscribe`.
    status_sub: Option<u64>,
    /// A turn of the active thread runs.
    live: bool,
    /// The request id of this client's own turn/start, until its turn is seen starting.
    own: Option<u64>,
    queue: Queue,
    /// The /retry sent from here, until it takes the last answer out.
    retrying: Option<u64>,
    sent: &'a mut Option<Sent>,
    /// `sent` waits until the thread for it is found: on another machine that takes a while.
    held: bool,
    /// The last message of the active thread, once its messages were read.
    last_seq: Option<i64>,
    assistant_open: bool,
    /// The output tokens and speed of the turn's latest request, for the answer it wrote.
    pending_answer: Option<String>,
    thinking: Option<String>,
    think_count: u32,
    calls: HashMap<String, (String, String)>,
    gathers: HashMap<u64, Gather>,
    /// MCP form questions waiting for their answers, by key.
    forms: HashMap<String, Value>,
    asked: HashMap<String, Asked>,
    /// Sign-ins in progress: login id, what to tell, when to ask next.
    logins: Vec<(String, Watched, Instant)>,
}

enum End {
    Quit,
    Lost(String),
    /// The other machine refuses the password: only the person can go on.
    Refused(String),
    /// Work with another machine, or with this one.
    Switch(Option<Host>),
    /// Stop the server this client started, and start it again.
    Restart,
    /// Connect again at once.
    Again,
}

/// What the connection's thread waits for: a command of the screens, or frames read from the
/// server by the connection numbered by the first field (frames of an earlier one are dropped).
enum Input {
    Command(Command),
    Frames(u64, Result<Vec<Value>, String>),
    /// The connection with this number was opened, or could not be.
    Opened(u64, Result<Frames, Failure>),
    /// The screens are gone.
    Closed,
}

const LOGIN_POLL: Duration = Duration::from_secs(2);

/// The screens' items besides text (attach.rs): files and images as the server's attachments and
/// mentions, skills as their command in front of the text.
fn attachments(text: String, items: &[Value]) -> (String, Value, Value) {
    let mut files = Vec::new();
    let mut mentions = Vec::new();
    let mut skills = Vec::new();
    for item in items {
        let path = item.get("path").and_then(Value::as_str).unwrap_or("");
        match item.get("type").and_then(Value::as_str) {
            Some("localImage") | Some("image") if !path.is_empty() => {
                files.push(json!({ "path": path }))
            }
            Some("mention") if !path.is_empty() => mentions.push(json!(path)),
            Some("skill") => {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    skills.push(format!("/{name}"));
                }
            }
            _ => {}
        }
    }
    let text = if skills.is_empty() || text.starts_with('/') {
        text
    } else {
        format!("{} {text}", skills.join(" "))
    };
    (text, Value::Array(files), Value::Array(mentions))
}

/// The most a message may attach (the server's own limits, attach.rs of core).
const ATTACHED_FILES: usize = 10;
const ATTACHED_BYTES: u64 = 10 * 1024 * 1024;

/// The files of this machine among `items` with their contents, for a server that does not read
/// them: one on another machine, or this machine's (`project` is its folder then) for a file
/// outside the project. The other items stay.
fn with_contents(
    items: &[Value],
    project: Option<&str>,
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let project = project.and_then(|p| std::path::Path::new(p).canonicalize().ok());
    let read_there = |i: &Value| {
        let path = std::path::Path::new(i["path"].as_str().unwrap_or("")).canonicalize();
        matches!((&project, path), (Some(project), Ok(path)) if path.starts_with(project))
    };
    let local = |i: &&Value| i["local"] == true && !read_there(i);
    let (files, others): (Vec<&Value>, Vec<&Value>) = items.iter().partition(local);
    if files.len() > ATTACHED_FILES {
        return Err(crate::i18n::trf(
            "添付できるファイルは {} 個までです",
            &[&ATTACHED_FILES],
        ));
    }
    let mut sent = Vec::new();
    for file in files {
        let path = std::path::Path::new(file.get("path").and_then(Value::as_str).unwrap_or(""));
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let cannot = |e: std::io::Error| crate::i18n::trf("{} を読み取れません: {}", &[&name, &e]);
        if std::fs::metadata(path).map_err(cannot)?.len() > ATTACHED_BYTES {
            return Err(crate::i18n::trf(
                "{} は 10 MB を超えているため添付できません",
                &[&name],
            ));
        }
        let data = std::fs::read(path).map_err(cannot)?;
        sent.push(json!({ "name": name, "data": crate::side_panel::b64::encode(&data) }));
    }
    Ok((sent, others.into_iter().cloned().collect()))
}

impl<'a, F: Fn(Event)> Session<'a, F> {
    fn request(&mut self, method: &str, params: Value, kind: Pending) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        // Known before it leaves: when the connection ends here, `abandon` answers it.
        self.pending.insert(id, kind);
        self.frames
            .send(id, &json!({ "id": id, "method": method, "params": params }))?;
        Ok(id)
    }

    fn emit(&self, event: Event) {
        (self.on_event)(event)
    }

    fn start(&mut self) -> Result<(), String> {
        if self.remote {
            return self.ready();
        }
        let path = home().join("server-token");
        let token = std::fs::read_to_string(&path)
            .map_err(|e| crate::i18n::trf("{} を読み取れません: {}", &[&path.display(), &e]))?;
        self.next_id += 1;
        let id = self.next_id;
        self.frames.send(
            id,
            &json!({ "id": id, "method": "auth", "params": { "token": token.trim() } }),
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            for v in self.frames.poll()? {
                if v.get("id").and_then(Value::as_u64) == Some(id) {
                    if let Some(e) = v.get("error") {
                        return Err(crate::i18n::trf(
                            "サーバーの認証に失敗しました: {}",
                            &[&e.get("message").and_then(Value::as_str).unwrap_or("")],
                        ));
                    }
                    return self.ready();
                }
            }
            if Instant::now() > deadline {
                return Err(crate::i18n::tr("サーバーから認証の応答がありません"));
            }
        }
    }

    /// The server let this client in: asks for what the screens show.
    fn ready(&mut self) -> Result<(), String> {
        self.emit(Event::Status(crate::i18n::tr("接続済み"), Level::Ok));
        self.emit(Event::Threads(Vec::new()));
        self.status_sub =
            Some(self.request("thread/status/subscribe", json!({}), Pending::Ignore)?);
        self.request("settings/get", json!({}), Pending::Defaults)?;
        match *self.active {
            Some(t) => self.open(t)?,
            None => self.fresh()?,
        }
        // A message the connection before ended on is looked for in its thread, after the thread
        // was read for the screen; it is not sent again.
        match self.sent.as_ref().map(|s| (s.thread, s.request)) {
            Some((Some(thread), Some(_))) => {
                self.request("thread/read", json!({ "thread_id": thread }), Pending::Sent)?;
            }
            Some(_) => self.give_back(crate::i18n::tr(NOT_SENT)),
            None => {}
        }
        Ok(())
    }

    /// The message that did not arrive goes back to the composer.
    fn give_back(&mut self, why: String) {
        if let Some(sent) = self.sent.take() {
            self.emit(sent.give_back(why));
        }
    }

    /// Answers what the screens still wait for: the connection ended.
    fn abandon(&mut self) {
        let unknown = || Err(crate::i18n::tr("接続が切れたため、結果を確認できません"));
        let gathers = std::mem::take(&mut self.gathers);
        for tag in gathers.into_values().map(|g| g.tag) {
            self.emit(Event::Rpc {
                tag,
                result: unknown(),
            });
        }
        for kind in std::mem::take(&mut self.pending).into_values() {
            if let Pending::Rpc(tag, _) | Pending::StopJobs(tag, _) = kind {
                self.emit(Event::Rpc {
                    tag,
                    result: unknown(),
                });
            }
        }
    }

    /// Follow what happens in `thread`, whoever starts its turns.
    fn subscribe(&mut self, thread: i64) -> Result<(), String> {
        if let Some((old, watched)) = self.sub {
            if watched == thread {
                return Ok(());
            }
            self.pending.remove(&old);
            self.request("cancel", json!({ "request_id": old }), Pending::Ignore)?;
        }
        if self.live {
            self.live = false;
            self.emit(Event::TurnDone { interrupted: false });
        }
        let id = self.request(
            "thread/subscribe",
            json!({ "thread_id": thread }),
            Pending::Ignore,
        )?;
        self.sub = Some((id, thread));
        self.queue = Queue::default();
        Ok(())
    }

    fn open(&mut self, thread: i64) -> Result<(), String> {
        self.open_as(thread, false)
    }

    fn open_as(&mut self, thread: i64, empty: bool) -> Result<(), String> {
        self.subscribe(thread)?;
        self.last_seq = None;
        self.request(
            "thread/read",
            json!({ "thread_id": thread }),
            Pending::ThreadRead(thread, empty),
        )?;
        self.request(
            "thread/settings",
            json!({ "thread_id": thread }),
            Pending::ThreadSettings(empty),
        )?;
        self.panels(thread)
    }

    fn panels(&mut self, thread: i64) -> Result<(), String> {
        self.request("members/list", json!({}), Pending::Panel("members/list"))?;
        self.request(
            "thread/promises",
            json!({ "thread_id": thread }),
            Pending::Panel("thread/promises"),
        )?;
        self.request(
            "command/run",
            json!({ "thread_id": thread, "text": "/notes" }),
            Pending::Panel("notes"),
        )?;
        self.request(
            "command/run",
            json!({ "thread_id": thread, "text": "/issues list" }),
            Pending::Panel("issues"),
        )?;
        self.request(
            "team/status",
            json!({ "threadId": thread.to_string() }),
            Pending::Panel("team/status"),
        )?;
        Ok(())
    }

    /// The folder a new thread works in: the one chosen, else the one used last, while it exists.
    fn project(&self) -> String {
        let exists = |d: &String| std::path::Path::new(d).is_dir();
        self.cwd
            .clone()
            .filter(exists)
            .or_else(|| self.settings.cwd.clone().filter(exists))
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|d| d.to_string_lossy().to_string())
            })
            .unwrap_or_default()
    }

    /// Opens an empty thread of the project, or starts one: the screens always have a thread open,
    /// and a new one each time would fill the list with empty threads.
    fn fresh(&mut self) -> Result<(), String> {
        if self.remote {
            let mut folders: Vec<String> = Vec::new();
            for folder in self.cwd.iter().chain(&self.settings.cwd) {
                if !folder.is_empty() && !folders.contains(folder) {
                    folders.push(folder.clone());
                }
            }
            return self.first_folder(folders);
        }
        let project = self.project();
        self.request("thread/list", json!({}), Pending::FindEmpty(project))?;
        Ok(())
    }

    /// A new thread in the first of `folders` that is there on the other machine, else in the one
    /// worked in last there.
    fn first_folder(&mut self, mut folders: Vec<String>) -> Result<(), String> {
        if folders.is_empty() {
            self.request("thread/list", json!({}), Pending::LatestFolder)?;
        } else {
            let folder = folders.remove(0);
            self.request(
                "fs/getMetadata",
                json!({ "path": folder }),
                Pending::Folder(folder, folders),
            )?;
        }
        Ok(())
    }

    fn mode(&self) -> Option<&'static str> {
        match self.settings.perm? {
            Perm::Server => None,
            Perm::Ask => Some("on-request"),
            Perm::Guardian => Some("auto"),
            Perm::Full => Some("full"),
        }
    }

    /// Whether the thread the screens start with is still being found on the other machine.
    fn finding_thread(&self) -> bool {
        self.remote
            && self.pending.values().any(|p| {
                matches!(
                    p,
                    Pending::Folder(..)
                        | Pending::LatestFolder
                        | Pending::FindEmpty(_)
                        | Pending::ThreadStart(None)
                        | Pending::ThreadRead(_, true)
                )
            })
    }

    /// Sends the message that waited for its thread.
    fn release(&mut self) -> Result<(), String> {
        if std::mem::take(&mut self.held) {
            if let Some(sent) = self.sent.take() {
                return self.prompt(sent.text, sent.items);
            }
        }
        Ok(())
    }

    /// Gives back the message that waited for its thread: there will be none for it.
    fn unhold(&mut self, why: String) {
        if std::mem::take(&mut self.held) {
            self.give_back(why);
            self.emit(Event::TurnDone { interrupted: false });
        }
    }

    fn prompt(&mut self, text: String, items: Vec<Value>) -> Result<(), String> {
        self.unhold(crate::i18n::tr("送信できませんでした"));
        *self.sent = Some(Sent {
            thread: *self.active,
            text: text.clone(),
            items: items.clone(),
            request: None,
            wire: String::new(),
            after: self.last_seq,
        });
        if self.finding_thread() {
            self.held = true;
            return Ok(());
        }
        let Some(thread) = *self.active else {
            let project = match (self.remote, &self.cwd) {
                (false, _) => self.project(),
                (true, Some(folder)) => folder.clone(),
                (true, None) => {
                    self.give_back(crate::i18n::tr("作業フォルダーを選択してください"));
                    self.emit(Event::TurnDone { interrupted: false });
                    self.emit(Event::NeedFolder);
                    return Ok(());
                }
            };
            self.request(
                "thread/start",
                json!({ "project": project }),
                Pending::ThreadStart(Some((text, items))),
            )?;
            return Ok(());
        };
        if let Some(p) = self.change(thread) {
            self.request("thread/settings", p, Pending::SettingsThenTurn(text, items))?;
            return Ok(());
        }
        if text.starts_with('/') && items.is_empty() {
            return self.slash(thread, text);
        }
        self.turn_start(thread, text, items, None)
    }

    /// A slash command of the engine (`/notes`, `/debate …`): it answers at once, or starts a turn
    /// that streams like any other.
    fn slash(&mut self, thread: i64, text: String) -> Result<(), String> {
        let name = text.split_whitespace().next().unwrap_or("").to_string();
        let id = self.request(
            "command/run",
            json!({ "thread_id": thread, "text": text }),
            Pending::Command(name.clone()),
        )?;
        self.own = Some(id);
        self.retrying = (name == "/retry").then_some(id);
        self.on_the_way(id, String::new());
        Ok(())
    }

    /// The message left with the request `id`; `wire` is its text there.
    fn on_the_way(&mut self, id: u64, wire: String) {
        if let Some(sent) = self.sent.as_mut() {
            sent.request = Some(id);
            sent.wire = wire;
        }
    }

    /// The thread/settings change that gives `thread` the model chosen on the screen, when it was told
    /// another; the change counts as told from here on.
    fn change(&mut self, thread: i64) -> Option<Value> {
        let wanted = (
            self.settings.model_provider.as_deref().map(server_provider),
            self.settings.model.clone(),
            self.settings.effort.clone(),
            self.settings.plan_mode,
            matches!(self.settings.service_tier, Some(Some(_))),
            self.settings.daybreak,
        );
        if self.settings.model.is_none() || self.told.as_ref() == Some(&wanted) {
            return None;
        }
        let mut p = json!({
            "thread_id": thread, "plan": wanted.3, "fast": wanted.4, "daybreak": wanted.5,
        });
        if let Some(v) = &wanted.0 {
            p["provider"] = json!(v);
        }
        if let Some(v) = &wanted.1 {
            p["model"] = json!(v);
        }
        if let Some(v) = &wanted.2 {
            p["effort"] = json!(v);
        }
        self.told = Some(wanted);
        Some(p)
    }

    /// A message with its files, as `turn/start` and `thread/queue/add` take it.
    fn message(&self, thread: i64, text: String, items: Vec<Value>) -> Result<Value, String> {
        let project = (!self.remote).then(|| self.project());
        let (mut contents, items) = with_contents(&items, project.as_deref())?;
        let (text, mut files, mentions) = attachments(text, &items);
        if let Some(files) = files.as_array_mut() {
            files.append(&mut contents);
        }
        let mut p = json!({ "thread_id": thread, "prompt": text });
        if files.as_array().is_some_and(|a| !a.is_empty()) {
            p["attachments"] = files;
        }
        if mentions.as_array().is_some_and(|a| !a.is_empty()) {
            p["mentions"] = mentions;
        }
        // Room for what a turn adds to it: its mode and the message it replies to.
        if p.to_string().len() > MAX_FRAME - 2048 {
            return Err(crate::i18n::tr("添付ファイルの合計が大きすぎます"));
        }
        Ok(p)
    }

    /// `thread/queue/add` of the screens: a message for after the running turn.
    fn queue_add(&mut self, tag: String, params: &Value) -> Result<(), String> {
        let (texts, items): (Vec<Value>, Vec<Value>) = params["input"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .partition(|i| i["type"] == "text");
        let text = texts
            .iter()
            .filter_map(|i| i["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let thread = params["threadId"].as_str().and_then(|t| t.parse().ok());
        let message = match thread {
            Some(thread) => self.message(thread, text, items),
            None => Err(crate::i18n::tr("スレッドが開かれていません")),
        };
        match message {
            Ok(p) => {
                self.request("thread/queue/add", p, Pending::Rpc(tag, Conv::Done))?;
            }
            Err(e) => self.emit(Event::Rpc {
                tag,
                result: Err(e),
            }),
        }
        Ok(())
    }

    fn turn_start(
        &mut self,
        thread: i64,
        text: String,
        items: Vec<Value>,
        reply_to: Option<i64>,
    ) -> Result<(), String> {
        let mut p = match self.message(thread, text, items) {
            Ok(p) => p,
            Err(e) => {
                self.give_back(e);
                self.emit(Event::TurnDone { interrupted: false });
                return Ok(());
            }
        };
        if let Some(mode) = self.mode() {
            p["mode"] = json!(mode);
        }
        if let Some(seq) = reply_to {
            p["reply_to"] = json!(seq);
        }
        let wire = p["prompt"].as_str().unwrap_or("").to_string();
        let id = self.request("turn/start", p, Pending::Ignore)?;
        self.own = Some(id);
        self.on_the_way(id, wire);
        Ok(())
    }

    fn rpc(&mut self, tag: String, method: &str, params: &Value) -> Result<(), String> {
        if mock_rpc(self.on_event, &tag, method, params) {
            return Ok(());
        }
        if method == "thread/queue/add" {
            return self.queue_add(tag, params);
        }
        match translate(method, params, &self.ctx) {
            Translation::Send(name, p, Conv::StopJobs) => {
                let thread = p.get("thread_id").and_then(Value::as_i64).unwrap_or(0);
                self.request(name, p, Pending::StopJobs(tag, thread))?;
            }
            Translation::Send(name, p, conv) => {
                self.request(name, p, Pending::Rpc(tag, conv))?;
            }
            Translation::Gather(list, conv) => {
                self.next_id += 1;
                let gid = self.next_id;
                self.gathers.insert(
                    gid,
                    Gather {
                        tag,
                        conv,
                        answers: vec![None; list.len()],
                    },
                );
                for (i, (name, p)) in list.into_iter().enumerate() {
                    self.request(name, p, Pending::Part(gid, i))?;
                }
            }
            Translation::Local(result) => self.emit(Event::Rpc { tag, result }),
        }
        Ok(())
    }

    fn command(&mut self, cmd: Command) -> Result<Option<End>, String> {
        match cmd {
            Command::Quit => return Ok(Some(End::Quit)),
            Command::Reconnect | Command::SwitchTransport => {
                return Ok(Some(match self.remote {
                    true => End::Again,
                    false => End::Lost(crate::i18n::tr("再接続します")),
                }))
            }
            Command::SwitchHost(host) => return Ok(Some(End::Switch(host))),
            Command::RestartServer => return Ok(Some(End::Restart)),
            Command::Prompt(text) => self.prompt(text, Vec::new())?,
            Command::PromptWith(text, items) => self.prompt(text, items)?,
            Command::NewThread | Command::NewThreadIn(_) => {
                self.unhold(crate::i18n::tr("送信できませんでした"));
                if let Command::NewThreadIn(dir) = &cmd {
                    *self.cwd = Some(dir.clone());
                }
                *self.active = None;
                self.told = None;
                self.fresh()?;
            }
            Command::OpenThread(id) => match id.parse::<i64>() {
                Ok(t) => {
                    self.unhold(crate::i18n::tr("送信できませんでした"));
                    *self.active = Some(t);
                    // The thread works in its project's folder (the side panel, the composer's @).
                    if let Some(folder) = self.ctx.projects.get(&t) {
                        *self.cwd = Some(folder.clone());
                    }
                    self.told = None;
                    self.open(t)?;
                }
                Err(_) => self.emit(Event::Error(crate::i18n::trf(
                    "スレッド ID を読み取れません: {}",
                    &[&id],
                ))),
            },
            Command::SetSettings(s) => *self.settings = *s,
            Command::SetDaybreak(_) => {}
            Command::ApproveDenied => match *self.active {
                Some(t) => self.rpc(
                    "slash.approve".into(),
                    "thread/approveGuardianDeniedActionById",
                    &json!({ "threadId": t.to_string() }),
                )?,
                None => self.emit(Event::Rpc {
                    tag: "slash.approve".into(),
                    result: Err(crate::i18n::tr("スレッドが開かれていません")),
                }),
            },
            Command::Login => self.emit(Event::Status(
                crate::i18n::tr("アカウント画面からログインしてください"),
                Level::Warn,
            )),
            Command::Interrupt => {
                if let Some(thread) = *self.active {
                    self.request(
                        "turn/interrupt",
                        json!({ "thread_id": thread }),
                        Pending::Ignore,
                    )?;
                }
            }
            Command::Steer { key, text } => match (*self.active, self.live) {
                (Some(thread), true) => {
                    self.request(
                        "turn/steer",
                        json!({ "thread_id": thread, "prompt": text }),
                        Pending::Rpc(format!("prompt.steer:{key}"), Conv::Steer),
                    )?;
                }
                _ => self.emit(Event::Rpc {
                    tag: format!("prompt.steer:{key}"),
                    result: Err(crate::i18n::tr("実行中のターンがありません")),
                }),
            },
            Command::Approve { key, decision } => {
                let answer = match decision {
                    Decision::Accept => json!({ "action": "accept" }),
                    Decision::AcceptForSession => {
                        json!({ "action": "accept", "content": { "scope": "thread" } })
                    }
                    Decision::AcceptAlways => {
                        json!({ "action": "accept", "content": { "scope": "project" } })
                    }
                    Decision::Decline => json!({ "action": "decline" }),
                    Decision::Cancel => json!({ "action": "cancel" }),
                };
                self.answer(&key, answer)?;
            }
            Command::Answer { key, answers } => {
                if let Some(asked) = self.asked.remove(&key) {
                    let mut text = String::new();
                    for (id, values) in &answers {
                        let question = id
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| asked.questions.get(i))
                            .cloned()
                            .unwrap_or_default();
                        text.push_str(&format!("{question}\n→ {}\n\n", values.join(", ")));
                    }
                    self.emit(Event::ApprovalResolved(key));
                    self.turn_start(
                        asked.thread,
                        text.trim_end().to_string(),
                        Vec::new(),
                        Some(asked.seq),
                    )?;
                } else if let Some(form) = self.forms.remove(&key) {
                    let content = super::approval::elicitation_result(&form, &answers);
                    self.answer(&key, json!({ "action": "accept", "content": content }))?;
                } else {
                    let content: serde_json::Map<String, Value> = answers
                        .into_iter()
                        .map(|(id, mut values)| {
                            let v = if values.len() == 1 {
                                json!(values.remove(0))
                            } else {
                                json!(values)
                            };
                            (id, v)
                        })
                        .collect();
                    self.answer(&key, json!({ "action": "accept", "content": content }))?;
                }
            }
            Command::Rpc {
                tag,
                method,
                params,
            } => self.rpc(tag, &method, &params)?,
        }
        Ok(None)
    }

    /// `key` is "<thread>:<elicitation>", or "ask:<thread>:<seq>" for the agent's questions.
    fn answer(&mut self, key: &str, answer: Value) -> Result<(), String> {
        self.forms.remove(key);
        if self.asked.remove(key).is_some() {
            self.emit(Event::ApprovalResolved(key.to_string()));
            return Ok(());
        }
        let mut parts = key.splitn(2, ':');
        let thread = parts.next().and_then(|t| t.parse::<i64>().ok());
        let elicitation = parts.next().and_then(|e| e.parse::<u64>().ok());
        let (Some(thread), Some(elicitation)) = (thread, elicitation) else {
            self.emit(Event::ApprovalResolved(key.to_string()));
            return Ok(());
        };
        let mut p = answer;
        p["thread_id"] = json!(thread);
        p["elicitation"] = json!(elicitation);
        self.request("turn/answer", p, Pending::Answer(key.to_string()))?;
        Ok(())
    }

    fn handle(&mut self, mut v: Value) -> Result<(), String> {
        let Some(id) = v.get("id").and_then(Value::as_u64) else {
            return Ok(());
        };
        // Whatever the server says to the request that carried it, it has the message.
        if self.sent.as_ref().is_some_and(|s| s.request == Some(id)) {
            *self.sent = None;
        }
        if let Some(event) = v.get("event").and_then(Value::as_str) {
            if let Some((_, thread)) = self.sub.filter(|(s, _)| *s == id) {
                self.thread_event(thread, event, &v)?;
            } else if self.status_sub == Some(id) {
                self.list_event(event, &v);
            } else if (self.own == Some(id) || self.retrying == Some(id)) && event == "failed" {
                // The turn could not start: its thread's stream has nothing of it.
                self.own = None;
                self.retrying = None;
                let message = v
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or(&crate::i18n::tr("送信できませんでした"))
                    .to_string();
                self.emit(Event::Error(message));
                self.emit(Event::TurnDone { interrupted: false });
            } else if let Some(Pending::Rpc(tag, _)) = self.pending.get(&id) {
                // A screen's request answered as a stream (thread/btw): its text as it comes, then
                // its end.
                let tag = tag.clone();
                match event {
                    "delta" => {
                        let text = v.get("text").and_then(Value::as_str).unwrap_or("");
                        self.emit(Event::Notify {
                            method: "rpc/delta".into(),
                            params: json!({ "tag": tag, "text": text }),
                        });
                    }
                    "completed" => {
                        let kind = self.pending.remove(&id).unwrap_or(Pending::Ignore);
                        self.response(kind, Ok(v.get("result").cloned().unwrap_or(Value::Null)))?;
                    }
                    "failed" | "cancelled" => {
                        let kind = self.pending.remove(&id).unwrap_or(Pending::Ignore);
                        let message = v
                            .get("error")
                            .and_then(error_text)
                            .unwrap_or_else(|| crate::i18n::tr("停止しました"));
                        self.response(kind, Err(message))?;
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        let Some(kind) = self.pending.remove(&id) else {
            return Ok(());
        };
        let result = match v.get("error") {
            Some(e) => Err(error_text(e).unwrap_or_else(|| crate::i18n::tr("エラー"))),
            None => Ok(v.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
        };
        self.response(kind, result)
    }

    fn response(&mut self, kind: Pending, result: Result<Value, String>) -> Result<(), String> {
        match kind {
            Pending::Rpc(tag, conv) => {
                if let (Conv::Login | Conv::McpLogin, Ok(r)) = (conv, &result) {
                    if let Some(login) = r.get("login_id").and_then(Value::as_str) {
                        let watched = match conv {
                            Conv::McpLogin => Watched::Mcp(
                                r.get("server")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            ),
                            _ => Watched::Account,
                        };
                        self.logins
                            .push((login.to_string(), watched, Instant::now() + LOGIN_POLL));
                    }
                }
                let result = result.and_then(|r| convert(conv, vec![r], &mut self.ctx));
                self.emit(Event::Rpc { tag, result });
            }
            Pending::Part(gid, at) => {
                let done = match self.gathers.get_mut(&gid) {
                    Some(g) => {
                        g.answers[at] = Some(result);
                        g.answers.iter().all(Option::is_some)
                    }
                    None => false,
                };
                if done {
                    if let Some(g) = self.gathers.remove(&gid) {
                        // Each quote is answered on its own: one that failed is told as failed.
                        let answers: Result<Vec<Value>, String> = g
                            .answers
                            .into_iter()
                            .map(|a| match (a, g.conv) {
                                (Some(Err(_)), Conv::Quotes) => Ok(Value::Null),
                                (a, _) => a.unwrap_or(Ok(Value::Null)),
                            })
                            .collect();
                        let result = answers.and_then(|list| convert(g.conv, list, &mut self.ctx));
                        self.emit(Event::Rpc { tag: g.tag, result });
                    }
                }
            }
            Pending::StopJobs(tag, thread) => match result {
                Ok(r) => {
                    for job in r
                        .get("jobs")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        if job.get("running").and_then(Value::as_bool).unwrap_or(false) {
                            if let Some(j) = job.get("id").and_then(Value::as_u64) {
                                self.request(
                                    "thread/jobs/stop",
                                    json!({ "thread_id": thread, "job_id": j }),
                                    Pending::Ignore,
                                )?;
                            }
                        }
                    }
                    self.emit(Event::Rpc {
                        tag,
                        result: Ok(json!({})),
                    });
                }
                Err(e) => self.emit(Event::Rpc {
                    tag,
                    result: Err(e),
                }),
            },
            Pending::LoginStatus(watched) => {
                let r = result.unwrap_or_else(|e| json!({ "status": "failed", "error": e }));
                let status = r.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "waiting" {
                    if let Some(login) = r.get("login_id").and_then(Value::as_str) {
                        self.logins
                            .push((login.to_string(), watched, Instant::now() + LOGIN_POLL));
                    }
                    return Ok(());
                }
                let success = status == "done";
                let error = r.get("error").cloned().unwrap_or(Value::Null);
                match watched {
                    Watched::Account => self.emit(Event::Notify {
                        method: "inocode/accounts/loginCompleted".into(),
                        params: json!({
                            "success": success, "error": error, "cancelled": status == "cancelled",
                        }),
                    }),
                    Watched::Mcp(name) => self.emit(Event::Notify {
                        method: "mcpServer/oauthLogin/completed".into(),
                        params: json!({ "name": name, "success": success, "error": error }),
                    }),
                }
            }
            Pending::Defaults => {
                if let Ok(r) = result {
                    let provider = r
                        .pointer("/default/provider")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let model = r
                        .pointer("/default/model")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !provider.is_empty() {
                        self.emit(Event::Account {
                            logged_in: true,
                            label: gui_provider(&provider),
                        });
                        self.ctx.default_model = Some((provider.clone(), model));
                        self.request(
                            "models/list",
                            json!({ "provider": provider }),
                            Pending::DefaultModels,
                        )?;
                    }
                }
            }
            Pending::DefaultModels => {
                if let Ok(r) = result {
                    let mut list =
                        parse_models(&models_in_codex_shape(&r, self.ctx.default_model.as_ref()));
                    if let Some((p, _)) = &self.ctx.default_model {
                        for m in &mut list {
                            m.provider = gui_provider(p);
                        }
                    }
                    self.settings.programs = list.clone();
                    self.emit(Event::Models(list));
                }
            }
            Pending::ThreadStart(prompt) => match result {
                Ok(r) => {
                    let Some(thread) = r.get("thread_id").and_then(Value::as_i64) else {
                        return Err(crate::i18n::tr("thread/start の応答にスレッドがありません"));
                    };
                    *self.active = Some(thread);
                    self.told = None;
                    self.last_seq = Some(0);
                    self.subscribe(thread)?;
                    self.emit(Event::ThreadActive {
                        id: thread.to_string(),
                        title: String::new(),
                    });
                    self.emit(Event::Threads(Vec::new()));
                    self.request(
                        "thread/settings",
                        json!({ "thread_id": thread }),
                        Pending::ThreadSettings(true),
                    )?;
                    if prompt.is_none() && !self.held {
                        self.emit(Event::History(Vec::new()));
                    }
                    self.panels(thread)?;
                    match prompt {
                        Some((text, items)) => self.prompt(text, items)?,
                        None => self.release()?,
                    }
                }
                Err(e) => {
                    let why = crate::i18n::trf("スレッドを始められません: {}", &[&e]);
                    match self.remote && self.sent.is_some() {
                        true => {
                            self.held = false;
                            self.give_back(why);
                            self.emit(Event::TurnDone { interrupted: false });
                        }
                        false => {
                            *self.sent = None;
                            self.emit(Event::Error(why));
                        }
                    }
                }
            },
            Pending::Folder(folder, rest) => match result {
                Ok(r) if matches!(r["kind"].as_str(), Some("directory" | "symlink")) => {
                    self.use_folder(folder)?;
                }
                _ => self.first_folder(rest)?,
            },
            Pending::LatestFolder => {
                // The server lists the thread of the latest activity first.
                let latest = result.ok().and_then(|r| {
                    r.get("threads")?
                        .as_array()?
                        .iter()
                        .filter_map(|t| t.get("project")?.as_str())
                        .find(|p| !p.is_empty())
                        .map(str::to_string)
                });
                match latest {
                    Some(folder) => self.use_folder(folder)?,
                    None => {
                        *self.cwd = None;
                        self.unhold(crate::i18n::tr("作業フォルダーを選択してください"));
                        self.emit(Event::NeedFolder);
                    }
                }
            }
            Pending::Sent => {
                if let Some(sent) = self.sent.take() {
                    let arrived =
                        !sent.wire.is_empty() && result.as_ref().is_ok_and(|read| sent.is_in(read));
                    // A turn that runs may not have written its message yet, and a long one can
                    // have moved it off the page. Without the number of the last message before
                    // it, the same words sent earlier could be taken for it.
                    let sure = !self.live
                        && !sent.wire.is_empty()
                        && result.as_ref().is_ok_and(|read| sent.covered_by(read));
                    if !arrived || sent.after.is_none() {
                        self.emit(sent.give_back(crate::i18n::tr(match sure {
                            true => NOT_SENT,
                            false => MAYBE_SENT,
                        })));
                    }
                }
            }
            Pending::FindEmpty(project) => {
                let empty = result.as_ref().ok().and_then(|r| {
                    r.get("threads")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .find(|t| {
                            t.get("messages").and_then(Value::as_i64) == Some(0)
                                && t.get("project").and_then(Value::as_str)
                                    == Some(project.as_str())
                        })
                        .and_then(|t| t.get("thread_id").and_then(Value::as_i64))
                });
                match empty {
                    Some(t) => {
                        *self.active = Some(t);
                        self.ctx.titles.insert(t, String::new());
                        self.open_as(t, true)?;
                    }
                    None => {
                        self.request(
                            "thread/start",
                            json!({ "project": project }),
                            Pending::ThreadStart(None),
                        )?;
                    }
                }
            }
            Pending::ThreadRead(thread, empty) => match result {
                Ok(r) => {
                    if *self.active == Some(thread) {
                        let last = r["messages"]
                            .as_array()
                            .and_then(|m| m.last()?["seq"].as_i64());
                        self.last_seq = Some(last.unwrap_or(0).max(self.last_seq.unwrap_or(0)));
                    }
                    // The screens take a thread without a title for a new one, which gets the
                    // model chosen last.
                    let title = if empty {
                        String::new()
                    } else {
                        self.ctx
                            .titles
                            .get(&thread)
                            .cloned()
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| crate::i18n::tr("(無題)"))
                    };
                    self.emit(Event::ThreadActive {
                        id: thread.to_string(),
                        title,
                    });
                    // The message that waits for this empty thread is on the screen already.
                    let held = empty && self.held;
                    if !held {
                        self.emit(Event::History(history(&r)));
                    }
                    // The turn that runs was told before the screen took the thread.
                    if self.remote && self.live {
                        self.emit(Event::TurnStarted);
                    }
                    if held {
                        self.release()?;
                    }
                }
                Err(e) => {
                    let why = crate::i18n::trf("スレッドを開けません: {}", &[&e]);
                    match empty && self.held {
                        true => self.unhold(why),
                        false => self.emit(Event::Error(why)),
                    }
                }
            },
            Pending::ThreadSettings(empty) => {
                if let Ok(r) = result {
                    let text = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                    self.told = Some((
                        r.get("provider")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        r.get("model").and_then(Value::as_str).map(str::to_string),
                        r.get("effort").and_then(Value::as_str).map(str::to_string),
                        r.get("plan").and_then(Value::as_bool).unwrap_or(false),
                        r.get("fast").and_then(Value::as_bool).unwrap_or(false),
                        r.get("daybreak").and_then(Value::as_bool).unwrap_or(false),
                    ));
                    // A thread with nothing in it yet takes the model on the screen; its own answer
                    // is shown once it has it.
                    if empty {
                        if let (Some(thread), true) = (*self.active, self.settings.model.is_some())
                        {
                            if let Some(p) = self.change(thread) {
                                self.request("thread/settings", p, Pending::ThreadSettings(false))?;
                                return Ok(());
                            }
                        }
                    }
                    // The screens read the mode as the other server's policy, sandbox and reviewer.
                    let (approval, sandbox, reviewer) = match text("mode").as_str() {
                        "on-request" => ("on-request", "workspaceWrite", ""),
                        "auto" => ("on-request", "workspaceWrite", "auto_review"),
                        "full" => ("never", "dangerFullAccess", ""),
                        "" => ("", "", ""),
                        _ => ("untrusted", "readOnly", ""),
                    };
                    self.emit(Event::Applied {
                        model: text("model"),
                        provider: match text("provider").as_str() {
                            "" => String::new(),
                            provider => gui_provider(provider),
                        },
                        effort: text("effort"),
                        approval: approval.into(),
                        sandbox: sandbox.into(),
                        reviewer: reviewer.into(),
                        cwd: self.cwd.clone().unwrap_or_default(),
                        modes: Some((
                            r.get("fast").and_then(Value::as_bool).unwrap_or(false),
                            r.get("daybreak").and_then(Value::as_bool).unwrap_or(false),
                        )),
                    });
                }
            }
            Pending::SettingsThenTurn(text, items) => {
                if let Err(e) = &result {
                    *self.sent = None;
                    self.emit(Event::Error(crate::i18n::trf(
                        "モデルの設定を変更できません: {}",
                        &[&e],
                    )));
                    self.told = None;
                    self.emit(Event::TurnDone { interrupted: false });
                    return Ok(());
                }
                if let Some(thread) = *self.active {
                    if text.starts_with('/') && items.is_empty() {
                        self.slash(thread, text)?;
                    } else {
                        self.turn_start(thread, text, items, None)?;
                    }
                }
            }
            Pending::Answer(key) => {
                if let Err(e) = result {
                    self.emit(Event::Error(crate::i18n::trf(
                        "回答を送信できません: {}",
                        &[&e],
                    )));
                }
                self.emit(Event::ApprovalResolved(key));
            }
            Pending::Command(name) => {
                self.own = None;
                self.retrying = None;
                match result {
                    Ok(mut shown) => {
                        if let Some(fields) = shown.as_object_mut() {
                            fields.remove("command");
                        }
                        let detail = serde_json::to_string_pretty(&shown).unwrap_or_default();
                        self.emit(Event::Note {
                            id: format!("command-{}", self.next_id),
                            text: name,
                            detail,
                        });
                    }
                    Err(e) => self.emit(Event::Error(format!("{name}: {e}"))),
                }
                self.emit(Event::TurnDone { interrupted: false });
            }
            Pending::Panel(method) => {
                if let Ok(params) = result {
                    self.emit(Event::Notify {
                        method: method.into(),
                        params,
                    });
                }
            }
            Pending::Ignore => {}
        }
        Ok(())
    }

    /// A new thread of another machine works in `folder`.
    fn use_folder(&mut self, folder: String) -> Result<(), String> {
        *self.cwd = Some(folder.clone());
        self.request("thread/list", json!({}), Pending::FindEmpty(folder))?;
        Ok(())
    }

    /// Asks how each sign-in in progress stands, when its time has come.
    fn poll_logins(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let (due, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.logins)
            .into_iter()
            .partition(|(_, _, at)| *at <= now);
        self.logins = wait;
        for (login, watched, _) in due {
            let method = match watched {
                Watched::Account => "accounts/login/status",
                Watched::Mcp(_) => "mcp/login/status",
            };
            self.request(
                method,
                json!({ "login_id": login }),
                Pending::LoginStatus(watched),
            )?;
        }
        Ok(())
    }

    fn end_thinking(&mut self) {
        if let Some(id) = self.thinking.take() {
            self.emit(Event::Tool {
                id,
                text: crate::i18n::tr("思考しました"),
                detail: String::new(),
            });
        }
    }

    fn begin_turn(&mut self) {
        self.own = None;
        self.assistant_open = false;
        self.thinking = None;
        if !self.live {
            self.live = true;
            self.emit(Event::TurnStarted);
        }
    }

    /// A change to the list of threads, or a thread's status (`thread/status/subscribe`).
    fn list_event(&mut self, event: &str, v: &Value) {
        let thread = v
            .get("thread_id")
            .and_then(Value::as_i64)
            .map(|t| t.to_string())
            .unwrap_or_default();
        let method = match event {
            "status" | "thread_created" => "thread/status/changed",
            "thread_renamed" => {
                if let (Ok(t), Some(title)) = (
                    thread.parse::<i64>(),
                    v.get("title").and_then(Value::as_str),
                ) {
                    self.ctx.titles.insert(t, title.to_string());
                }
                "thread/name/updated"
            }
            "thread_archived" => "thread/archived",
            "thread_unarchived" => "thread/unarchived",
            "thread_deleted" => "thread/deleted",
            _ => {
                self.notice(event, v);
                return;
            }
        };
        let mut params = json!({ "threadId": thread });
        if let Some(title) = v.get("title") {
            params["name"] = title.clone();
        }
        self.emit(Event::Notify {
            method: method.into(),
            params,
        });
    }

    /// Passes a server notice on under the screens' name for it.
    fn notice(&self, event: &str, v: &Value) {
        if let Some((_, method)) = NOTICES.iter().find(|(name, _)| *name == event) {
            let params = v.get("params").cloned().unwrap_or(Value::Null);
            self.emit(Event::Notify {
                method: (*method).into(),
                params,
            });
        }
    }

    /// An event of the active thread (`thread/subscribe`).
    fn thread_event(&mut self, thread: i64, event: &str, v: &Value) -> Result<(), String> {
        match event {
            "status" => {
                let status = v.get("status").and_then(Value::as_str).unwrap_or("idle");
                let idle = status == "idle";
                self.queue.starting = self.queue.idle && !idle && self.own.is_none();
                self.queue.idle = idle;
                if status != "idle" && !self.live {
                    self.begin_turn();
                }
            }
            "turn_started" => {
                self.queue.starting = false;
                self.begin_turn();
            }
            "delta" => {
                self.end_thinking();
                if !self.assistant_open {
                    self.assistant_open = true;
                    self.emit(Event::AssistantStart);
                }
                if let Some(text) = v.get("text").and_then(Value::as_str) {
                    self.emit(Event::Delta(text.to_string()));
                }
            }
            "thinking" => {
                let text = v
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let id = match &self.thinking {
                    Some(id) => id.clone(),
                    None => {
                        self.think_count += 1;
                        let id = format!("think-{thread}-{}", self.think_count);
                        self.thinking = Some(id.clone());
                        self.emit(Event::Tool {
                            id: id.clone(),
                            text: crate::i18n::tr("思考しています…"),
                            detail: String::new(),
                        });
                        id
                    }
                };
                self.emit(Event::ToolDelta { id, delta: text });
            }
            "message" => {
                if let (Some(seq), Some(last)) = (
                    v.pointer("/message/seq").and_then(Value::as_i64),
                    self.last_seq,
                ) {
                    self.last_seq = Some(last.max(seq));
                }
                let body = v.pointer("/message/message/body").unwrap_or(&Value::Null);
                match body.get("role").and_then(Value::as_str) {
                    Some("assistant") => {
                        self.end_thinking();
                        self.assistant_open = false;
                        let pending = self.pending_answer.take();
                        let wrote = body
                            .get("parts")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .any(|part| {
                                part.get("type").and_then(Value::as_str) == Some("text")
                                    && part
                                        .get("text")
                                        .and_then(Value::as_str)
                                        .is_some_and(|text| !text.trim().is_empty())
                            });
                        if let Some(label) = pending.filter(|_| wrote) {
                            self.emit(Event::AnswerStats(label));
                        }
                        for part in body
                            .get("parts")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if part.get("type").and_then(Value::as_str) == Some("tool_call") {
                                let call = part
                                    .get("call_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let name = part
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let args = part
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                self.emit(Event::Tool {
                                    id: call.clone(),
                                    text: tool_line(&name, &args, None),
                                    detail: pretty(&args),
                                });
                                if name == "plan" {
                                    if let Some(items) = serde_json::from_str::<Value>(&args)
                                        .ok()
                                        .and_then(|a| a.get("items").cloned())
                                    {
                                        self.emit(Event::Notify { method: "gui/plan".into(), params: json!({ "threadId": thread.to_string(), "plan": items }) });
                                    }
                                }
                                self.calls.insert(call, (name, args));
                            }
                        }
                    }
                    Some("tool_result") => {
                        let call = body
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let (name, args) = self
                            .calls
                            .get(&call)
                            .map_or(("", ""), |(n, a)| (n.as_str(), a.as_str()));
                        let failed = body
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        let content = body.get("content").and_then(Value::as_str).unwrap_or("");
                        self.emit(Event::Tool {
                            id: call,
                            text: tool_line(name, args, Some(failed)),
                            detail: format!("{}\n\n{content}", pretty(args)),
                        });
                    }
                    _ => {}
                }
            }
            "elicitation" => self.elicitation(thread, v.get("elicitation").unwrap_or(&Value::Null)),
            "answered" => {
                if let Some(id) = v.get("elicitation").and_then(Value::as_u64) {
                    let key = format!("{thread}:{id}");
                    self.forms.remove(&key);
                    self.emit(Event::ApprovalResolved(key));
                }
            }
            "usage" => {
                let t = v.get("tokens").unwrap_or(&Value::Null);
                let n = |p: &str| t.pointer(p).and_then(Value::as_i64).unwrap_or(0);
                let (used, window) = (n("/context_used"), n("/context_window"));
                let percent = if window > 0 {
                    (used * 100 / window) as i32
                } else {
                    0
                };
                let text = if window > 0 {
                    crate::i18n::trf("{} / {} トークン", &[&used, &window])
                } else {
                    crate::i18n::trf("{} トークン", &[&used])
                };
                self.emit(Event::Usage { percent, text });
                let (input, cached, output) =
                    (n("/total/input"), n("/total/cached"), n("/total/output"));
                self.emit(Event::TokenSplit {
                    input,
                    cached,
                    output,
                    total: input + output,
                });
                self.emit(Event::TokenTotals {
                    total: input + output,
                    last_total: n("/input") + n("/output"),
                    last_output: n("/output"),
                    last_ms: n("/duration_ms"),
                });
                if t.get("purpose").and_then(Value::as_str) == Some("turn") {
                    self.pending_answer = t
                        .get("output")
                        .and_then(Value::as_i64)
                        .filter(|output| *output > 0)
                        .map(|output| {
                            crate::metrics::answer_label(
                                output,
                                t.get("output_per_second").and_then(Value::as_f64),
                            )
                        });
                }
            }
            "title_updated" => {
                let title = v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.ctx.titles.insert(thread, title.clone());
                self.emit(Event::Notify {
                    method: "thread/name/updated".into(),
                    params: json!({ "threadId": thread.to_string(), "name": title }),
                });
            }
            "compaction_started" => self.emit(Event::Note {
                id: format!("compact-{thread}"),
                text: crate::i18n::tr("会話を要約しています…"),
                detail: String::new(),
            }),
            "compaction_ended" => self.emit(Event::Note {
                id: format!("compact-{thread}"),
                text: crate::i18n::tr("会話を要約しました"),
                detail: String::new(),
            }),
            "diff" => {
                let d = v.get("diff").unwrap_or(&Value::Null);
                let files = changed_files(&d["files"]);
                if !files.is_empty() {
                    let mut detail = files.join("\n");
                    if let Some(text) = d.get("text").and_then(Value::as_str) {
                        detail = format!("{detail}\n\n{text}");
                    }
                    if d.get("truncated").and_then(Value::as_bool).unwrap_or(false) {
                        detail.push_str(&crate::i18n::tr("\n（長いため省略）"));
                    }
                    self.emit(Event::Note {
                        id: format!("turn-diff-{thread}"),
                        text: crate::i18n::trf("{} 件のファイルを編集しました", &[&files.len()]),
                        detail,
                    });
                }
            }
            "refused" => {
                let r = v.get("result").unwrap_or(&Value::Null);
                if r.get("stays").and_then(Value::as_bool) == Some(true) {
                    self.moved = Some(thread);
                }
                if let Some((text, detail)) = refused_note(r) {
                    let by = r.get("by").and_then(Value::as_str).unwrap_or("");
                    self.emit(Event::Note {
                        id: format!("refused-{thread}-{by}-{}", self.next_id),
                        text,
                        detail,
                    });
                }
            }
            "gone" => {
                let (id, text, detail) = gone_note(v.get("result").unwrap_or(&Value::Null));
                self.emit(Event::Note { id, text, detail });
            }
            "request_check" => {
                let (text, detail) = request_check_note(v.get("result").unwrap_or(&Value::Null));
                self.emit(Event::Note {
                    id: format!("request-check-{thread}-{}", self.next_id),
                    text,
                    detail,
                });
            }
            "moved" => {
                if let Some((text, detail)) = moved_note(v.get("result").unwrap_or(&Value::Null)) {
                    self.emit(Event::Note {
                        id: format!("moved-{thread}-{}", self.next_id),
                        text,
                        detail,
                    });
                }
            }
            "helper" => {
                // A debate's speeches, as the engine runs them; other helpers show in their tool row.
                let r = v.get("result").unwrap_or(&Value::Null);
                if r.get("helper").and_then(Value::as_str) == Some("debate") {
                    let call = r.get("call_id").and_then(Value::as_str).unwrap_or("");
                    let step = r.get("step").cloned().unwrap_or(Value::Null);
                    self.emit(Event::Notify { method: "debate/step".into(), params: json!({ "threadId": thread.to_string(), "callId": call, "step": step }) });
                }
            }
            "delegated" => {
                let r = v.get("result").unwrap_or(&Value::Null);
                let member = r.get("member").and_then(Value::as_str).unwrap_or("");
                let to = r
                    .get("thread_id")
                    .map(|t| t.to_string())
                    .unwrap_or_default();
                self.emit(Event::Note {
                    id: format!("delegated-{thread}-{to}"),
                    text: crate::i18n::trf("{} に委任しました（スレッド {}）", &[&member, &to]),
                    detail: String::new(),
                });
                self.emit(Event::Threads(Vec::new()));
            }
            "hook" => {
                let text = v.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.trim().is_empty() {
                    self.emit(Event::Note {
                        id: format!("hook-{thread}-{}", self.next_id),
                        text: crate::i18n::tr("フックの通知"),
                        detail: text.to_string(),
                    });
                }
            }
            "background" => {
                let r = v.get("result").unwrap_or(&Value::Null);
                // Drawing from an imported thread is shown on its question bar, not as a note.
                if r.get("kind").and_then(Value::as_str) == Some("extraction") {
                    let mut params = r.clone();
                    params["threadId"] = json!(thread.to_string());
                    self.emit(Event::Notify {
                        method: "inocode/import/extraction".into(),
                        params,
                    });
                    return Ok(());
                }
                self.emit(Event::Note {
                    id: format!("background-{thread}-{}", self.next_id),
                    text: crate::i18n::tr("バックグラウンドタスクの通知"),
                    detail: serde_json::to_string_pretty(r).unwrap_or_default(),
                });
            }
            "queue" => {
                let messages: Vec<(i64, String)> = v
                    .get("queue")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|q| {
                        let id = q.get("queue_id")?.as_i64()?;
                        Some((id, q.get("prompt")?.as_str()?.to_string()))
                    })
                    .collect();
                let before = std::mem::replace(&mut self.queue.messages, messages);
                let sent = before.into_iter().next().filter(|(first, _)| {
                    self.queue.starting && self.queue.messages.iter().all(|(id, _)| id != first)
                });
                if let Some((_, text)) = sent {
                    self.queue.starting = false;
                    self.emit(Event::Notify {
                        method: "thread/queue/sent".into(),
                        params: json!({ "threadId": thread.to_string(), "text": text }),
                    });
                }
                self.emit(Event::Notify {
                    method: "thread/queue/changed".into(),
                    params: json!({ "threadId": thread.to_string() }),
                });
            }
            "queue_failed" => {
                let why = v
                    .get("error")
                    .and_then(error_text)
                    .unwrap_or_else(|| crate::i18n::tr("失敗しました"));
                self.emit(Event::Note {
                    id: format!("queue-failed-{thread}-{}", self.next_id),
                    text: crate::i18n::trf("キューのメッセージを送信できませんでした: {}", &[&why]),
                    detail: why,
                });
            }
            "jobs" => self.emit(Event::Notify {
                method: "thread/backgroundTerminals/changed".into(),
                params: json!({ "threadId": thread.to_string() }),
            }),
            // The message answered again is on the screen already, and a history read now may lack
            // it: the turn stores it a moment later.
            // Taken back while the turn already runs: the message is answered again, here or in
            // another window, and stays.
            "rewound" if self.retrying.take().is_some() || self.live => {
                self.emit(Event::AnswerTakenBack)
            }
            "rewound" | "lagged" => {
                self.request(
                    "thread/read",
                    json!({ "thread_id": thread }),
                    Pending::ThreadRead(thread, false),
                )?;
            }
            "thread_renamed" => {
                let title = v
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.ctx.titles.insert(thread, title.clone());
                self.emit(Event::ThreadTitle(title));
            }
            "thread_deleted" => {
                self.sub = None;
                if *self.active == Some(thread) {
                    *self.active = None;
                    self.fresh()?;
                }
            }
            "turn_ended" => {
                let reason = v
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                self.end_thinking();
                self.assistant_open = false;
                match reason {
                    "failed" => {
                        let message = v
                            .get("error")
                            .and_then(error_text)
                            .unwrap_or_else(|| crate::i18n::tr("失敗しました"));
                        self.emit(Event::Error(message));
                    }
                    "length" => self.emit(Event::Error(crate::i18n::tr(
                        "回答が出力の上限に達したため停止しました",
                    ))),
                    _ => {}
                }
                for w in v
                    .get("warnings")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let text = w
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| w.to_string());
                    self.emit(Event::Note {
                        id: format!("warn-{thread}-{}", self.next_id),
                        text,
                        detail: String::new(),
                    });
                }
                self.ask(thread, v.get("questions").unwrap_or(&Value::Null));
                if self.live {
                    self.live = false;
                    self.emit(Event::TurnDone {
                        interrupted: reason == "cancelled",
                    });
                }
                // The server moved the thread to the model that answered; the screen shows it.
                if self.moved.take() == Some(thread) {
                    self.request(
                        "thread/settings",
                        json!({ "thread_id": thread }),
                        Pending::ThreadSettings(false),
                    )?;
                }
                self.emit(Event::Threads(Vec::new()));
                self.panels(thread)?;
            }
            _ => self.notice(event, v),
        }
        Ok(())
    }

    fn elicitation(&mut self, thread: i64, q: &Value) {
        let id = q.get("id").and_then(Value::as_u64).unwrap_or(0);
        let key = format!("{thread}:{id}");
        let mode = q.get("mode").and_then(Value::as_str).unwrap_or("");
        if let Some(items) = super::approval::elicitation_questions(q) {
            self.forms.insert(key.clone(), q.clone());
            self.emit(Event::Questions { key, items });
            return;
        }
        let secret = secret_question(q).filter(|_| mode == "approval");
        let once = secret.is_some();
        let (title, detail) = secret.unwrap_or_else(|| match mode {
            "approval" => {
                let tool = q.get("tool").and_then(Value::as_str).unwrap_or("");
                let args = q.get("arguments").and_then(Value::as_str).unwrap_or("");
                let reason = q.get("reason").and_then(Value::as_str).unwrap_or("");
                (
                    crate::i18n::trf("{} を許可しますか", &[&tool_head(tool, args)]),
                    approval_text(tool, args, reason),
                )
            }
            "plan" => (
                crate::i18n::tr("この計画で進めますか"),
                q.get("plan")
                    .map(|p| {
                        p.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| p.to_string())
                    })
                    .unwrap_or_default(),
            ),
            "url" => (
                q.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or(&crate::i18n::tr("ページを開いて続けてください"))
                    .to_string(),
                q.get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
            _ => (
                q.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or(&crate::i18n::tr("回答が必要です"))
                    .to_string(),
                serde_json::to_string_pretty(q).unwrap_or_default(),
            ),
        });
        let lines = detail
            .lines()
            .map(|l| (l.to_string(), 0))
            .collect::<Vec<_>>();
        let long = lines.len() > 12;
        self.emit(Event::Approval(ApprovalInfo {
            key,
            thread: thread.to_string(),
            title,
            detail,
            summary: String::new(),
            lines,
            long,
            simple: mode != "approval",
            persist_always: mode == "approval" && !once,
            once,
        }));
    }

    /// The questions of the agent's `ask` tool, at the end of its turn.
    fn ask(&mut self, thread: i64, questions: &Value) {
        for entry in questions.as_array().into_iter().flatten() {
            let Some(seq) = entry.get("seq").and_then(Value::as_i64) else {
                continue;
            };
            let list: Vec<&Value> = entry
                .get("questions")
                .and_then(Value::as_array)
                .map(|a| a.iter().collect())
                .unwrap_or_default();
            if list.is_empty() {
                continue;
            }
            let key = format!("ask:{thread}:{seq}");
            let items: Vec<QuestionInfo> = list
                .iter()
                .enumerate()
                .map(|(i, q)| QuestionInfo {
                    id: i.to_string(),
                    header: String::new(),
                    question: q
                        .get("question")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    options: q
                        .get("options")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|o| {
                            o.get("label")
                                .and_then(Value::as_str)
                                .or_else(|| o.as_str())
                                .map(str::to_string)
                        })
                        .collect(),
                    secret: false,
                })
                .collect();
            let questions = items.iter().map(|q| q.question.clone()).collect();
            self.asked.insert(
                key.clone(),
                Asked {
                    thread,
                    seq,
                    questions,
                },
            );
            self.emit(Event::Questions { key, items });
        }
    }

    /// Serves the connection numbered `connection`: a thread reads its frames into `inputs`,
    /// so this one sleeps until a frame or a command comes, or a sign-in is due to be asked.
    /// `early` are the commands that came before it was open; the ones not carried out stay there.
    fn run(
        &mut self,
        inputs: &mpsc::Sender<Input>,
        rx: &Receiver<Input>,
        connection: u64,
        early: &mut VecDeque<Command>,
    ) -> End {
        if let Err(e) = self.start() {
            return End::Lost(e);
        }
        let mut reader = match self.frames.blocking_reader() {
            Ok(reader) => reader,
            Err(e) => return End::Lost(e),
        };
        let to = inputs.clone();
        std::thread::spawn(move || loop {
            let read = reader.poll();
            let failed = read.is_err();
            if to.send(Input::Frames(connection, read)).is_err() || failed {
                break;
            }
        });
        let mut end = None;
        while let Some(cmd) = early.pop_front() {
            end = match self.command(cmd) {
                Ok(end) => end,
                Err(e) => Some(End::Lost(e)),
            };
            if end.is_some() {
                break;
            }
        }
        let end = end.unwrap_or_else(|| self.serve(rx, connection));
        self.frames.close();
        end
    }

    fn serve(&mut self, rx: &Receiver<Input>, connection: u64) -> End {
        loop {
            if let Err(e) = self.poll_logins() {
                return End::Lost(e);
            }
            let next = self.logins.iter().map(|(_, _, at)| *at).min();
            let input = match next {
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(input) => input,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return End::Quit,
                },
                None => match rx.recv() {
                    Ok(input) => input,
                    Err(_) => return End::Quit,
                },
            };
            match input {
                Input::Closed => return End::Quit,
                Input::Command(cmd) => match self.command(cmd) {
                    Ok(Some(end)) => return end,
                    Ok(None) => {}
                    Err(e) => return End::Lost(e),
                },
                Input::Frames(from, _) if from != connection => {}
                Input::Opened(..) => {}
                Input::Frames(_, Err(e)) => return End::Lost(e),
                Input::Frames(_, Ok(values)) => {
                    for v in values {
                        if let Err(e) = self.handle(v) {
                            return End::Lost(e);
                        }
                    }
                }
            }
        }
    }
}

/// The server this client started has ended.
fn own_ended(child: &mut Option<Child>) -> bool {
    child
        .as_mut()
        .is_some_and(|c| c.try_wait().ok().flatten().is_some())
}

const NOT_SENT: &str = crate::i18n::mark("接続が切れたため、このメッセージは送信されませんでした");
const MAYBE_SENT: &str =
    crate::i18n::mark("接続が切れたため、このメッセージが届いたか確認できませんでした");

/// What the connections have in common: the thread that is open and what a new one starts with.
#[derive(Default)]
struct Kept {
    active: Option<i64>,
    cwd: Option<String>,
    settings: Settings,
    sent: Option<Sent>,
    /// The open thread is read again before the list with its title comes.
    titles: HashMap<i64, String>,
}

/// A command that comes while nothing is connected. Some ends the waiting.
fn idle(kept: &mut Kept, on_event: &impl Fn(Event), cmd: Command) -> Option<End> {
    let unsent = |text: String, items: Vec<Value>| {
        on_event(Event::Unsent {
            text,
            items,
            why: crate::i18n::tr("未接続のため送信できません"),
        });
        on_event(Event::TurnDone { interrupted: false });
    };
    match cmd {
        Command::Quit => return Some(End::Quit),
        Command::Reconnect | Command::SwitchTransport => return Some(End::Again),
        Command::SwitchHost(host) => return Some(End::Switch(host)),
        Command::RestartServer => return Some(End::Restart),
        Command::Prompt(text) => unsent(text, Vec::new()),
        Command::PromptWith(text, items) => unsent(text, items),
        Command::SetSettings(s) => kept.settings = *s,
        Command::OpenThread(id) => kept.active = id.parse().ok().or(kept.active),
        Command::NewThread => kept.active = None,
        Command::NewThreadIn(folder) => {
            kept.active = None;
            kept.cwd = Some(folder);
        }
        Command::Steer { key, .. } => on_event(Event::Rpc {
            tag: format!("prompt.steer:{key}"),
            result: Err(crate::i18n::tr("未接続です")),
        }),
        Command::Rpc {
            tag,
            method,
            params,
        } if !mock_rpc(on_event, &tag, &method, &params) => {
            on_event(Event::Rpc {
                tag,
                result: Err(crate::i18n::tr("未接続です")),
            });
        }
        _ => {}
    }
    None
}

/// Whether a command ends the connection, or the waiting for one: what comes after it is of the
/// next one.
fn ends(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::Quit
            | Command::Reconnect
            | Command::SwitchTransport
            | Command::SwitchHost(_)
            | Command::RestartServer
    )
}

/// Takes the commands that came while a server was started, up to one that ends the connection:
/// the first thread starts with the settings and in the folder that are already told.
fn take_early(rx: &Receiver<Input>, kept: &mut Kept, early: &mut VecDeque<Command>) {
    if early.back().is_some_and(ends) {
        return;
    }
    while let Ok(input) = rx.try_recv() {
        let cmd = match input {
            Input::Command(Command::SetSettings(s)) => {
                kept.settings = *s;
                continue;
            }
            Input::Command(cmd) => cmd,
            Input::Closed => Command::Quit,
            Input::Frames(..) | Input::Opened(..) => continue,
        };
        let last = ends(&cmd);
        early.push_back(cmd);
        if last {
            break;
        }
    }
}

/// Tells the thread that opens a connection that nobody waits for it any more.
struct Given(Arc<AtomicBool>);

impl Drop for Given {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Opens the connection to another machine on a thread of its own, so that the person can turn to
/// something else meanwhile. The commands that only a connection can carry out wait in `early`.
fn open_remote(
    host: &Host,
    connection: u64,
    inputs: &mpsc::Sender<Input>,
    rx: &Receiver<Input>,
    kept: &mut Kept,
    early: &mut VecDeque<Command>,
) -> Result<Frames, End> {
    let (to, host) = (inputs.clone(), host.clone());
    let deadline = Instant::now() + remote::OPEN;
    let given_up = Given(Arc::default());
    let stop = given_up.0.clone();
    std::thread::spawn(move || {
        let opened = remote::open(&host, deadline, &stop).map(|r| Frames::Remote(Box::new(r)));
        let _ = to.send(Input::Opened(connection, opened));
    });
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Input::Opened(n, opened)) if n == connection => {
                return opened.map_err(|e| match e {
                    Failure::Refused(e) => End::Refused(e),
                    Failure::Other(e) => End::Lost(e),
                })
            }
            Ok(Input::Command(cmd)) => match cmd {
                Command::Quit => return Err(End::Quit),
                Command::Reconnect | Command::SwitchTransport => return Err(End::Again),
                Command::SwitchHost(host) => return Err(End::Switch(host)),
                Command::RestartServer => {}
                Command::SetSettings(s) => kept.settings = *s,
                cmd => early.push_back(cmd),
            },
            Ok(Input::Frames(..) | Input::Opened(..)) => {}
            Ok(Input::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => return Err(End::Quit),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(End::Lost(crate::i18n::tr("サーバーからの応答がありません")))
            }
        }
    }
}

/// The connection to the server of the phone the window runs on, which the app's service runs.
#[cfg(target_os = "android")]
fn open_local(_: &mut Option<Child>) -> Result<Frames, String> {
    let port = port();
    if let Ok(frames) = Frames::connect(port) {
        return Ok(frames);
    }
    crate::platform::server("start")?;
    let deadline = Instant::now() + SERVER_START;
    loop {
        match Frames::connect(port) {
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(_) => {
                return Err(crate::i18n::tr(
                    "サーバーの起動が時間内に終わりませんでした",
                ))
            }
            opened => return opened,
        }
    }
}

/// The connection to this PC's server, which is started when none answers.
#[cfg(not(target_os = "android"))]
fn open_local(child: &mut Option<Child>) -> Result<Frames, String> {
    let port = port();
    // Windows takes about 2 s to refuse a connection to a closed port, so a server known
    // to have ended is started without trying it first.
    if own_ended(child) {
        *child = Some(start_server()?);
        return Frames::connect(port);
    }
    Frames::connect(port).or_else(|first| {
        if child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_none())
        {
            return Err(first);
        }
        *child = Some(start_server()?);
        Frames::connect(port)
    })
}

fn stop(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

pub(super) fn supervise(
    mut host: Option<Host>,
    commands: Receiver<Command>,
    on_event: impl Fn(Event),
) {
    let (inputs, rx) = mpsc::channel();
    let forward = inputs.clone();
    std::thread::spawn(move || {
        for cmd in commands {
            if forward.send(Input::Command(cmd)).is_err() {
                return;
            }
        }
        let _ = forward.send(Input::Closed);
    });
    let mut connection: u64 = 0;
    let mut kept = Kept::default();
    let mut child: Option<Child> = None;
    let mut attempt: u32 = 0;
    // What came before a connection was open and is not carried out yet, in its order.
    let mut early = VecDeque::new();
    loop {
        let far = host.as_ref().filter(|h| !h.this_phone());
        on_event(Event::Transport(
            if far.is_some() { "WS" } else { "TCP" }.into(),
        ));
        on_event(Event::Status(
            if attempt == 0 {
                crate::i18n::tr("接続中…")
            } else {
                crate::i18n::trf("再接続中 ({})…", &[&attempt])
            },
            Level::Info,
        ));
        connection += 1;
        let frames = match far {
            Some(host) => open_remote(host, connection, &inputs, &rx, &mut kept, &mut early),
            None => open_local(&mut child)
                .map_err(End::Lost)
                .inspect(|_| take_early(&rx, &mut kept, &mut early)),
        };
        let end = match frames {
            Ok(frames) => {
                on_event(Event::OwnServer(
                    far.is_none()
                        && (crate::platform::PHONE || child.is_some() && !own_ended(&mut child)),
                ));
                let mut session = Session {
                    frames,
                    remote: far.is_some(),
                    on_event: &on_event,
                    next_id: 0,
                    pending: HashMap::new(),
                    active: &mut kept.active,
                    cwd: &mut kept.cwd,
                    settings: &mut kept.settings,
                    ctx: Ctx {
                        titles: std::mem::take(&mut kept.titles),
                        ..Ctx::default()
                    },
                    told: None,
                    moved: None,
                    sub: None,
                    status_sub: None,
                    live: false,
                    own: None,
                    queue: Queue::default(),
                    retrying: None,
                    sent: &mut kept.sent,
                    held: false,
                    last_seq: None,
                    assistant_open: false,
                    pending_answer: None,
                    thinking: None,
                    think_count: 0,
                    calls: HashMap::new(),
                    gathers: HashMap::new(),
                    forms: HashMap::new(),
                    asked: HashMap::new(),
                    logins: Vec::new(),
                };
                let end = session.run(&inputs, &rx, connection, &mut early);
                session.abandon();
                kept.titles = std::mem::take(&mut session.ctx.titles);
                if session.live || session.sent.is_some() {
                    on_event(Event::TurnDone { interrupted: true });
                }
                attempt = 0;
                end
            }
            Err(end) => end,
        };
        // While nothing is connected, the screens that asked something wait for an answer and the
        // messages go back to the composer: first what came early, then what comes.
        let mut next = |wait: Option<Duration>| match early.pop_front() {
            Some(cmd) => Ok(Input::Command(cmd)),
            None => match wait {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            },
        };
        let end = match end {
            End::Lost(reason) => {
                attempt += 1;
                let delay = Duration::from_secs((1u64 << attempt.min(4)).min(10));
                on_event(Event::Status(
                    // "未接続" is its own text: events.rs tells a lost connection by it.
                    format!(
                        "{}: {}",
                        crate::i18n::tr("未接続"),
                        crate::i18n::trf("{} ({}秒後に再接続)", &[&reason, &delay.as_secs()])
                    ),
                    Level::Error,
                ));
                let deadline = Instant::now() + delay;
                loop {
                    match next(Some(Duration::from_millis(100))) {
                        Ok(Input::Command(cmd)) => {
                            if let Some(end) = idle(&mut kept, &on_event, cmd) {
                                break end;
                            }
                        }
                        Ok(Input::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                            break End::Quit
                        }
                        Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                    // A server this client started that has ended is started again at once the
                    // first time; one that keeps ending waits as any lost connection does.
                    if Instant::now() >= deadline
                        || (far.is_none() && attempt == 1 && own_ended(&mut child))
                    {
                        break End::Again;
                    }
                }
            }
            End::Refused(reason) => {
                on_event(Event::Status(
                    format!("{}: {reason}", crate::i18n::tr("未接続")),
                    Level::Error,
                ));
                on_event(Event::HostRefused(reason));
                loop {
                    match next(None) {
                        Ok(Input::Command(cmd)) => {
                            if let Some(end) = idle(&mut kept, &on_event, cmd) {
                                break end;
                            }
                        }
                        Ok(Input::Closed) | Err(_) => break End::Quit,
                        Ok(_) => {}
                    }
                }
            }
            end => end,
        };
        match end {
            End::Quit => break,
            End::Switch(to) => {
                host = to;
                attempt = 0;
                let mut unsent = Vec::new();
                for cmd in early.drain(..) {
                    match cmd {
                        Command::Prompt(text) => unsent.push((text, Vec::new())),
                        Command::PromptWith(text, items) => unsent.push((text, items)),
                        cmd => {
                            idle(&mut kept, &on_event, cmd);
                        }
                    }
                }
                let sent = std::mem::take(&mut kept).sent;
                on_event(Event::HostChanged);
                if let Some(sent) = sent {
                    let why = match sent.request {
                        Some(_) => MAYBE_SENT,
                        None => NOT_SENT,
                    };
                    on_event(sent.give_back(crate::i18n::tr(why)));
                }
                for (text, items) in unsent {
                    let why = crate::i18n::tr("未接続のため送信できません");
                    on_event(Event::Unsent { text, items, why });
                }
            }
            End::Restart => {
                #[cfg(target_os = "android")]
                if let Err(e) = crate::platform::server("restart") {
                    on_event(Event::Status(e, Level::Error));
                }
                stop(&mut child);
                attempt = 0;
            }
            End::Again | End::Lost(_) | End::Refused(_) => {}
        }
    }
    stop(&mut child);
}

/// What an error of the server says, in the screen's language when the person has to choose
/// another model.
fn error_text(error: &Value) -> Option<String> {
    let message = error.get("message").and_then(Value::as_str)?;
    Some(match error.get("code").and_then(Value::as_str) {
        Some("model_disabled") => {
            crate::i18n::tr("このモデルは無効になっています。別のモデルを選択してください")
        }
        Some("combo_unknown") => {
            crate::i18n::tr("このコンボは存在しません。別のモデルを選択してください")
        }
        Some("combo_unavailable") => crate::i18n::trf(
            "このコンボには使用できるモデルがありません: {}",
            &[&message],
        ),
        _ => message.to_string(),
    })
}

/// The note for a combo whose model could not answer: which one goes on, and why.
fn moved_note(moved: &Value) -> Option<(String, String)> {
    let target = |side: &str| {
        let provider = gui_provider(moved[side]["provider"].as_str()?);
        let name = crate::settings_page::provider_name(&provider);
        Some(format!("{name} / {}", moved[side]["model"].as_str()?))
    };
    Some((
        crate::i18n::trf(
            "{} が応答できないため、{} に切り替えました",
            &[&target("from")?, &target("to")?],
        ),
        moved["error"].as_str().unwrap_or("").to_string(),
    ))
}

/// The row of a turn the model refused and another answers, and whether the thread keeps its
/// model. None when no model is left: the turn fails, and its error says so.
fn refused_note(refused: &Value) -> Option<(String, String)> {
    let by = refused.get("by").and_then(Value::as_str)?;
    let answered_by = refused.get("answered_by").and_then(Value::as_str)?;
    let stays = refused.get("stays").and_then(Value::as_bool) == Some(true);
    Some((
        crate::i18n::trf("{} が拒否したため、{} が回答しました", &[&by, &answered_by]),
        match stays {
            true => crate::i18n::trf("この会話は今後 {} が回答します", &[&answered_by]),
            false => crate::i18n::tr("この会話のモデルは変わりません"),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_question_about_secrets_names_the_files_and_shows_the_command() {
        let note = "秘密の情報が入ったファイルです。許可すると、内容がモデルに送信されます。";
        let mut q = json!({ "tool": "read", "arguments": "{\"path\":\".env\"}",
            "reason": "it reads a file that holds secrets (.env), and what is in it is sent to the model" });
        let title = ".env の読み取りを許可しますか？".to_string();
        assert_eq!(secret_question(&q), Some((title.clone(), note.into())));
        q["tool"] = json!("shell");
        q["arguments"] = json!("{\"command\":\"cat .env\"}");
        let detail = format!("cat .env\n\n{note}");
        assert_eq!(secret_question(&q), Some((title, detail)));
        q["reason"] = json!("it writes outside the project");
        assert_eq!(secret_question(&q), None);
    }

    #[test]
    fn a_question_does_not_repeat_its_title_and_says_why_in_the_screens_language() {
        let deletes = "it deletes or discards files or history, which cannot be undone";
        let said = "ファイルや履歴を削除または破棄します。元に戻せません。";
        let text = |args: Value| approval_text("shell", &args.to_string(), deletes);
        assert_eq!(text(json!({"command": "rm a"})), said);
        let long = "rm ".repeat(60);
        assert!(text(json!({ "command": long })).contains(long.trim_end()));
        let more = text(json!({"command": "rm a", "wait_seconds": 5}));
        assert_eq!(more, format!("{{\n  \"wait_seconds\": 5\n}}\n\n{said}"));
        assert_eq!(
            reason_text("it writes outside the project folder (../a)"),
            "プロジェクトの外に書き込みます: ../a"
        );
        assert_eq!(reason_text("something new"), "something new");
    }

    #[test]
    fn the_history_names_the_files_of_a_message_without_their_text() {
        let parts = json!([
            "look\nhere",
            "The person attached a.txt:\n1: x",
            "The person mentioned the folder src. Its entries (1):\nmain.rs",
            "The person attached an image. Image shot.png: 1×1 pixels; shown at 1×1."
        ]);
        assert_eq!(
            person_text(Some(&parts)),
            "look\nhere\n添付: a.txt\n添付: src\n添付: shot.png"
        );
    }

    #[test]
    fn a_file_outside_the_project_goes_with_its_contents() {
        let dir = std::env::temp_dir().join(format!("inocode-attach-{}", std::process::id()));
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let item = |path: std::path::PathBuf| {
            std::fs::write(&path, "x").unwrap();
            json!({"type": "mention", "path": path, "local": true})
        };
        let items = [item(project.join("in.txt")), item(dir.join("out.txt"))];
        let (sent, kept) = with_contents(&items, project.to_str()).unwrap();
        assert_eq!(sent, [json!({"name": "out.txt", "data": "eA=="})]);
        assert_eq!(kept, items[..1]);
        // Another machine reads neither.
        assert_eq!(with_contents(&items, None).unwrap().0.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_history_tells_what_each_turn_edited_under_it() {
        let message = |seq: i64, body: Value| json!({"seq": seq, "message": {"body": body}});
        let person = |text: &str| json!({"role": "user", "from": "person", "parts": [text]});
        let answer =
            |text: &str| json!({"role": "assistant", "parts": [{"type": "text", "text": text}]});
        let rows = history(&json!({
            "messages": [message(1, person("a")), message(2, answer("b")),
                         message(3, person("c")), message(4, answer("d"))],
            "diffs": [{"seq": 1, "until": 2,
                       "files": [{"path": "x.rs", "added": 2, "removed": 1}]}],
        }));
        let texts: Vec<&str> = rows.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["a", "b", "1 件のファイルを編集しました", "c", "d"]);
        assert_eq!(rows[2].detail, "x.rs (+2 -1)");
    }

    #[test]
    fn a_refused_turn_tells_who_answered_and_whether_the_thread_moved() {
        let note = |refused: Value| refused_note(&refused);
        assert_eq!(
            note(json!({"by": "a", "answered_by": "b", "stays": false})),
            Some((
                "a が拒否したため、b が回答しました".into(),
                "この会話のモデルは変わりません".into()
            ))
        );
        assert_eq!(
            note(json!({"by": "a", "answered_by": "b", "stays": true})).map(|(_, detail)| detail),
            Some("この会話は今後 b が回答します".into())
        );
        assert_eq!(
            note(json!({"by": "a", "answered_by": null, "stays": false})),
            None
        );
    }

    #[test]
    fn a_moved_turn_names_both_models_with_their_providers() {
        assert_eq!(
            moved_note(&json!({
                "combo": "c", "error": "HTTP 503",
                "from": {"provider": "gpt-oauth", "model": "m"},
                "to": {"provider": "deepai", "model": "m"},
            })),
            Some((
                "OpenAI / m が応答できないため、DeepAI / m に切り替えました".into(),
                "HTTP 503".into()
            ))
        );
        assert_eq!(moved_note(&json!({"combo": "c"})), None);
    }

    #[test]
    fn an_imported_call_written_as_text_is_shown_as_a_tool_row() {
        let read = json!({"messages": [
            {"seq": 1, "message": {"body": {"role": "assistant", "parts": [
                {"type": "text", "text": "(Called mcp__ghidra__list_instances with {})"},
                {"type": "text", "text": "(Called apply_patch with *** Begin Patch)"},
                {"type": "text", "text": "(The result of mcp__ghidra__list_instances: {\"count\": 0})"},
                {"type": "text", "text": "(The failed of apply_patch: rejected)"},
                {"type": "text", "text": "接続できています。"}]}}}
        ]});
        let rows = history(&read);
        let shown: Vec<(&str, &str)> = rows
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "tool",
                    tool_line("mcp__ghidra__list_instances", "{}", Some(false)).as_str()
                ),
                (
                    "tool",
                    tool_line("apply_patch", "*** Begin Patch", Some(true)).as_str()
                ),
                ("assistant", "接続できています。"),
            ]
        );
        assert!(rows[0].detail.ends_with("{\"count\": 0}"));
        assert_eq!(imported_call("(Called x)"), None);
        assert_eq!(imported_call("(Called two words with {})"), None);
    }

    #[test]
    fn a_thread_read_becomes_chat_rows() {
        let read = json!({"messages": [
            {"seq": 1, "message": {"body": {"role": "user", "from": "person", "parts": ["hello を出して"]}}},
            {"seq": 2, "message": {"body": {"role": "assistant", "parts": [
                {"type": "text", "text": "実行します。"},
                {"type": "tool_call", "call_id": "c1", "name": "shell", "arguments": "{\"command\": \"echo hello\"}"}]}}},
            {"seq": 3, "message": {"body": {"role": "tool_result", "call_id": "c1", "name": "shell", "content": "hello", "is_error": false}}},
            {"seq": 4, "message": {"body": {"role": "user", "from": "harness", "parts": ["<inocode-state>"]}}},
            {"seq": 5, "message": {"body": {"role": "assistant", "parts": [
                {"type": "reasoning", "text": "考え中"}, {"type": "text", "text": "終わりました。"}]}}}
        ]});
        let rows = history(&read);
        let shown: Vec<(&str, &str)> = rows
            .iter()
            .map(|m| (m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("user", "hello を出して"),
                ("assistant", "実行します。"),
                ("tool", "実行: echo hello — 完了"),
                ("tool", "思考しました"),
                ("assistant", "終わりました。"),
            ]
        );
        assert!(rows[2].detail.ends_with("hello"));
    }

    #[test]
    fn files_gone_in_a_turn_are_a_row_under_it() {
        let read = json!({
            "messages": [
                {"seq": 1, "message": {"body": {"role": "user", "from": "person", "parts": ["a"]}}},
                {"seq": 2, "message": {"body": {"role": "assistant", "parts": [{"type": "text", "text": "b"}]}}},
                {"seq": 3, "message": {"body": {"role": "user", "from": "person", "parts": ["c"]}}}
            ],
            "gone": [
                {"seq": 1, "until": 2, "count": 3, "bytes": 1572864, "files": [{"path": "x.png"}, {"path": "y.png"}]},
                {"seq": 3, "until": null, "count": 1, "bytes": 0, "files": [{"path": "z.png"}]}
            ]
        });
        let rows = history(&read);
        let ids: Vec<&str> = rows
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(ids, ["gone-1", "gone-3"]);
        assert_eq!((rows[2].id.as_str(), rows.len()), ("gone-1", 5));
        assert!(rows[2].text.contains("1.5 MB"), "{}", rows[2].text);
        assert!(rows[2].detail.starts_with("x.png\ny.png\n"));
    }

    #[test]
    fn threads_and_models_are_given_in_the_shape_the_screens_read() {
        let list = json!({"threads": [{"thread_id": 3, "project": "D:\\w", "title": "改名", "created": 5000, "last_activity": 9000, "status": "running"}]});
        let mut ctx = Ctx::default();
        let shaped = convert(Conv::Threads, vec![list.clone()], &mut ctx).unwrap();
        let threads = parse_threads(&shaped);
        assert_eq!(threads[0].id, "3");
        assert_eq!(threads[0].title, "改名");
        assert_eq!(threads[0].cwd, "D:\\w");
        assert_eq!(threads[0].status, 1);
        assert_eq!(
            convert(Conv::Projects, vec![list], &mut ctx).unwrap()["data"][0]["roots"][0]["path"],
            "D:\\w"
        );
        let models = json!({"models": [{"id": "glm", "display_name": null, "reasoning_levels": ["low", "high"], "default_reasoning": null}]});
        ctx.default_model = Some(("deepai".into(), "glm".into()));
        let parsed = parse_models(&convert(Conv::Models, vec![models], &mut ctx).unwrap());
        assert_eq!(parsed[0].id, "glm");
        assert_eq!(parsed[0].efforts, ["low", "high"]);
        assert!(parsed[0].is_default);
    }

    #[test]
    fn a_reused_empty_thread_is_told_as_new_and_an_opened_one_is_not() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let titles = RefCell::new(Vec::new());
        let taken_back = std::cell::Cell::new(0);
        let on_event = |e: Event| match e {
            Event::ThreadActive { title, .. } => titles.borrow_mut().push(title),
            Event::AnswerTakenBack => taken_back.set(taken_back.get() + 1),
            _ => {}
        };
        let (mut active, mut cwd, mut settings) = (None, None, Settings::default());
        let mut sent = None;
        let mut session = Session {
            frames: Frames::connect(listener.local_addr().unwrap().port()).unwrap(),
            remote: false,
            on_event: &on_event,
            next_id: 0,
            pending: HashMap::new(),
            active: &mut active,
            cwd: &mut cwd,
            settings: &mut settings,
            ctx: Ctx::default(),
            told: None,
            moved: None,
            sub: None,
            status_sub: None,
            live: false,
            own: None,
            queue: Queue::default(),
            retrying: None,
            sent: &mut sent,
            held: false,
            last_seq: None,
            assistant_open: false,
            pending_answer: None,
            thinking: None,
            think_count: 0,
            calls: HashMap::new(),
            gathers: HashMap::new(),
            forms: HashMap::new(),
            asked: HashMap::new(),
            logins: Vec::new(),
        };
        let answer_read = |session: &mut Session<_>| {
            let read = session
                .pending
                .iter()
                .find(|(_, p)| matches!(p, Pending::ThreadRead(..)))
                .map(|(id, _)| *id)
                .unwrap();
            let kind = session.pending.remove(&read).unwrap();
            session.response(kind, Ok(json!({"messages": []}))).unwrap();
        };
        let list = json!({"threads": [{"thread_id": 3, "project": "D:\\w", "messages": 0}]});
        session
            .response(Pending::FindEmpty("D:\\w".into()), Ok(list))
            .unwrap();
        answer_read(&mut session);
        session.open(3).unwrap();
        answer_read(&mut session);
        // A new title is not another thread: that would end the running turn on the screen.
        session
            .thread_event(3, "thread_renamed", &json!({"title": "x"}))
            .unwrap();
        assert_eq!(*titles.borrow(), ["", "(無題)"]);

        // An answer redone from here leaves the screen's messages; another rewind reads them again.
        let reads = |session: &Session<_>| {
            let pending = session.pending.values();
            pending
                .filter(|p| matches!(p, Pending::ThreadRead(..)))
                .count()
        };
        session.slash(3, "/retry two/m".into()).unwrap();
        session
            .thread_event(3, "rewound", &json!({"from": 1}))
            .unwrap();
        assert_eq!((taken_back.get(), reads(&session)), (1, 0));
        session
            .thread_event(3, "rewound", &json!({"from": 1}))
            .unwrap();
        assert_eq!((taken_back.get(), reads(&session)), (1, 1));
        // One redone from another window.
        session.live = true;
        session
            .thread_event(3, "rewound", &json!({"from": 1}))
            .unwrap();
        assert_eq!((taken_back.get(), reads(&session)), (2, 1));
    }

    #[test]
    fn a_queued_message_that_cannot_be_sent_is_told_in_the_chat() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let notes = RefCell::new(Vec::new());
        let sent = RefCell::new(Vec::new());
        let on_event = |e: Event| match e {
            Event::Note { text, detail, .. } => notes.borrow_mut().push((text, detail)),
            Event::Notify { method, params } if method == "thread/queue/sent" => {
                sent.borrow_mut().push(params["text"].clone())
            }
            _ => {}
        };
        let mut kept = Kept::default();
        let mut session = Session {
            frames: Frames::connect(listener.local_addr().unwrap().port()).unwrap(),
            remote: false,
            on_event: &on_event,
            next_id: 0,
            pending: HashMap::new(),
            active: &mut kept.active,
            cwd: &mut kept.cwd,
            settings: &mut kept.settings,
            ctx: Ctx::default(),
            told: None,
            moved: None,
            sub: Some((5, 3)),
            status_sub: None,
            live: false,
            own: None,
            queue: Queue::default(),
            retrying: None,
            sent: &mut kept.sent,
            held: false,
            last_seq: None,
            assistant_open: false,
            pending_answer: None,
            thinking: None,
            think_count: 0,
            calls: HashMap::new(),
            gathers: HashMap::new(),
            forms: HashMap::new(),
            asked: HashMap::new(),
            logins: Vec::new(),
        };
        let status = |status: &str| json!({"id": 5, "event": "status", "status": status});
        let queue = |queued: Value| json!({"id": 5, "event": "queue", "queue": queued});
        for event in [
            status("idle"),
            queue(json!([{"queue_id": 1, "prompt": "first"}])),
            json!({"id": 5, "event": "queue_failed",
                "error": {"code": "invalid_params", "message": "cannot read a.txt"}}),
        ] {
            session.handle(event).unwrap();
        }
        assert!(sent.borrow().is_empty());
        // Sent later; the one behind it is then removed by the person while the turn runs.
        for event in [
            queue(json!([{"queue_id": 1, "prompt": "first"}, {"queue_id": 2, "prompt": "second"}])),
            status("running"),
            queue(json!([{"queue_id": 2, "prompt": "second"}])),
            json!({"id": 5, "event": "turn_started"}),
            queue(json!([])),
        ] {
            session.handle(event).unwrap();
        }
        assert_eq!(*sent.borrow(), ["first"]);
        let notes = notes.borrow();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].0.contains("cannot read a.txt"), "{notes:?}");
        assert_eq!(notes[0].1, "cannot read a.txt");
    }

    #[test]
    fn commands_that_came_early_stay_when_the_connection_does_not_start() {
        let (to, rx) = mpsc::channel();
        let settings = |model: &str| {
            Command::SetSettings(Box::new(Settings {
                model: Some(model.into()),
                ..Settings::default()
            }))
        };
        for cmd in [
            settings("a"),
            Command::Prompt("hello".into()),
            Command::SwitchHost(None),
            settings("b"),
            Command::Quit,
        ] {
            to.send(Input::Command(cmd)).unwrap();
        }
        let (mut kept, mut early) = (Kept::default(), VecDeque::new());
        take_early(&rx, &mut kept, &mut early);
        take_early(&rx, &mut kept, &mut early);
        assert_eq!(kept.settings.model.as_deref(), Some("a"));
        let is_early = |early: &VecDeque<Command>| {
            matches!(
                early.iter().collect::<Vec<_>>()[..],
                [Command::Prompt(_), Command::SwitchHost(None)]
            )
        };
        assert!(is_early(&early));
        // The next connection's settings and the end of the client wait their turn.
        assert_eq!(rx.try_iter().count(), 2);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let frames = Frames::connect(listener.local_addr().unwrap().port()).unwrap();
        frames.close();
        let on_event = |_: Event| {};
        let mut session = Session {
            frames,
            remote: true,
            on_event: &on_event,
            next_id: 0,
            pending: HashMap::new(),
            active: &mut kept.active,
            cwd: &mut kept.cwd,
            settings: &mut kept.settings,
            ctx: Ctx::default(),
            told: None,
            moved: None,
            sub: None,
            status_sub: None,
            live: false,
            own: None,
            queue: Queue::default(),
            retrying: None,
            sent: &mut kept.sent,
            held: false,
            last_seq: None,
            assistant_open: false,
            pending_answer: None,
            thinking: None,
            think_count: 0,
            calls: HashMap::new(),
            gathers: HashMap::new(),
            forms: HashMap::new(),
            asked: HashMap::new(),
            logins: Vec::new(),
        };
        assert!(matches!(session.run(&to, &rx, 1, &mut early), End::Lost(_)));
        assert!(is_early(&early));
    }

    #[test]
    fn a_message_is_only_missing_when_the_page_reaches_back_to_it() {
        let sent = |after| Sent {
            thread: Some(1),
            text: "hello".into(),
            items: Vec::new(),
            request: Some(1),
            wire: "hello".into(),
            after,
        };
        let page = |first: i64| json!({ "messages": [{ "seq": first }] });
        assert!(sent(Some(4)).covered_by(&page(5)));
        assert!(sent(Some(4)).covered_by(&page(1)));
        assert!(!sent(Some(4)).covered_by(&page(6)));
        assert!(sent(Some(0)).covered_by(&json!({ "messages": [] })));
        assert!(!sent(None).covered_by(&page(1)));
    }

    #[test]
    fn frames_are_sent_with_the_sixteen_byte_header() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut frames = Frames::connect(port).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        frames.send(7, &json!({"id": 7})).unwrap();
        let mut header = [0u8; 16];
        peer.read_exact(&mut header).unwrap();
        assert_eq!(u32::from_be_bytes(header[..4].try_into().unwrap()), 8 + 12);
        assert_eq!(header[4..8], [1, 0, 0, 0]);
        assert_eq!(u64::from_be_bytes(header[8..].try_into().unwrap()), 7);
        // Two frames in one read, the second split across reads.
        let a = br#"{"id":1}"#;
        let b = br#"{"id":2,"event":"started"}"#;
        let frame = |p: &[u8]| {
            let mut f = ((p.len() + 12) as u32).to_be_bytes().to_vec();
            f.extend_from_slice(&[1, 0, 0, 0]);
            f.extend_from_slice(&1u64.to_be_bytes());
            f.extend_from_slice(p);
            f
        };
        let mut bytes = frame(a);
        let second = frame(b);
        bytes.extend_from_slice(&second[..10]);
        peer.write_all(&bytes).unwrap();
        let mut got = Vec::new();
        for _ in 0..50 {
            got.extend(frames.poll().unwrap());
            if !got.is_empty() {
                break;
            }
        }
        peer.write_all(&second[10..]).unwrap();
        for _ in 0..50 {
            got.extend(frames.poll().unwrap());
            if got.len() == 2 {
                break;
            }
        }
        assert_eq!(
            got,
            [json!({"id": 1}), json!({"id": 2, "event": "started"})]
        );
    }
}
