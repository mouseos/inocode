//! `run`: one instruction, run to its end without a person to ask
//! (docs/evidence/run-command.md). It talks to the server over the
//! protocol: the one that runs on this database, or, when none does, one
//! started in this process on a loopback port of its own.

use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};

use super::connection::{self, Connection};
use super::invalid;

const USAGE: &str = "usage: inocode-server run [--json] [--mode ask|on-request|auto|full] \
                     [--thread N] [--project <folder>] [--host <host>[:port]] [instruction]\n\
                     --host works with the server of another machine: its password is read from \
                     INOCODE_REMOTE_PASSWORD, or asked for at the terminal, and --project is a \
                     folder of that machine";

const MODES: [&str; 4] = ["ask", "on-request", "auto", "full"];

/// What `run` was asked for.
#[derive(Debug, Default, PartialEq)]
struct Request {
    help: bool,
    json: bool,
    mode: Option<String>,
    thread: Option<i64>,
    project: Option<PathBuf>,
    /// Another machine whose server runs the instruction.
    host: Option<String>,
    prompt: String,
}

fn parse(words: Vec<String>) -> io::Result<Request> {
    let mut request = Request::default();
    let mut prompt = Vec::new();
    let mut words = words.into_iter();
    while let Some(word) = words.next() {
        let mut value = |flag: &str| {
            words
                .next()
                .ok_or_else(|| invalid(format!("{flag} needs a value; {USAGE}")))
        };
        match word.as_str() {
            "--help" | "-h" => request.help = true,
            "--json" => request.json = true,
            "--mode" => {
                let mode = value("--mode")?;
                if !MODES.contains(&mode.as_str()) {
                    return Err(invalid(format!(
                        "--mode must be one of {}",
                        MODES.join(", ")
                    )));
                }
                request.mode = Some(mode);
            }
            "--thread" => {
                request.thread = Some(
                    value("--thread")?
                        .parse()
                        .map_err(|_| invalid("--thread needs a thread number"))?,
                );
            }
            "--host" => request.host = Some(value("--host")?),
            "--project" => request.project = Some(PathBuf::from(value("--project")?)),
            _ => prompt.push(word),
        }
    }
    request.prompt = prompt.join(" ");
    Ok(request)
}

/// Sends `request` on `stream` and returns the first frame of that stream.
async fn call(connection: &mut Connection, stream: u64, request: Value) -> io::Result<Value> {
    connection.send(stream, &request).await?;
    loop {
        let (from, answer) = connection.receive().await?;
        if from == stream {
            return Ok(answer);
        }
    }
}

fn result(answer: Value, what: &str) -> io::Result<Value> {
    match answer.get("error") {
        Some(error) if !error.is_null() => Err(io::Error::other(format!(
            "{what}: {}",
            error["message"].as_str().unwrap_or("failed")
        ))),
        _ => Ok(answer["result"].clone()),
    }
}

async fn connect(port: u16, token: &str) -> io::Result<Connection> {
    let stream = TcpStream::connect(("127.0.0.1", port)).await?;
    let mut connection = Connection::local(stream)?;
    let answer = call(
        &mut connection,
        0,
        json!({"id": 0, "method": "auth", "params": {"token": token}}),
    )
    .await?;
    let answer = result(answer, "the server refused the token")?;
    if answer["authenticated"] != true {
        return Err(io::Error::other("the server refused the token"));
    }
    Ok(connection)
}

