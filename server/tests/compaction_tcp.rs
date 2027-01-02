//! Compaction by the model the `compact` role of the settings names.

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use inocode_core::store::Store;
use inocode_core::{Core, Llm, LlmConfig, ProviderKind};
use serde_json::{json, Value};
use support::*;

const SMALL: &str = "small-model";

/// A fresh database path, in a folder of its own whose settings name the
/// small model for compaction.
fn database() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder =
        crate::support::output().join(format!("inocode-compaction-{}-{index}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(
        folder.join("settings.json"),
        json!({"roles": {"compact": {"model": SMALL}}}).to_string(),
    )
    .expect("settings");
    folder.join("inocode.db")
}

async fn core_for(mock: &MockApi) -> Arc<Core> {
    core_at(mock, database()).await
}

async fn core_at(mock: &MockApi, database: std::path::PathBuf) -> Arc<Core> {
    isolate_home();
    let llm = Llm::new(LlmConfig {
        provider: ProviderKind::OpenAi,
        auth: inocode_core::oauth::AuthKind::ApiKey,
        base_url: mock.base_url.clone(),
        model: "test-model".to_string(),
        api_key: "test-key".to_string(),
        auth_store_path: None,
        reasoning: Default::default(),
    })
    .expect("client");
    let store = Store::open(database).await.expect("store");
    Arc::new(Core::with_llm(llm).with_store(store))
}

fn models() -> MockReply {
    models_in(11_000)
}

/// A window in which the instructions, the tools and the three steps fit
/// without a compaction by the turn itself.
fn roomy_models() -> MockReply {
    models_in(16_000)
}

fn models_in(window: u64) -> MockReply {
    MockReply::status(
        200,
        &json!({"data": [
            {"id": "test-model", "context_length": window},
            {"id": SMALL, "context_length": 2000}
        ]})
        .to_string(),
    )
}

fn call_chunk(id: &str, step: &str) -> Vec<u8> {
    let arguments = json!({"items": [{"step": step, "status": "in_progress"}]});
    let payload = json!({ "choices": [{ "delta": { "tool_calls": [{
        "index": 0, "id": id, "type": "function",
        "function": { "name": "plan", "arguments": arguments.to_string() }
    }] } }] });
    format!("data: {payload}\n\n").into_bytes()
}

fn finish(reason: &str) -> Vec<u8> {
    let payload = json!({ "choices": [{ "delta": {}, "finish_reason": reason }] });
    format!("data: {payload}\n\n").into_bytes()
}

fn usage_chunk(input: u64) -> Vec<u8> {
    let payload =
        json!({ "choices": [], "usage": {"prompt_tokens": input, "completion_tokens": 5} });
    format!("data: {payload}\n\n").into_bytes()
}

/// Three steps with long plan texts; the third reports most of the window.
fn work(step: usize) -> MockReply {
    let long = |mark: &str| format!("{mark} {}", "x".repeat(1_900));
    match step {
        0 => MockReply::stream(vec![
            call_chunk("c1", &long("ONE")),
            finish("tool_calls"),
            usage_chunk(3_000),
            sse_done(),
        ]),
        1 => MockReply::stream(vec![
            call_chunk("c2", &long("TWO")),
            finish("tool_calls"),
            usage_chunk(6_000),
            sse_done(),
        ]),
        2 => MockReply::stream(vec![
            call_chunk("c3", &long("THREE")),
            finish("tool_calls"),
            usage_chunk(9_000),
            sse_done(),
        ]),
        _ => MockReply::stream(vec![sse_delta("done"), finish("stop"), sse_done()]),
    }
}

fn is_summary_request(request: &MockRequest) -> bool {
    request.body["model"] == SMALL
}

async fn run_turn(mock: &MockApi) -> Vec<Value> {
    let (addr, _stop, _handle) = start_server(core_for(mock).await).await;
    let mut client = connect(addr).await;
    let response = call(&mut client, 1, json!({"id": 1, "method": "thread/start"})).await;
    let thread = response["result"]["thread_id"].as_i64().expect("thread");
    name_thread(&mut client, thread).await;
    client
        .1
        .write_json(
            2,
            &json!({"id": 2, "method": "turn/start",
                    "params": {"thread_id": thread, "prompt": "do the work"}}),
        )
        .await
        .expect("send");
    let mut events = Vec::new();
    loop {
        let event = next_message(&mut client, 2).await;
        let kind = event["event"].as_str().unwrap_or_default().to_string();
        events.push(event);
        if matches!(kind.as_str(), "completed" | "failed" | "cancelled") {
            return events;
        }
    }
}

