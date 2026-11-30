//! `inocode-server run` as a process against a mock provider: its answer
//! with no server running, its events with `--json` and the questions it
//! declines, and a server that already runs on the database
//! (docs/evidence/run-command.md).

use crate::support;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use serde_json::{json, Value};
use support::*;

/// A home folder of its own, its settings naming `mock`, its key stored.
fn home(name: &str, mock: &MockApi) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-run-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".inocode")).expect("home");
    std::fs::create_dir_all(home.join("project")).expect("project");
    let settings = json!({
        "server": {"credentials": "plaintext", "sandbox": false},
        "language": "English",
        "providers": {"mock": {"kind": "openai", "base_url": mock.base_url, "default_model": "m"}},
        "default": {"provider": "mock"}
    });
    std::fs::write(
        home.join(".inocode").join("settings.json"),
        settings.to_string(),
    )
    .expect("settings");
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    let mut store = inocode_core::oauth::Store::load(home.join(".inocode").join("auth.json"))
        .expect("credentials");
    store
        .update(
            &inocode_core::settings::api_key_name("mock"),
            |credential| credential.api_key = Some("test-key".into()),
        )
        .expect("key");
    home
}

fn command(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_inocode-server"));
    command
        .args(args)
        .current_dir(home.join("project"))
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env_remove("HTTPS_PROXY")
        .env_remove("HTTP_PROXY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

async fn output(mut command: Command) -> Output {
    tokio::task::spawn_blocking(move || command.output().expect("run"))
        .await
        .expect("joined")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Whether a chat request already carries the answer of a tool call.
fn answered(request: &MockRequest) -> bool {
    request.body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| message["role"] == "tool")
}

fn offers(request: &MockRequest, tool: &str) -> bool {
    request.body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|spec| spec["function"]["name"] == tool)
}

fn text_reply(text: &str) -> MockReply {
    let finish = json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] });
    MockReply::stream(vec![
        sse_delta(text),
        format!("data: {finish}\n\n").into_bytes(),
        sse_done(),
    ])
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_server_the_answer_is_printed() {
    let mock = start_mock(|request: &MockRequest| match request.method.as_str() {
        "GET" => MockReply::status(404, "{}"),
        _ => text_reply("hello there"),
    })
    .await;
    let home = home("answer", &mock);
    let ran = output(command(&home, &["run", "say", "hello"])).await;
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    assert_eq!(text(&ran.stdout), "hello there\n");
    let asked = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST")
        .any(|request| request.body["messages"].to_string().contains("say hello"));
    assert!(asked);
}

#[tokio::test(flavor = "multi_thread")]
async fn with_json_the_events_are_printed_and_questions_are_declined() {
    let mock = start_mock(|request: &MockRequest| {
        if request.method == "GET" {
            return MockReply::status(404, "{}");
        }
        if offers(request, "write") && !answered(request) {
            let call = json!({ "choices": [{ "delta": { "tool_calls": [{
                "index": 0, "id": "w1", "type": "function",
                "function": { "name": "write",
                              "arguments": json!({"path": "a.txt", "content": "x"}).to_string() }
            }] } }] });
            let finish = json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] });
            return MockReply::stream(vec![
                format!("data: {call}\n\n").into_bytes(),
                format!("data: {finish}\n\n").into_bytes(),
                sse_done(),
            ]);
        }
        text_reply("could not write")
    })
    .await;
    let home = home("json", &mock);
    let ran = output(command(
        &home,
        &["run", "--json", "--mode", "ask", "write a.txt"],
    ))
    .await;
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    let events: Vec<Value> = text(&ran.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON value a line"))
        .collect();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| event["event"].as_str())
        .collect();
    assert!(kinds.contains(&"elicitation"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"completed"), "{kinds:?}");
    assert!(
        text(&ran.stderr).contains("declined:"),
        "{}",
        text(&ran.stderr)
    );
    assert!(!home.join("project").join("a.txt").exists());
}

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_server_is_asked_instead_of_a_second_one() {
    let mock = start_mock(|request: &MockRequest| match request.method.as_str() {
        "GET" => MockReply::status(404, "{}"),
        _ => text_reply("from the server"),
    })
    .await;
    let home = home("served", &mock);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address")
        .port();
    let mut child = command(&home, &["serve", "--port", &port.to_string()])
        .spawn()
        .expect("start");
    let stdout = child.stdout.take().expect("stdout");
    let _server = Killed(child);
    let mut lines = BufReader::new(stdout).lines();
    loop {
        let line = lines.next().expect("the server ended").expect("line");
        if line.contains("listening on") {
            break;
        }
    }
    let ran = output(command(
        &home,
        &["run", "--port", &port.to_string(), "hello"],
    ))
    .await;
    assert!(ran.status.success(), "{}", text(&ran.stderr));
    assert_eq!(text(&ran.stdout), "from the server\n");
}