pub(super) async fn run(
    words: Vec<String>,
    port: u16,
    sandbox_flag: Option<bool>,
) -> io::Result<()> {
    let mut request = parse(words)?;
    if request.help {
        println!("{USAGE}");
        return Ok(());
    }
    if request.prompt.trim().is_empty() {
        io::stdin().read_to_string(&mut request.prompt)?;
    }
    if request.prompt.trim().is_empty() {
        return Err(invalid(format!("no instruction; {USAGE}")));
    }
    let Server {
        mut connection,
        here: _here,
    } = match &request.host {
        Some(host) => Server {
            connection: Connection::remote(host, &connection::password(host)?).await?,
            here: None,
        },
        None => server(port, sandbox_flag).await?,
    };
    let thread = match request.thread {
        Some(thread) => thread,
        None => {
            let project = match (request.project.take(), &request.host) {
                (Some(project), Some(_)) => project,
                (None, Some(host)) => latest_project(&mut connection).await?.ok_or_else(|| {
                    invalid(format!(
                        "--project で {host} の作業フォルダーを指定してください"
                    ))
                })?,
                (project, None) => {
                    let project = match project {
                        Some(project) => project,
                        None => std::env::current_dir()?,
                    };
                    plain_path(std::fs::canonicalize(&project).map_err(|error| {
                        io::Error::other(format!(
                            "the project folder {}: {error}",
                            project.display()
                        ))
                    })?)
                }
            };
            let project = project.to_string_lossy();
            // Most commands leave their thread without a message: they share one.
            let empty = match request.prompt.starts_with('/') {
                true => empty_thread(&mut connection, &project).await?,
                false => None,
            };
            match empty {
                Some(thread) => thread,
                None => {
                    let start = json!({"id": 1, "method": "thread/start",
                                       "params": {"project": project}});
                    let answer = call(&mut connection, 1, start).await?;
                    result(answer, "thread/start")?["thread_id"]
                        .as_i64()
                        .ok_or_else(|| io::Error::other("thread/start gave no thread"))?
                }
            }
        }
    };
    let host = request.host.as_deref();
    let before = waiting_plugins(&mut connection).await;
    tell_waiting(&before, &[], host);
    let mut told = needing_sign_in(&mut connection).await;
    tell_sign_in(&told, &[], host);
    let mut ended = match (turn(&mut connection, thread, &request).await, host) {
        // The turn goes on without this client; sending the instruction again could run it twice.
        (Err(error), Some(host)) => {
            return Err(io::Error::other(format!(
                "{error}。指示の結果は確認できていません。{host} で続いている可能性があります\
                 （スレッド {thread}）"
            )))
        }
        (ended, _) => ended?,
    };
    if let Ended::Stopped(why) = &ended {
        // The sign-in of another machine is done there.
        if host.is_none() && is_sign_in_error(why) {
            let needing = needing_sign_in(&mut connection).await;
            let account = needing
                .iter()
                .find(|account| why.contains(account["kind"].as_str().unwrap_or("-")))
                .or(needing.first())
                .cloned();
            let target = account
                .as_ref()
                .and_then(|account| login_target(account["kind"].as_str().unwrap_or_default()));
            let person = !request.json && io::stdin().is_terminal() && io::stderr().is_terminal();
            if let (Some(account), Some(target), true) = (&account, target, person) {
                eprintln!("{}", sign_in_notice(account));
                eprintln!("再サインインします。完了したら同じ指示を再送信します。");
                super::login_command(Some(target), None).await?;
                told.retain(|told| told["id"] != account["id"] || told["kind"] != account["kind"]);
                ended = turn(&mut connection, thread, &request).await?;
            }
        }
    }
    // Servers that started during the turn may have found changed tools.
    tell_waiting(&waiting_plugins(&mut connection).await, &before, host);
    // A refresh refused during the turn marks its account.
    tell_sign_in(&needing_sign_in(&mut connection).await, &told, host);
    match ended {
        Ended::Completed => Ok(()),
        Ended::Stopped(why) => Err(io::Error::other(why)),
    }
}