fn compaction_parts(events: &[Value]) -> Vec<String> {
    let compaction = events
        .iter()
        .find(|event| {
            event["message"]["message"]["body"]["from"]["harness"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("compaction:"))
        })
        .expect("a compaction message");
    compaction["message"]["message"]["body"]["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|part| part.as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn the_named_model_summarizes_in_parts_when_the_history_exceeds_its_window() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let summaries = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return models();
            }
            if is_summary_request(request) {
                let index = summaries.fetch_add(1, Ordering::SeqCst) + 1;
                return MockReply::stream(vec![
                    sse_delta(&format!("PART SUMMARY {index}")),
                    finish("stop"),
                    sse_done(),
                ]);
            }
            work(step.fetch_add(1, Ordering::SeqCst))
        })
        .await;
        let events = run_turn(&mock).await;
        assert_eq!(events.last().unwrap()["event"], "completed");

        let requests: Vec<MockRequest> = mock
            .requests()
            .into_iter()
            .filter(is_summary_request)
            .collect();
        assert!(requests.len() >= 2, "{} summary requests", requests.len());
        for request in &requests {
            assert!(request.body.get("tools").is_none());
            let text = request.body.to_string();
            assert!(text.contains("too long to read at once"), "{text}");
        }
        let second = requests[1].body.to_string();
        assert!(second.contains("PART SUMMARY 1"), "{second}");

        let parts = compaction_parts(&events);
        assert!(
            parts[1].contains(&format!("PART SUMMARY {}", requests.len())),
            "{}",
            parts[1]
        );
        // The screens are told when it starts and which message it stored.
        let started = events
            .iter()
            .position(|event| event["event"] == "compaction_started")
            .expect("compaction_started");
        let ended = events
            .iter()
            .position(|event| event["event"] == "compaction_ended")
            .expect("compaction_ended");
        assert!(started < ended);
        let stored = events[started..ended]
            .iter()
            .find(|event| event["event"] == "message")
            .expect("the summary message");
        assert_eq!(events[ended]["result"]["seq"], stored["message"]["seq"]);
    })
    .await;
}

#[tokio::test]
async fn without_a_summary_the_call_record_stands_in_and_the_work_goes_on() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return models();
            }
            if is_summary_request(request) {
                return MockReply::status(500, r#"{"error":{"message":"overloaded"}}"#);
            }
            work(step.fetch_add(1, Ordering::SeqCst))
        })
        .await;
        let events = run_turn(&mock).await;
        assert_eq!(events.last().unwrap()["event"], "completed");

        let parts = compaction_parts(&events);
        assert!(parts[0].contains("plan"), "{}", parts[0]);
        assert!(
            parts[1].starts_with("No summary of earlier work could be written"),
            "{}",
            parts[1]
        );
    })
    .await;
}

