use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use inocode_core::conversation::{Body, Message};
use inocode_core::store::Store;
use inocode_core::{Core, Llm, LlmConfig, ProviderKind};
use serde_json::{json, Value};
use support::*;

fn folder() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "inocode-stats-{}-{nanos}-{index}",
        std::process::id()
    ));
    std::fs::create_dir_all(&folder).expect("folder");
    folder
}

async fn core_and_store(mock: &MockApi) -> (Arc<Core>, Store) {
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
    let store = Store::open(folder().join("inocode.db"))
        .await
        .expect("store");
    (
        Arc::new(Core::with_llm(llm).with_store(store.clone())),
        store,
    )
}

fn finish(reason: &str) -> Vec<u8> {
    let payload = json!({ "choices": [{ "delta": {}, "finish_reason": reason }] });
    format!("data: {payload}\n\n").into_bytes()
}

fn usage_chunk() -> Vec<u8> {
    let payload =
        json!({ "choices": [], "usage": {"prompt_tokens": 1000, "completion_tokens": 5} });
    format!("data: {payload}\n\n").into_bytes()
}

fn shell_call(command: &str) -> Vec<u8> {
    let arguments = json!({ "command": command }).to_string();
    let payload = json!({ "choices": [{ "delta": { "tool_calls": [{
        "index": 0, "id": "call_1", "type": "function",
        "function": { "name": "shell", "arguments": arguments }
    }] } }] });
    format!("data: {payload}\n\n").into_bytes()
}

async fn text_mock() -> MockApi {
    start_mock(|request: &MockRequest| {
        if request.method == "GET" {
            return MockReply::status(404, "{}");
        }
        MockReply::stream(vec![
            sse_delta("hi"),
            usage_chunk(),
            finish("stop"),
            sse_done(),
        ])
    })
    .await
}

async fn thread(client: &mut Client) -> i64 {
    let response = call(client, 1, json!({"id": 1, "method": "thread/start"})).await;
    let thread = response["result"]["thread_id"].as_i64().expect("thread id");
    name_thread(client, thread).await;
    thread
}

async fn turn(client: &mut Client, id: u64, thread: i64, prompt: &str) {
    client
        .1
        .write_json(
            id,
            &json!({"id": id, "method": "turn/start",
                    "params": {"thread_id": thread, "prompt": prompt}}),
        )
        .await
        .expect("send");
    loop {
        let event = next_message(client, id).await;
        if matches!(
            event["event"].as_str(),
            Some("completed" | "failed" | "cancelled") | None
        ) {
            assert_eq!(event["event"], "completed", "{event}");
            return;
        }
    }
}

async fn ask(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    let answer = call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await;
    assert!(answer.get("error").is_none(), "{method}: {answer}");
    answer["result"].clone()
}