/// A thread of `project` that has no message yet.
async fn empty_thread(connection: &mut Connection, project: &str) -> io::Result<Option<i64>> {
    const LIST: u64 = 6;
    let list = json!({"id": LIST, "method": "thread/list", "params": {}});
    let list = result(call(connection, LIST, list).await?, "thread/list")?;
    Ok(list["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|thread| thread["messages"] == 0 && thread["project"] == project)
        .and_then(|thread| thread["thread_id"].as_i64()))
}

/// The folder of the latest thread, for a machine whose folders are not here to be in.
async fn latest_project(connection: &mut Connection) -> io::Result<Option<PathBuf>> {
    let answer = call(
        connection,
        5,
        json!({"id": 5, "method": "thread/list", "params": {}}),
    )
    .await?;
    let list = result(answer, "thread/list")?;
    Ok(list["threads"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|thread| thread["project"].as_str())
        .find(|project| !project.is_empty())
        .map(PathBuf::from))
}

/// The plugins whose changed tools wait for the person to approve them
/// again; none when the server cannot say.
async fn waiting_plugins(connection: &mut Connection) -> Vec<Value> {
    const WAITING: u64 = 3;
    let request = json!({"id": WAITING, "method": "plugins/waiting", "params": {}});
    call(connection, WAITING, request)
        .await
        .and_then(|answer| result(answer, "plugins/waiting"))
        .ok()
        .and_then(|result| result["plugins"].as_array().cloned())
        .unwrap_or_default()
}

/// Tells the person, on stderr, of the waiting plugins not in `told`.
fn tell_waiting(waiting: &[Value], told: &[Value], host: Option<&str>) {
    for plugin in waiting.iter().filter(|plugin| !told.contains(plugin)) {
        eprintln!("{}", at(host, waiting_notice(plugin)));
    }
}

/// A notice whose command is for this machine, or for `host`.
fn at(host: Option<&str>, notice: String) -> String {
    match host {
        Some(host) => format!("{host}: {notice}"),
        None => notice,
    }
}

fn waiting_notice(plugin: &Value) -> String {
    let id = plugin["plugin"].as_str().unwrap_or_default();
    let parts: Vec<String> = [("added", "追加"), ("removed", "削除"), ("changed", "変更")]
        .iter()
        .filter_map(|(key, label)| {
            let names: Vec<&str> = plugin[*key]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            (!names.is_empty()).then(|| format!("{label}: {}", names.join(", ")))
        })
        .collect();
    format!(
        "{id} のツールが変更されました（{}）。承認するまで使用しません。承認するには: \
         inocode-server run \"/plugins approve {id}\"",
        parts.join("、")
    )
}

/// The accounts that need a new sign-in; none when the server cannot say.
async fn needing_sign_in(connection: &mut Connection) -> Vec<Value> {
    const ACCOUNTS: u64 = 4;
    let request = json!({"id": ACCOUNTS, "method": "accounts/list", "params": {}});
    call(connection, ACCOUNTS, request)
        .await
        .and_then(|answer| result(answer, "accounts/list"))
        .ok()
        .and_then(|result| result["accounts"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|account| account["needs_reauth"] == true)
        .collect()
}

/// Tells the person, on stderr, of the accounts in `needing` not in `told`.
fn tell_sign_in(needing: &[Value], told: &[Value], host: Option<&str>) {
    for account in needing.iter().filter(|account| !told.contains(account)) {
        eprintln!("{}", at(host, sign_in_notice(account)));
    }
}

fn sign_in_notice(account: &Value) -> String {
    let kind = account["kind"].as_str().unwrap_or_default();
    let name = ["alias", "email", "id"]
        .iter()
        .filter_map(|key| account[*key].as_str())
        .find(|name| !name.is_empty())
        .unwrap_or_default();
    match login_target(kind) {
        Some(target) => format!(
            "{kind} のアカウント {name} のサインインの有効期限が切れました。再サインインするには: \
             inocode-server login {target}"
        ),
        None => format!("{kind} のアカウント {name} のサインインの有効期限が切れました。"),
    }
}

/// The `login` target that signs the accounts of `kind` in.
fn login_target(kind: &str) -> Option<&'static str> {
    match kind {
        "claude-oauth" => Some("claude"),
        "gpt-oauth" => Some("gpt"),
        "deepai" => Some("deepai"),
        "muse-code" => Some("muse-code"),
        _ => None,
    }
}

/// Whether a turn stopped because a sign-in ran out or was refused.
fn is_sign_in_error(why: &str) -> bool {
    why.contains("needs a new sign-in") || why.contains("HTTP 401")
}

/// A connection to the server of this database, and, when none ran, the
/// one started in this process for it (it stops when this is dropped).
pub(super) struct Server {
    pub(super) connection: Connection,
    here: Option<(std::fs::File, tokio::sync::oneshot::Sender<()>)>,
}

/// Connects to the server that runs on this database, or starts one in this
/// process when none does.
pub(super) async fn server(port: u16, sandbox_flag: Option<bool>) -> io::Result<Server> {
    let folder = super::home_folder()?;
    std::fs::create_dir_all(&folder)?;
    let lock = super::try_lock_database(&folder.join("inocode.db.lock"))?;
    let (port, token, here) = match lock {
        // Another process serves this database: ask it.
        None => {
            let token =
                std::fs::read_to_string(folder.join(super::TOKEN_FILE)).map_err(|error| {
                    io::Error::other(format!("the running server's token: {error}"))
                })?;
            (port, token.trim().to_string(), None)
        }
        Some(lock) => {
            let (port, token, stop) = serve_here(&folder, sandbox_flag).await?;
            (port, token, Some((lock, stop)))
        }
    };
    let connection = connect(port, &token).await?;
    Ok(Server { connection, here })
}

/// `method` with `params` on `server`, as a request of its own.
pub(super) async fn ask(
    server: &mut Server,
    id: u64,
    method: &str,
    params: Value,
) -> io::Result<Value> {
    let answer = call(
        &mut server.connection,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await?;
    result(answer, method)
}

/// Starts the server in this process on a loopback port of its own, with a
/// token only this process knows, as `serve` would start it. Dropping the
/// returned sender stops it.
async fn serve_here(
    folder: &std::path::Path,
    sandbox_flag: Option<bool>,
) -> io::Result<(u16, String, tokio::sync::oneshot::Sender<()>)> {
    super::prepare_settings().await?;
    let core = super::open_core()
        .await
        .map_err(|error| io::Error::other(format!("the thread database: {error}")))?;
    if let Some(store) = core.thread_store() {
        store
            .expire_elicitations()
            .await
            .map_err(|error| io::Error::other(error.message))?;
    }
    if let Err(error) = inocode_core::sandbox::hide(folder) {
        eprintln!(
            "sandbox: {} stays readable by commands: {error}",
            folder.display()
        );
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let token = super::new_token()?;
    let core = Arc::new(core.with_started(inocode_core::Started {
        port: Some(port),
        sandbox_flag,
        remote_port: None,
        remote_password_hash: None,
    }));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(inocode_server::run(listener, core, token.clone(), async {
        let _ = stopped.await;
    }));
    Ok((port, token, stop))
}

enum Ended {
    Completed,
    Stopped(String),
}

/// `path` without the `\\?\` prefix Windows' canonicalize puts before it, so the project has
/// the name the GUI and the shells use for it (a shell started there shows the prefix too).
fn plain_path(path: std::path::PathBuf) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => std::path::PathBuf::from(rest),
        _ => path,
    }
}

/// Runs the turn, declining every question put to the person, and writes
/// its answer, or with `--json` its events, to standard output.
/// The request that runs the instruction: a slash command (`/notes`) as
/// `command/run`, which answers at once or starts a turn, else `turn/start`.
fn first_request(id: u64, thread: i64, request: &Request) -> Value {
    let text = request.prompt.trim();
    if text.starts_with('/') {
        return json!({"id": id, "method": "command/run",
                      "params": {"thread_id": thread, "text": text}});
    }
    let mut params = json!({"thread_id": thread, "prompt": request.prompt});
    if let Some(mode) = &request.mode {
        params["mode"] = json!(mode);
    }
    json!({"id": id, "method": "turn/start", "params": params})
}

async fn turn(connection: &mut Connection, thread: i64, request: &Request) -> io::Result<Ended> {
    const TURN: u64 = 2;
    // The thread's events while `/extract` draws, to tell which part it reads.
    const WATCH: u64 = 1_000_000;
    let first = first_request(TURN, thread, request);
    let method = first["method"].as_str().unwrap_or_default().to_string();
    if request.prompt.trim().starts_with("/extract") {
        connection
            .send(
                WATCH,
                &json!({"id": WATCH, "method": "thread/subscribe", "params": {"thread_id": thread}}),
            )
            .await?;
    }
    connection.send(TURN, &first).await?;
    let mut answers = TURN;
    let mut last_answer = String::new();
    // The output tokens and speed of the turn's latest request, and of the answer it wrote.
    let mut pending_stats: Option<String> = None;
    let mut last_stats: Option<String> = None;
    let mut stdout = io::stdout();
    loop {
        let (from, event) = connection.receive().await?;
        if from == WATCH && !request.json {
            if let Some(line) = drawing_line(&event) {
                eprintln!("{line}");
            }
        }
        if from != TURN {
            continue;
        }
        if request.json {
            writeln!(stdout, "{event}")?;
            stdout.flush()?;
        }
        if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
            if event.get("event").is_none() {
                return Ok(Ended::Stopped(format!(
                    "{method}: {}",
                    error["message"].as_str().unwrap_or("failed")
                )));
            }
        }
        // A command that answers at once (`/notes`): its answer is the output.
        if event.get("event").is_none() {
            if let Some(answer) = event.get("result") {
                if !request.json {
                    writeln!(stdout, "{}", serde_json::to_string_pretty(answer)?)?;
                }
                return Ok(Ended::Completed);
            }
        }
        match event["event"].as_str().unwrap_or_default() {
            "usage" => {
                let tokens = &event["tokens"];
                if tokens["purpose"] == "turn" {
                    pending_stats = tokens["output"]
                        .as_u64()
                        .filter(|output| *output > 0)
                        .map(|output| answer_stats(output, tokens["output_per_second"].as_f64()));
                }
            }
            "message" => {
                let body = &event["message"]["message"]["body"];
                let stats = match body["role"] == "assistant" {
                    true => pending_stats.take(),
                    false => None,
                };
                if let Some(text) = assistant_text(body) {
                    last_answer = text;
                    last_stats = stats;
                }
            }
            "elicitation" => {
                if let Some(id) = event["elicitation"]["id"].as_u64() {
                    answers += 1;
                    eprintln!(
                        "declined: {}",
                        event["elicitation"]["reason"]
                            .as_str()
                            .or_else(|| event["elicitation"]["message"].as_str())
                            .unwrap_or("a question for the person")
                    );
                    connection
                        .send(
                            answers,
                            &json!({"id": answers, "method": "turn/answer", "params": {
                                "thread_id": thread, "elicitation": id, "action": "decline"
                            }}),
                        )
                        .await?;
                }
            }
            "refused" => {
                if let Some(line) = refused_line(&event["result"]) {
                    eprintln!("{line}");
                }
            }
            "moved" => {
                if let Some(line) = moved_line(&event["result"]) {
                    eprintln!("{line}");
                }
            }
            "gone" => eprintln!("{}", gone_line(&event["result"])),
            "request_check" => eprintln!("{}", request_check_line(&event["result"])),
            "queue_failed" => {
                eprintln!(
                    "キューのメッセージを送信できませんでした: {}",
                    event["error"]["message"]
                        .as_str()
                        .unwrap_or("unknown error")
                );
            }
            "completed" => {
                if !request.json {
                    writeln!(stdout, "{last_answer}")?;
                    if let Some(stats) = &last_stats {
                        eprintln!("({stats})");
                    }
                    if let Some(questions) = event["questions"].as_array() {
                        for question in questions {
                            eprintln!("question left for the person: {question}");
                        }
                    }
                }
                return Ok(Ended::Completed);
            }
            "failed" => {
                return Ok(Ended::Stopped(format!(
                    "the turn failed: {}",
                    event["error"]["message"]
                        .as_str()
                        .unwrap_or("unknown error")
                )))
            }
            "cancelled" => return Ok(Ended::Stopped("the turn was cancelled".to_string())),
            _ => {}
        }
    }
}

