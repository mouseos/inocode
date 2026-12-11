//! The GUI's terminal, read-state, section, memory, catalog, goal and
//! refused-call requests over real TCP (docs/evidence/gui-thread-features.md).

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use base64::Engine;
use inocode_core::store::Store;
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// A folder of its own for each test: tests run in parallel.
fn folder() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-gui-thread-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("data")).expect("folder");
    folder
}

async fn core_in(folder: &std::path::Path) -> Arc<Core> {
    let store = Store::open(folder.join("data").join("inocode.db"))
        .await
        .expect("store");
    Arc::new(Core::new().with_store(store))
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
}

async fn new_thread(client: &mut Client) -> i64 {
    let started = request(client, 1, "thread/start", json!({})).await;
    started["result"]["thread_id"].as_i64().expect("thread id")
}

async fn command(client: &mut Client, id: u64, thread: i64, text: &str) -> Value {
    request(
        client,
        id,
        "command/run",
        json!({"thread_id": thread, "text": text}),
    )
    .await
}

/// Subscribes `client` to the thread-wide status stream on `stream`.
async fn watch(client: &mut Client, stream: u64) {
    client
        .1
        .write_json(
            stream,
            &json!({"id": stream, "method": "thread/status/subscribe", "params": {}}),
        )
        .await
        .expect("subscribe");
    assert_eq!(next_message(client, stream).await["event"], "started");
}

/// The next event named `event` on `stream`.
async fn event(client: &mut Client, stream: u64, event: &str) -> Value {
    loop {
        let seen = next_message(client, stream).await;
        if seen["event"] == event {
            return seen;
        }
    }
}

#[tokio::test]
async fn a_side_panel_terminal_runs_and_reports_its_output_and_end() {
    with_timeout(async {
        let folder = folder();
        let (addr, _stop, _server) = start_server(core_in(&folder).await).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        watch(&mut watcher, 50).await;
        let command: Vec<&str> = match cfg!(windows) {
            true => vec!["cmd.exe", "/q"],
            false => vec!["sh"],
        };
        let spawned = request(
            &mut client,
            2,
            "process/spawn",
            json!({"command": command, "processHandle": "side-1",
                   "cwd": folder.to_string_lossy(), "tty": true,
                   "env": {"TERM": "xterm-256color"}, "size": {"rows": 20, "cols": 60}}),
        )
        .await;
        assert_eq!(spawned["result"]["processHandle"], "side-1", "{spawned}");
        let resized = request(
            &mut client,
            3,
            "process/resizePty",
            json!({"processHandle": "side-1", "size": {"rows": 40, "cols": 120}}),
        )
        .await;
        assert_eq!(resized["result"], json!({}), "{resized}");
        let bad = request(
            &mut client,
            4,
            "process/resizePty",
            json!({"processHandle": "side-1", "size": {"rows": 0, "cols": 120}}),
        )
        .await;
        assert_eq!(bad["error"]["code"], "invalid_params", "{bad}");
        let typed = base64::engine::general_purpose::STANDARD.encode("echo side-marker\rexit\r");
        let written = request(
            &mut client,
            5,
            "process/writeStdin",
            json!({"processHandle": "side-1", "deltaBase64": typed}),
        )
        .await;
        assert!(
            written["result"]["written"].as_u64().unwrap() > 0,
            "{written}"
        );

        let mut output = Vec::new();
        let exited = loop {
            let seen = next_message(&mut watcher, 50).await;
            match seen["event"].as_str() {
                Some("process_outputDelta") => {
                    assert_eq!(seen["params"]["processHandle"], "side-1");
                    let chunk = base64::engine::general_purpose::STANDARD
                        .decode(seen["params"]["deltaBase64"].as_str().unwrap())
                        .unwrap();
                    // The GUI's emulator answers where the cursor is; on
                    // Windows the terminal waits for that answer.
                    if chunk.windows(4).any(|window| window == b"\x1b[6n") {
                        let answer = base64::engine::general_purpose::STANDARD.encode("\x1b[1;1R");
                        let answered = request(
                            &mut client,
                            20,
                            "process/writeStdin",
                            json!({"processHandle": "side-1", "deltaBase64": answer}),
                        )
                        .await;
                        assert!(answered.get("result").is_some(), "{answered}");
                    }
                    output.extend(chunk);
                }
                Some("process_exited") => break seen,
                _ => {}
            }
        };
        assert_eq!(exited["params"]["processHandle"], "side-1", "{exited}");
        assert_eq!(exited["params"]["exitCode"], 0, "{exited}");
        assert!(String::from_utf8_lossy(&output).contains("side-marker"));
        let gone = request(
            &mut client,
            6,
            "process/kill",
            json!({"processHandle": "side-1"}),
        )
        .await;
        assert_eq!(gone["error"]["code"], "process_failed", "{gone}");
    })
    .await;
}