#[tokio::test]
async fn the_stats_and_team_screens_read_the_turns_of_a_thread() {
    with_timeout(async {
        let mock = text_mock().await;
        let (core, _store) = core_and_store(&mock).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = thread(&mut client).await;
        turn(&mut client, 2, thread, "first").await;
        turn(&mut client, 3, thread, "second").await;
        let id = thread.to_string();

        let turns = ask(
            &mut client,
            4,
            "stats/turns",
            json!({"threadId": id, "limit": 30}),
        )
        .await;
        let turns = turns["turns"].as_array().expect("turns");
        assert_eq!(turns.len(), 2, "{turns:?}");
        assert_eq!(turns[0]["requests"], 1);
        assert_eq!(turns[0]["outputTokens"], 5);
        assert_eq!(turns[1]["model"], "test-model");

        let summary = ask(
            &mut client,
            5,
            "stats/summary",
            json!({"days": 3, "model": null, "provider": null}),
        )
        .await;
        let model = &summary["models"][0];
        assert_eq!(model["model"], "test-model");
        assert_eq!(model["requests"], 2);
        assert_eq!(model["tokens"]["uncachedInput"], 2000);
        assert_eq!(model["tokens"]["output"], 10);
        assert_eq!(model["insufficient"], true);
        assert_eq!(model["quotaPerMillion"], Value::Null);
        assert_eq!(summary["quotaIsUpperBound"], false);

        let hourly = ask(
            &mut client,
            6,
            "stats/hourly",
            json!({"days": 3, "model": null}),
        )
        .await;
        assert_eq!(
            hourly["series"][0]["hours"].as_array().map(Vec::len),
            Some(24)
        );
        let daily = ask(&mut client, 7, "stats/daily", json!({"days": 14})).await;
        let days = daily["days"].as_array().expect("days");
        assert_eq!(days.len(), 14);
        assert_eq!(days[13]["requests"], 2, "{daily}");
        assert_eq!(days[13]["models"][0]["model"], "test-model");
        let estimate = ask(
            &mut client,
            8,
            "stats/estimate",
            json!({"model": "test-model", "days": 3,
                   "tokens": {"uncachedInput": 1000, "cachedInput": 0, "output": 10}}),
        )
        .await;
        assert_eq!(estimate["insufficient"], true);
        assert_eq!(estimate["primaryPercent"], Value::Null);

        let marked = ask(
            &mut client,
            9,
            "metrics/markFalsePositive",
            json!({"threadId": id, "source": "advisor"}),
        )
        .await;
        assert_eq!(marked, json!({}));
        let metrics = ask(
            &mut client,
            10,
            "metrics/summary",
            json!({"since": "2000-01-01T00:00:00Z"}),
        )
        .await;
        assert_eq!(metrics["counters"]["tokensIn"], 2000);
        assert_eq!(metrics["counters"]["tokensOut"], 10);
        assert_eq!(metrics["counters"]["falsePositives"], 1);
        assert_eq!(metrics["perThread"][0]["threadId"], id);
        let history = ask(
            &mut client,
            11,
            "metrics/history",
            json!({"since": "2000-01-01T00:00:00Z", "bucket": "day"}),
        )
        .await;
        assert_eq!(
            history["buckets"][0]["counters"]["tokensIn"], 2000,
            "{history}"
        );

        let second = ask(
            &mut client,
            12,
            "messages/resolve",
            json!({"threadId": id, "id": "#2.2", "maxChars": 1}),
        )
        .await;
        assert_eq!(second["turnNumber"], 2);
        assert_eq!(second["itemNumber"], 2);
        assert_eq!(second["role"], "assistant");
        assert_eq!(second["text"], "h");
        assert_eq!(second["truncated"], true);
        let again = ask(
            &mut client,
            13,
            "messages/resolve",
            json!({"threadId": id, "turnId": second["turnId"], "itemIndex": 0}),
        )
        .await;
        assert_eq!(
            (again["turnNumber"].clone(), again["itemNumber"].clone()),
            (json!(2), json!(2))
        );

        let compaction = ask(&mut client, 14, "compaction/state", json!({"threadId": id})).await;
        assert_eq!(compaction["consecutiveFailures"], 0);
        assert_eq!(compaction["breakerTripped"], false);
        assert_eq!(compaction["lastEvent"], Value::Null);
        let team = ask(&mut client, 15, "team/status", json!({"threadId": id})).await;
        assert_eq!(team, json!({"agents": [], "messages": []}));
        let mail = ask(
            &mut client,
            16,
            "messages/list",
            json!({"threadId": id, "limit": 200}),
        )
        .await;
        assert_eq!(mail["messages"], json!([]));
        let advisor = ask(&mut client, 17, "advisor/events", json!({"limit": 50})).await;
        assert_eq!(advisor["events"], json!([]));

        // The same from the command line.
        let command = |id: u64, text: &str| {
            json!({"id": id, "method": "command/run",
                   "params": {"thread_id": thread, "text": text}})
        };
        let ran = call(&mut client, 18, command(18, "/stats turns")).await;
        assert_eq!(
            ran["result"]["turns"].as_array().map(Vec::len),
            Some(2),
            "{ran}"
        );
        let ran = call(&mut client, 19, command(19, "/team")).await;
        assert_eq!(ran["result"]["agents"], json!([]), "{ran}");
        let ran = call(&mut client, 20, command(20, "/team resolve #1.2")).await;
        assert_eq!(ran["result"]["text"], "hi", "{ran}");
        let ran = call(&mut client, 21, command(21, "/team false-positive")).await;
        assert_eq!(ran["result"]["marked"], true, "{ran}");
        let ran = call(
            &mut client,
            22,
            command(22, "/stats estimate test-model 10 0 1"),
        )
        .await;
        assert_eq!(ran["result"]["insufficient"], true, "{ran}");
        let ran = call(&mut client, 23, command(23, "/team history day 7")).await;
        assert!(ran["result"]["buckets"].is_array(), "{ran}");
        let ran = call(&mut client, 24, command(24, "/stats 7")).await;
        assert!(ran["result"]["models"].is_array(), "{ran}");

        let refused = call(
            &mut client,
            25,
            json!({"id": 25, "method": "stats/turns", "params": {"threadId": "thr_x"}}),
        )
        .await;
        assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
    })
    .await;
}