#[tokio::test]
async fn a_compact_command_without_a_summary_fails_and_leaves_the_thread_as_it_was() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return roomy_models();
            }
            if is_summary_request(request) {
                return MockReply::status(500, r#"{"error":{"message":"overloaded"}}"#);
            }
            // The same steps without usage reports, so the turn itself does
            // not compact and `/compact` has an older part to replace.
            match step.fetch_add(1, Ordering::SeqCst) {
                index @ 0..=2 => MockReply::stream(vec![
                    call_chunk(
                        &format!("c{index}"),
                        &format!("STEP {index} {}", "x".repeat(1_900)),
                    ),
                    finish("tool_calls"),
                    sse_done(),
                ]),
                _ => MockReply::stream(vec![sse_delta("done"), finish("stop"), sse_done()]),
            }
        })
        .await;
        let (addr, _stop, _handle) = start_server(core_for(&mock).await).await;
        let mut client = connect(addr).await;
        let response = call(&mut client, 1, json!({"id": 1, "method": "thread/start"})).await;
        let thread = response["result"]["thread_id"].as_i64().expect("thread");
        name_thread(&mut client, thread).await;
        client
            .1
            .write_json(
                2,
                &json!({"id": 2, "method": "turn/start",
                        "params": {"thread_id": thread, "prompt": "do the work"}}),
            )
            .await
            .expect("send");
        while !matches!(
            next_message(&mut client, 2).await["event"].as_str(),
            Some("completed" | "failed")
        ) {}
        let count = |read: &Value| read["result"]["messages"].as_array().map(Vec::len);
        let before = call(
            &mut client,
            3,
            json!({"id": 3, "method": "thread/read", "params": {"thread_id": thread}}),
        )
        .await;

        let compacted = call(
            &mut client,
            4,
            json!({"id": 4, "method": "command/run",
                   "params": {"thread_id": thread, "text": "/compact"}}),
        )
        .await;
        assert_eq!(
            compacted["error"]["code"], "compaction_failed",
            "{compacted}"
        );
        let after = call(
            &mut client,
            5,
            json!({"id": 5, "method": "thread/read", "params": {"thread_id": thread}}),
        )
        .await;
        assert_eq!(count(&after), count(&before), "nothing was added");
    })
    .await;
}

/// The turn of the compaction tests with its three steps, without usage
/// reports so it does not compact by itself, on `core`.
async fn steps_without_usage(core: Arc<Core>) -> (Client, i64, impl Sized) {
    let (addr, stop, handle) = start_server(core).await;
    let mut client = connect(addr).await;
    let response = call(&mut client, 1, json!({"id": 1, "method": "thread/start"})).await;
    let thread = response["result"]["thread_id"].as_i64().expect("thread");
    name_thread(&mut client, thread).await;
    client
        .1
        .write_json(
            2,
            &json!({"id": 2, "method": "turn/start",
                    "params": {"thread_id": thread, "prompt": "do the work"}}),
        )
        .await
        .expect("send");
    while !matches!(
        next_message(&mut client, 2).await["event"].as_str(),
        Some("completed" | "failed")
    ) {}
    (client, thread, (stop, handle))
}

fn steps_mock_reply(index: usize) -> MockReply {
    match index {
        0..=2 => MockReply::stream(vec![
            call_chunk(
                &format!("c{index}"),
                &format!("STEP {index} {}", "x".repeat(1_900)),
            ),
            finish("tool_calls"),
            sse_done(),
        ]),
        _ => MockReply::stream(vec![sse_delta("done"), finish("stop"), sse_done()]),
    }
}

#[tokio::test]
async fn compact_keeps_what_its_instructions_name_above_all() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return roomy_models();
            }
            if is_summary_request(request) {
                return MockReply::stream(vec![sse_delta("SUMMARY"), finish("stop"), sse_done()]);
            }
            steps_mock_reply(step.fetch_add(1, Ordering::SeqCst))
        })
        .await;
        let core = core_for(&mock).await;
        let (mut client, thread, _server) = steps_without_usage(core).await;
        let compacted = call(
            &mut client,
            4,
            json!({"id": 4, "method": "command/run",
                   "params": {"thread_id": thread, "text": "/compact keep the test results"}}),
        )
        .await;
        assert_eq!(compacted["result"]["compacted"], true, "{compacted}");
        let asked = mock
            .requests()
            .into_iter()
            .find(is_summary_request)
            .expect("a summary request")
            .body
            .to_string();
        assert!(
            asked.contains(
                "The person asked this summary to keep, above all: keep the test results"
            ),
            "{asked}"
        );
    })
    .await;
}

#[tokio::test]
async fn with_automatic_compaction_off_a_turn_does_not_compact() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return models();
            }
            work(step.fetch_add(1, Ordering::SeqCst))
        })
        .await;
        let database = database();
        std::fs::write(
            database.with_file_name("settings.json"),
            json!({"roles": {"compact": {"model": SMALL}}, "compaction": {"auto": false}})
                .to_string(),
        )
        .expect("settings");
        let (addr, _stop, _handle) = start_server(core_at(&mock, database).await).await;
        let mut client = connect(addr).await;
        let response = call(&mut client, 1, json!({"id": 1, "method": "thread/start"})).await;
        let thread = response["result"]["thread_id"].as_i64().expect("thread");
        name_thread(&mut client, thread).await;
        client
            .1
            .write_json(
                2,
                &json!({"id": 2, "method": "turn/start",
                        "params": {"thread_id": thread, "prompt": "do the work"}}),
            )
            .await
            .expect("send");
        let mut events = Vec::new();
        loop {
            let event = next_message(&mut client, 2).await;
            let done = matches!(event["event"].as_str(), Some("completed" | "failed"));
            events.push(event);
            if done {
                break;
            }
        }
        assert!(!events
            .iter()
            .any(|event| event["event"] == "compaction_started"));
        assert!(!mock.requests().iter().any(is_summary_request));
    })
    .await;
}