/// The line for an event that tells which part of an imported thread is being drawn from.
fn drawing_line(event: &Value) -> Option<String> {
    let result = &event["result"];
    (event["event"] == "background"
        && result["kind"] == "extraction"
        && result["state"] == "running")
        .then(|| format!("reading part {} of {}", result["part"], result["parts"]))
}

/// The lines for files that went missing during the turn.
fn gone_line(gone: &Value) -> String {
    let files = gone["files"].as_array().into_iter().flatten();
    let names: Vec<&str> = files.filter_map(|file| file["path"].as_str()).collect();
    format!(
        "{} 件のファイルがフォルダからなくなりました（バックアップがあります）。元に戻すには /gone back {seq}、バックアップを削除するには /gone drop {seq}\n  {}",
        gone["count"],
        names.join("\n  "),
        seq = gone["seq"],
    )
}

/// The lines for a comparison with the person's request.
fn request_check_line(checked: &Value) -> String {
    let head = match checked["state"].as_str() {
        Some("redo") => "依頼と違う点があるため、直します",
        Some("left") => "依頼と違う点が残っています",
        _ => {
            return format!(
                "依頼どおりかを確認できませんでした: {}",
                checked["error"].as_str().unwrap_or_default()
            )
        }
    };
    let found = checked["differences"].as_array().into_iter().flatten();
    let found: Vec<&str> = found.filter_map(Value::as_str).collect();
    format!("{head}\n  {}", found.join("\n  "))
}