#[tokio::test]
async fn a_rule_stop_is_told_to_those_watching_the_thread() {
    with_timeout(async {
        let step = AtomicUsize::new(0);
        let mock = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return MockReply::status(404, "{}");
            }
            match step.fetch_add(1, Ordering::SeqCst) {
                0 => MockReply::stream(vec![
                    shell_call("npm install"),
                    finish("tool_calls"),
                    sse_done(),
                ]),
                _ => MockReply::stream(vec![sse_delta("ok"), finish("stop"), sse_done()]),
            }
        })
        .await;
        let (core, store) = core_and_store(&mock).await;
        let rule = store
            .add_rule(None, "Never run npm install.")
            .await
            .expect("rule");
        store
            .propose_enforcement(
                rule,
                inocode_core::rules::Enforcement {
                    tool: "shell".to_string(),
                    patterns: vec!["npm install".to_string()],
                    action: inocode_core::rules::Action::Block,
                },
            )
            .await
            .expect("propose");
        store.approve_enforcement(rule).await.expect("approve");
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        let thread = thread(&mut client).await;
        watcher
            .1
            .write_json(
                5,
                &json!({"id": 5, "method": "thread/subscribe", "params": {"thread_id": thread}}),
            )
            .await
            .expect("subscribe");
        assert_eq!(next_message(&mut watcher, 5).await["event"], "started");
        assert_eq!(next_message(&mut watcher, 5).await["status"], "idle");

        turn(&mut client, 2, thread, "install").await;
        let fired = loop {
            let event = next_message(&mut watcher, 5).await;
            if event["event"] == "guard_fired" {
                break event;
            }
        };
        let params = &fired["params"];
        assert_eq!(params["threadId"], thread.to_string());
        assert_eq!(params["toolUseId"], "call_1");
        assert_eq!(params["tool"], "shell");
        assert_eq!(params["target"], "npm install");
        assert_eq!(params["result"], "blocked");
        assert_eq!(params["ruleId"], rule.0.to_string());
        assert!(
            !params["ruleTitle"].as_str().unwrap_or_default().is_empty(),
            "{fired}"
        );
    })
    .await;
}

#[tokio::test]
async fn large_tool_outputs_are_listed_and_read() {
    with_timeout(async {
        let mock = text_mock().await;
        let (core, store) = core_and_store(&mock).await;
        let session = store.start_session(None, "t").await.expect("session");
        store
            .append(
                session,
                vec![Message {
                    id: "r".into(),
                    body: Body::ToolResult {
                        call_id: "call_9".into(),
                        name: "shell".into(),
                        content: "x".repeat(20_000),
                        is_error: false,
                        images: Vec::new(),
                    },
                }],
            )
            .await
            .expect("append");
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;

        let listed = ask(&mut client, 2, "toolOutput/list", json!({"limit": 50})).await;
        let item = &listed["items"][0];
        assert_eq!(item["bytes"], 20_000, "{listed}");
        assert_eq!(item["tool"], "shell");
        assert_eq!(item["callId"], "call_9");
        assert_eq!(item["threadId"], session.0.to_string());
        let read = ask(
            &mut client,
            3,
            "toolOutput/read",
            json!({"id": item["id"], "limit": 100}),
        )
        .await;
        assert_eq!(read["text"].as_str().map(str::len), Some(100));
        assert_eq!(read["truncated"], true);
        assert_eq!(read["bytes"], 20_000);
    })
    .await;
}