#[tokio::test]
async fn threads_are_marked_read_and_pinned_from_the_gui_and_the_cui() {
    with_timeout(async {
        let folder = folder();
        let (addr, _stop, _server) = start_server(core_in(&folder).await).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        watch(&mut watcher, 50).await;
        let thread = new_thread(&mut client).await;

        let unread = request(
            &mut client,
            2,
            "thread/readState/update",
            json!({"threadId": thread.to_string(), "operation": {"type": "unread"}}),
        )
        .await;
        assert_eq!(unread["result"]["unread"], true, "{unread}");
        let changed = event(&mut watcher, 50, "thread_readState_changed").await;
        assert_eq!(changed["params"]["threadId"], thread.to_string());
        let listed = request(&mut client, 3, "thread/list", json!({})).await;
        let row = &listed["result"]["threads"][0];
        assert_eq!(row["unread"], true, "{listed}");
        let stale = request(
            &mut client,
            4,
            "thread/readState/update",
            json!({"threadId": thread.to_string(), "operation": {"type": "read"},
                   "expectedRevision": "0.0.0"}),
        )
        .await;
        assert_eq!(stale["error"]["code"], "stale_revision", "{stale}");
        let read = request(
            &mut client,
            5,
            "thread/readState/update",
            json!({"threadId": thread.to_string(), "operation": {"type": "read"},
                   "expectedRevision": row["read_revision"]}),
        )
        .await;
        assert_eq!(read["result"]["unread"], false, "{read}");
        let marked = command(&mut client, 6, thread, "/mark unread").await;
        assert_eq!(marked["result"]["unread"], true, "{marked}");

        let none = request(&mut client, 7, "threadSection/list", json!({})).await;
        assert_eq!(none["result"], json!({"data": []}));
        let created = request(
            &mut client,
            8,
            "threadSection/create",
            json!({"name": "Pinned"}),
        )
        .await;
        let section = created["result"]["section"]["id"].clone();
        assert!(section.is_string(), "{created}");
        let moved = request(
            &mut client,
            9,
            "thread/section/move",
            json!({"threadId": thread.to_string(), "sectionId": section}),
        )
        .await;
        assert_eq!(moved["result"]["section"]["name"], "Pinned", "{moved}");
        let changed = event(&mut watcher, 50, "thread_section_changed").await;
        assert_eq!(changed["params"]["sectionId"], section);
        let listed = request(&mut client, 10, "thread/list", json!({})).await;
        assert_eq!(
            listed["result"]["threads"][0]["section"]["name"], "Pinned",
            "{listed}"
        );
        let unpinned = command(&mut client, 11, thread, "/unpin").await;
        assert_eq!(unpinned["result"]["section"], Value::Null, "{unpinned}");
        let pinned = command(&mut client, 12, thread, "/pin").await;
        assert_eq!(pinned["result"]["section"]["id"], section, "{pinned}");
        let sections = request(&mut client, 13, "threadSection/list", json!({})).await;
        assert_eq!(sections["result"]["data"].as_array().map(Vec::len), Some(1));
        let unknown = request(
            &mut client,
            14,
            "thread/section/move",
            json!({"threadId": thread.to_string(), "sectionId": "999"}),
        )
        .await;
        assert_eq!(unknown["error"]["code"], "unknown_section", "{unknown}");
    })
    .await;
}