/// The line for a turn the model refused and another answers, as the GUI
/// writes it; none when no model is left, which ends the turn.
fn refused_line(refused: &Value) -> Option<String> {
    let by = refused["by"].as_str()?;
    let answered_by = refused["answered_by"].as_str()?;
    let after = match refused["stays"] == true {
        true => format!("この会話は今後 {answered_by} が回答します"),
        false => "この会話のモデルは変わりません".to_string(),
    };
    Some(format!(
        "{by} が拒否したため、{answered_by} が回答します（{after}）"
    ))
}

/// The line for a combo's model that could not answer and the one that goes
/// on, as the GUI writes it.
fn moved_line(moved: &Value) -> Option<String> {
    let target = |side: &str| {
        Some(format!(
            "{}/{}",
            moved[side]["provider"].as_str()?,
            moved[side]["model"].as_str()?
        ))
    };
    Some(format!(
        "コンボ「{}」: {} が応答できないため、{} に切り替えました（{}）",
        moved["combo"].as_str()?,
        target("from")?,
        target("to")?,
        moved["error"].as_str()?,
    ))
}

/// The line for one answer, as the GUI writes it under the answer: its output tokens and, when
/// known, its speed.
fn answer_stats(output: u64, per_second: Option<f64>) -> String {
    match per_second.filter(|rate| *rate > 0.0) {
        Some(rate) => format!("{output} トークン · {} tok/s", rate.round() as u64),
        None => format!("{output} トークン"),
    }
}