/// `seconds` since the epoch as an RFC 3339 time in UTC.
fn utc(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[tokio::test]
async fn codex_history_seeds_the_share_of_the_windows_and_reports_its_progress() {
    with_timeout(async {
        let mock = text_mock().await;
        let (core, _store) = core_and_store(&mock).await;
        let codex = folder().join(".codex");
        let file = codex.join("sessions/2026/12/01/rollout-2026-12-01-a.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).expect("folder");
        // Every answer of 100,000 input tokens shows in
        // the next one's five-hour window as one percent more.
        let start = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs() as i64
            - 2 * 3_600;
        let mut lines = vec![json!({"type": "turn_context", "payload": {"model": "gpt-x"}})];
        for i in 0..20i64 {
            let at = utc(start + i * 60);
            lines.push(json!({"timestamp": at, "type": "event_msg", "payload": {
                "type": "token_count",
                "info": {"total_token_usage": {"total_tokens": (i + 1) * 100_000},
                         "last_token_usage": {"input_tokens": 100_000, "cached_input_tokens": 0,
                                              "output_tokens": 0}},
                "rate_limits": {
                    "primary": {"used_percent": i as f64, "window_minutes": 300,
                                "resets_at": start + 18_000},
                    "secondary": {"used_percent": 3.0, "window_minutes": 10080,
                                  "resets_at": start + 600_000}}}}));
        }
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&file, &text).expect("write");
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        watcher
            .1
            .write_json(5, &json!({"id": 5, "method": "thread/status/subscribe"}))
            .await
            .expect("subscribe");
        assert_eq!(next_message(&mut watcher, 5).await["event"], "started");

        let job = ask(
            &mut client,
            2,
            "stats/seedFromCodexHistory",
            json!({"path": codex.to_string_lossy()}),
        )
        .await;
        let job = job["jobId"].as_str().expect("job").to_string();
        let done = loop {
            let event = next_message(&mut watcher, 5).await;
            if event["event"] == "stats_seedProgress" && event["params"]["done"] == true {
                break event;
            }
        };
        assert_eq!(done["params"]["jobId"], job);
        assert_eq!(done["params"]["samplesAdded"], 20, "{done}");
        assert_eq!(std::fs::read_to_string(&file).expect("kept"), text);

        let estimate = ask(
            &mut client,
            3,
            "stats/estimate",
            json!({"model": "gpt-x", "days": 3,
                   "tokens": {"uncachedInput": 100_000, "cachedInput": 0, "output": 0}}),
        )
        .await;
        assert_eq!(estimate["insufficient"], false, "{estimate}");
        assert_eq!(estimate["primaryPercent"], 1.0, "{estimate}");
        assert_eq!(estimate["secondaryPercent"], Value::Null);
        assert_eq!(estimate["upperBound"], true);
        let summary = ask(&mut client, 4, "stats/summary", json!({"days": 3})).await;
        let model = &summary["models"][0];
        assert_eq!(model["model"], "gpt-x");
        assert_eq!(model["insufficient"], false);
        assert_eq!(
            model["quotaPerMillion"]["uncachedInput"]["primaryPercent"], 10.0,
            "{summary}"
        );
        assert_eq!(model["quotaUsed"]["primaryPercent"], 19.0, "{summary}");
        assert_eq!(summary["quotaIsUpperBound"], true);

        // Seeding again replaces what the first seed kept.
        let thread = thread(&mut client).await;
        let ran = call(
            &mut client,
            6,
            json!({"id": 6, "method": "command/run",
                   "params": {"thread_id": thread,
                              "text": format!("/stats seed {}", codex.to_string_lossy())}}),
        )
        .await;
        assert_eq!(ran["result"]["samplesAdded"], 20, "{ran}");
        let summary = ask(&mut client, 7, "stats/summary", json!({"days": 3})).await;
        assert_eq!(summary["models"][0]["requests"], 20, "{summary}");
    })
    .await;
}