#[tokio::test]
async fn the_context_is_told_by_kind_and_follows_the_measured_input() {
    with_timeout(async {
        for auto in [true, false] {
            let mock = start_mock(|request: &MockRequest| {
                if request.method == "GET" {
                    return models();
                }
                MockReply::stream(vec![
                    sse_delta("done"),
                    finish("stop"),
                    usage_chunk(5_000),
                    sse_done(),
                ])
            })
            .await;
            let database = database();
            std::fs::write(
                database.with_file_name("settings.json"),
                json!({"compaction": {"auto": auto}}).to_string(),
            )
            .expect("settings");
            let project = database.with_file_name("project");
            std::fs::create_dir_all(&project).expect("project");
            std::fs::write(project.join("AGENTS.md"), "Keep it simple. ".repeat(100))
                .expect("rules");
            let (addr, _stop, _handle) = start_server(core_at(&mock, database.clone()).await).await;
            let mut client = connect(addr).await;
            let response = call(
                &mut client,
                1,
                json!({"id": 1, "method": "thread/start", "params": {"project": project}}),
            )
            .await;
            let thread = response["result"]["thread_id"].as_i64().expect("thread");
            name_thread(&mut client, thread).await;
            let ask = json!({"id": 2, "method": "thread/context", "params": {"thread_id": thread}});
            let before = call(&mut client, 2, ask.clone()).await["result"].clone();
            assert_eq!(before["rate"], "assumed", "{before}");

            client
                .1
                .write_json(
                    3,
                    &json!({"id": 3, "method": "turn/start",
                            "params": {"thread_id": thread, "prompt": "do the work"}}),
                )
                .await
                .expect("send");
            while next_message(&mut client, 3).await["event"] != "completed" {}

            let context = call(&mut client, 4, {
                let mut ask = ask;
                ask["id"] = json!(4);
                ask
            })
            .await["result"]
                .clone();
            assert_eq!(context["rate"], "measured", "{context}");
            assert_eq!(context["estimated"], true);
            assert_eq!(context["window"], 11_000);
            assert_eq!(
                context["compact_at"],
                if auto { json!(8_800) } else { Value::Null }
            );
            let parts = context["parts"].as_array().expect("parts");
            let tokens = |kind: &str| {
                parts
                    .iter()
                    .find(|part| part["kind"] == kind)
                    .and_then(|part| part["tokens"].as_u64())
                    .unwrap_or_else(|| panic!("{kind}: {context}"))
            };
            let used = context["used"].as_u64().expect("used");
            assert!(used.abs_diff(5_000) < 250, "{context}");
            assert_eq!(
                parts
                    .iter()
                    .map(|part| part["tokens"].as_u64().unwrap())
                    .sum::<u64>(),
                used
            );
            assert_eq!(context["free"], 11_000 - used);
            for kind in ["system_prompt", "tools", "memory", "messages", "state"] {
                assert!(tokens(kind) > 0, "{kind}: {context}");
            }
            assert_eq!(tokens("mcp_tools"), 0);
            assert_eq!(context["deferred"]["count"], 0);

            // A server started later has measured nothing itself.
            let (addr, _stop, _handle) = start_server(core_at(&mock, database).await).await;
            let mut client = connect(addr).await;
            let ask = json!({"id": 1, "method": "thread/context", "params": {"thread_id": thread}});
            let later = call(&mut client, 1, ask).await["result"].clone();
            assert_eq!(later["rate"], "measured", "{later}");
            assert!(
                later["used"].as_u64().expect("used").abs_diff(used) < 50,
                "{later}"
            );
        }
    })
    .await;
}