#[tokio::test]
async fn a_goal_is_paused_and_resumed() {
    with_timeout(async {
        let folder = folder();
        let (addr, _stop, _server) = start_server(core_in(&folder).await).await;
        let mut client = connect(addr).await;
        let thread = new_thread(&mut client).await;
        let id = thread.to_string();

        let none = request(
            &mut client,
            2,
            "thread/goal/set",
            json!({"threadId": id, "status": "paused"}),
        )
        .await;
        assert_eq!(none["error"]["code"], "invalid_params", "{none}");
        let set = request(
            &mut client,
            3,
            "thread/goal/set",
            json!({"threadId": id, "origin": "user", "objective": "ship it"}),
        )
        .await;
        assert_eq!(set["result"]["goal"]["objective"], "ship it", "{set}");
        assert_eq!(set["result"]["goal"]["status"], "active", "{set}");
        assert_eq!(set["result"]["goal"]["tokensUsed"], 0, "{set}");
        let paused = request(
            &mut client,
            4,
            "thread/goal/set",
            json!({"threadId": id, "origin": "user", "status": "paused"}),
        )
        .await;
        assert_eq!(paused["result"]["goal"]["status"], "paused", "{paused}");
        let resumed = command(&mut client, 5, thread, "/goal resume").await;
        assert_eq!(resumed["result"]["goal"]["state"], "active", "{resumed}");
        let paused = command(&mut client, 6, thread, "/goal pause").await;
        assert_eq!(paused["result"]["goal"]["state"], "paused", "{paused}");
        let resumed = request(
            &mut client,
            7,
            "thread/goal/set",
            json!({"threadId": id, "status": "active"}),
        )
        .await;
        assert_eq!(resumed["result"]["goal"]["status"], "active", "{resumed}");
        let bad = request(
            &mut client,
            8,
            "thread/goal/set",
            json!({"threadId": id, "status": "done"}),
        )
        .await;
        assert_eq!(bad["error"]["code"], "invalid_params", "{bad}");
    })
    .await;
}

#[tokio::test]
async fn memory_catalogs_and_refused_calls_answer_without_a_provider() {
    with_timeout(async {
        let folder = folder();
        let (addr, _stop, _server) = start_server(core_in(&folder).await).await;
        let mut client = connect(addr).await;
        let thread = new_thread(&mut client).await;

        let reset = request(&mut client, 2, "memory/reset", json!({})).await;
        assert_eq!(reset["result"]["deleted"], 0, "{reset}");
        let refused = command(&mut client, 3, thread, "/notes reset").await;
        assert!(refused.get("error").is_some(), "{refused}");
        let confirmed = command(&mut client, 4, thread, "/notes reset confirm").await;
        assert_eq!(confirmed["result"]["deleted"], 0, "{confirmed}");

        let catalog = folder.join("catalog");
        std::fs::create_dir_all(catalog.join(".claude-plugin")).expect("catalog");
        std::fs::write(
            catalog.join(".claude-plugin").join("marketplace.json"),
            json!({"name": "local-tools", "plugins": []}).to_string(),
        )
        .expect("catalog list");
        let added = request(
            &mut client,
            5,
            "marketplace/add",
            json!({"source": catalog.to_string_lossy()}),
        )
        .await;
        assert_eq!(added["result"]["name"], "local-tools", "{added}");
        let again = command(
            &mut client,
            6,
            thread,
            &format!("/catalogs add {}", catalog.to_string_lossy()),
        )
        .await;
        assert!(
            again["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("already there")),
            "{again}"
        );
        let removed = request(
            &mut client,
            7,
            "marketplace/remove",
            json!({"marketplaceName": "local-tools"}),
        )
        .await;
        assert_eq!(removed["result"]["removed"], "local-tools", "{removed}");
        let missing = command(&mut client, 8, thread, "/catalogs remove local-tools").await;
        assert_eq!(missing["error"]["code"], "plugins", "{missing}");

        let nothing = request(
            &mut client,
            9,
            "thread/approveGuardianDeniedActionById",
            json!({"threadId": thread.to_string(), "reviewId": "1"}),
        )
        .await;
        assert_eq!(nothing["error"]["code"], "invalid_params", "{nothing}");
        let nothing = command(&mut client, 10, thread, "/approve").await;
        assert!(nothing.get("error").is_some(), "{nothing}");
    })
    .await;
}
