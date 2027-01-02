//! The server process as it starts: what it refuses to start with, the
//! token it writes, and one server per database (docs/evidence/server-auth.md).

use crate::support;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::{json, Value};
use support::*;

/// A home folder of its own, with `settings` as its `.inocode/settings.json`.
fn home(name: &str, settings: &str) -> PathBuf {
    let home =
        crate::support::output().join(format!("inocode-start-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".inocode")).expect("home");
    std::fs::write(home.join(".inocode").join("settings.json"), settings).expect("settings");
    without_default_plugins(&home);
    home
}

fn server(home: &Path, port: u16) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_inocode-server"));
    command
        .args(["serve", "--port", &port.to_string()])
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("INOCODE_HOME", home.join(".inocode"))
        .env_remove("HTTPS_PROXY")
        .env_remove("HTTP_PROXY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address")
        .port()
}

/// Waits for the line that says the server listens. The rest is read and
/// dropped: writing to a closed pipe would end the server.
fn until_listening(child: &mut Child) {
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    loop {
        let line = lines
            .next()
            .expect("the server ended before it listened")
            .expect("line");
        if line.contains("listening on") {
            std::thread::spawn(move || lines.for_each(drop));
            return;
        }
    }
}

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn a_broken_settings_file_stops_the_start_with_its_error() {
    let home = home("broken", "{ \"server\": { \"port\": ");
    let output = server(&home, free_port()).output().expect("run");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("settings.json"), "{error}");
    assert!(!home.join(".inocode").join("server-token").exists());

    let home = home_with_unknown_field();
    let output = server(&home, free_port()).output().expect("run");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("colleague"), "{error}");
}

fn home_with_unknown_field() -> PathBuf {
    home(
        "legacy",
        &json!({"server": {"credentials": "plaintext"}, "colleague": {"model": "m"}}).to_string(),
    )
}

#[tokio::test]
async fn the_started_server_asks_for_its_token_and_a_second_one_is_refused() {
    let home = home(
        "token",
        &json!({"server": {"credentials": "plaintext"}}).to_string(),
    );
    let port = free_port();
    let mut child = server(&home, port).spawn().expect("start");
    until_listening(&mut child);
    let _first = Killed(child);

    let token =
        std::fs::read_to_string(home.join(".inocode").join("server-token")).expect("token file");
    assert_eq!(token.len(), 64, "32 random bytes in hex");
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));

    let mut stranger = connect_unauthenticated(addr).await;
    let refused = call(&mut stranger, 1, json!({"id": 1, "method": "ping"})).await;
    assert_eq!(refused["error"]["code"], "unauthorized", "{refused}");

    let mut client = connect_unauthenticated(addr).await;
    let accepted = call(
        &mut client,
        1,
        json!({"id": 1, "method": "auth", "params": {"token": token}}),
    )
    .await;
    assert_eq!(accepted["result"]["authenticated"], true, "{accepted}");
    let settings = call(&mut client, 2, json!({"id": 2, "method": "settings/get"})).await;
    let effective: &Value = &settings["result"]["effective"];
    assert_eq!(effective["port"], port, "{settings}");
    assert_eq!(effective["credentials"], "plaintext");
    assert_eq!(
        settings["result"]["restart_required"], true,
        "the file names no port"
    );

    let second = server(&home, free_port()).output().expect("run");
    assert!(!second.status.success());
    let error = String::from_utf8_lossy(&second.stderr);
    assert!(error.contains("another inocode-server"), "{error}");
}

/// Whether a WebSocket on `port` answers `ping`.
async fn remote_answers(port: u16) -> bool {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let Ok(stream) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else {
        return false;
    };
    let (mut socket, _) =
        tokio_tungstenite::client_async(format!("ws://127.0.0.1:{port}/"), stream)
            .await
            .expect("handshake");
    for message in [
        json!({"id": 0, "method": "auth", "params": {"password": "open sesame"}}),
        json!({"id": 1, "method": "ping"}),
    ] {
        let envelope = json!({"stream_id": 1, "message": message});
        socket
            .send(Message::text(envelope.to_string()))
            .await
            .expect("send");
    }
    loop {
        match socket.next().await.expect("an answer").expect("message") {
            Message::Text(text) => {
                let answer: Value = serde_json::from_str(text.as_str()).expect("JSON");
                if answer["message"]["id"] == 1 {
                    return answer["message"]["result"]["pong"] == true;
                }
            }
            _ => continue,
        }
    }
}

#[tokio::test]
async fn remote_access_listens_only_when_turned_on_with_a_password() {
    let remote_port = free_port();
    let off_home = home(
        "remote-off",
        &json!({"server": {"credentials": "plaintext", "remote_port": remote_port}}).to_string(),
    );
    let mut child = server(&off_home, free_port()).spawn().expect("start");
    until_listening(&mut child);
    let off = Killed(child);
    assert!(!remote_answers(remote_port).await, "remote access is off");
    drop(off);

    let remote_port = free_port();
    let open_home = home(
        "remote-no-password",
        &json!({"server": {"credentials": "plaintext", "remote": true, "remote_port": remote_port}})
            .to_string(),
    );
    let mut child = server(&open_home, free_port()).spawn().expect("start");
    until_listening(&mut child);
    assert!(
        !remote_answers(remote_port).await,
        "remote access without a password is not started"
    );
    let _ = child.kill();
    let output = child.wait_with_output().expect("output");
    let warning = String::from_utf8_lossy(&output.stderr);
    assert!(
        warning.contains("no password is set, so it is not started"),
        "{warning}"
    );

    let remote_port = free_port();
    let hash = inocode_core::remote_password::hash("open sesame").expect("hash");
    let on_home = home(
        "remote-on",
        &json!({"server": {"credentials": "plaintext", "remote": true,
            "remote_port": remote_port, "remote_password_hash": hash}})
        .to_string(),
    );
    let mut child = server(&on_home, free_port()).spawn().expect("start");
    until_listening(&mut child);
    let on = Killed(child);
    assert!(remote_answers(remote_port).await, "remote access is on");
    drop(on);
}