/// The text of an assistant message's body, if it has any.
fn assistant_text(body: &Value) -> Option<String> {
    if body["role"] != "assistant" {
        return None;
    }
    let text: Vec<&str> = body["parts"]
        .as_array()?
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect();
    (!text.is_empty()).then(|| text.join(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_that_ran_out_is_told_with_its_login_command() {
        let account = json!({"id": "a1", "alias": null, "email": "me@example.test",
                             "kind": "claude-oauth", "needs_reauth": true});
        assert_eq!(
            sign_in_notice(&account),
            "claude-oauth のアカウント me@example.test のサインインの有効期限が切れました。\
             再サインインするには: inocode-server login claude"
        );
        assert!(is_sign_in_error(
            "the turn failed: the claude-oauth account a1 was refused and needs a new sign-in"
        ));
        assert!(!is_sign_in_error(
            "the turn failed: provider returned HTTP 403: no Theos"
        ));
        assert_eq!(login_target("apiKey"), None);
    }

    #[test]
    fn a_waiting_plugin_is_told_with_its_tools_and_the_command() {
        let plugin = json!({"plugin": "web@cat", "added": ["clear", "save"], "removed": [], "changed": ["open"]});
        assert_eq!(
            waiting_notice(&plugin),
            "web@cat のツールが変更されました（追加: clear, save、変更: open）。承認するまで使用しません。\
             承認するには: inocode-server run \"/plugins approve web@cat\""
        );
    }

    #[test]
    fn the_flags_and_the_instruction_are_read_in_any_order() {
        let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect();
        let request = parse(words(&[
            "fix", "--json", "the", "--mode", "full", "--thread", "7", "tests",
        ]))
        .expect("parsed");
        assert_eq!(
            request,
            Request {
                help: false,
                json: true,
                mode: Some("full".into()),
                thread: Some(7),
                project: None,
                host: None,
                prompt: "fix the tests".into(),
            }
        );
        let far = parse(words(&["--host", "pc:9000", "hello"])).expect("parsed");
        assert_eq!(
            (far.host.as_deref(), far.prompt.as_str()),
            (Some("pc:9000"), "hello")
        );
        assert!(parse(words(&["--mode", "yolo"])).is_err());
        assert!(parse(words(&["--thread"])).is_err());
        assert!(parse(words(&["--help"])).expect("parsed").help);
        assert!(parse(words(&["-h"])).expect("parsed").help);
    }

    #[test]
    fn a_slash_command_is_run_as_a_command_and_anything_else_as_a_turn() {
        let request = |prompt: &str| Request {
            prompt: prompt.into(),
            mode: Some("auto".into()),
            ..Request::default()
        };
        let command = first_request(2, 7, &request(" /issues list"));
        assert_eq!(command["method"], "command/run");
        assert_eq!(
            command["params"],
            json!({"thread_id": 7, "text": "/issues list"})
        );
        let turn = first_request(2, 7, &request("fix the build"));
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(
            turn["params"],
            json!({"thread_id": 7, "prompt": "fix the build", "mode": "auto"})
        );
    }

    #[test]
    fn a_canonical_windows_path_loses_its_prefix() {
        use std::path::PathBuf;
        assert_eq!(
            plain_path(PathBuf::from(r"\\?\D:\work\inocode")),
            PathBuf::from(r"D:\work\inocode")
        );
        assert_eq!(
            plain_path(PathBuf::from(r"\\?\UNC\host\share\x")),
            PathBuf::from(r"\\host\share\x")
        );
        assert_eq!(
            plain_path(PathBuf::from("/home/a")),
            PathBuf::from("/home/a")
        );
    }

    #[test]
    fn the_part_being_drawn_from_is_told() {
        let running = json!({"event": "background",
            "result": {"kind": "extraction", "state": "running", "part": 2, "parts": 5}});
        assert_eq!(
            drawing_line(&running).as_deref(),
            Some("reading part 2 of 5")
        );
        let done =
            json!({"event": "background", "result": {"kind": "extraction", "state": "done"}});
        assert_eq!(drawing_line(&done), None);
    }

    #[test]
    fn a_refused_turn_tells_who_answers_and_whether_the_thread_stays() {
        let line =
            |stays: bool| refused_line(&json!({"by": "a", "answered_by": "b", "stays": stays}));
        assert_eq!(
            line(false).as_deref(),
            Some("a が拒否したため、b が回答します（この会話のモデルは変わりません）")
        );
        assert_eq!(
            line(true).as_deref(),
            Some("a が拒否したため、b が回答します（この会話は今後 b が回答します）")
        );
        assert_eq!(
            refused_line(&json!({"by": "a", "answered_by": null, "stays": false})),
            None
        );
    }

    #[test]
    fn only_an_assistant_message_gives_answer_text() {
        let body = json!({"role": "assistant", "parts": [
            {"type": "text", "text": "a"}, {"type": "tool_call", "name": "x"},
            {"type": "text", "text": "b"}
        ]});
        assert_eq!(assistant_text(&body).as_deref(), Some("ab"));
        assert_eq!(
            assistant_text(&json!({"role": "user", "parts": ["x"]})),
            None
        );
    }
}
