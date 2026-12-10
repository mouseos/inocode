//! The company over real TCP with mock providers: members and allow lists
//! over the protocol, `delegate` to a member that edits a file, `review` by
//! a member of another vendor, refusals of what is not allowed, the token
//! budget, and when delegated tasks run at the same time
//! (docs/evidence/company.md).

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use inocode_core::store::Store;
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// A folder of its own for each test, with a project folder inside.
fn folder() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-company-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("project")).expect("folder");
    folder
}

/// The lead runs on `lead` (an OpenAI model), the member `coder` on
/// `member` (an Anthropic model), the strict reviewer `doubter` on
/// `reviewer` (a GLM model); `same` is a strict reviewer of the lead's own
/// vendor. All four are allowed by default.
fn settings(lead: &MockApi, member: &MockApi, reviewer: &MockApi) -> Value {
    json!({
        "language": "Japanese",
        "providers": {
            "mock": {"kind": "openai", "base_url": lead.base_url, "default_model": "gpt-lead"},
            "second": {"kind": "openai", "base_url": member.base_url, "default_model": "claude-member"},
            "listed": {"kind": "openai", "base_url": reviewer.base_url, "default_model": "glm-reviewer"}
        },
        "default": {"provider": "mock"},
        "members": [
            {"name": "coder", "provider": "second", "model": "claude-member", "role": "implements simple logic"},
            {"name": "doubter", "provider": "listed", "model": "glm-reviewer",
             "role": "always doubts other vendors' code; strict reviewer"},
            {"name": "same", "provider": "mock", "model": "gpt-other", "role": "strict reviewer"}
        ],
        "allow": {"default": ["coder", "doubter", "same"]}
    })
}

async fn core_with(folder: &std::path::Path, settings: Value) -> Arc<Core> {
    isolate_home();
    std::fs::write(folder.join("settings.json"), settings.to_string()).expect("settings");
    let credentials = folder.join("auth.json");
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    let mut store = inocode_core::oauth::Store::load(credentials.clone()).expect("credentials");
    for id in ["mock", "second", "listed"] {
        store
            .update(&inocode_core::settings::api_key_name(id), |credential| {
                credential.api_key = Some("test-key".into())
            })
            .expect("key");
    }
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    Arc::new(Core::new().with_store(store).with_credentials(credentials))
}

fn finish(reason: &str) -> Vec<u8> {
    let payload = json!({ "choices": [{ "delta": {}, "finish_reason": reason }] });
    format!("data: {payload}\n\n").into_bytes()
}

fn call_chunk(id: &str, name: &str, arguments: &Value) -> Vec<u8> {
    call_chunk_at(0, id, name, arguments)
}

fn call_chunk_at(index: usize, id: &str, name: &str, arguments: &Value) -> Vec<u8> {
    let payload = json!({ "choices": [{ "delta": { "tool_calls": [{
        "index": index, "id": id, "type": "function",
        "function": { "name": name, "arguments": arguments.to_string() }
    }] } }] });
    format!("data: {payload}\n\n").into_bytes()
}

fn tool_turn(id: &str, name: &str, arguments: Value) -> Vec<Vec<u8>> {
    vec![
        call_chunk(id, name, &arguments),
        finish("tool_calls"),
        sse_done(),
    ]
}

fn text_turn(text: &str) -> Vec<Vec<u8>> {
    vec![sse_delta(text), finish("stop"), sse_done()]
}

fn usage_chunk(input: u64) -> Vec<u8> {
    let payload =
        json!({ "choices": [], "usage": {"prompt_tokens": input, "completion_tokens": 5} });
    format!("data: {payload}\n\n").into_bytes()
}

/// A mock that answers its chat requests with `replies` in order, then
/// with a plain "done", each after `delay`; model discovery gets 404.
async fn scripted_after(replies: Vec<Vec<Vec<u8>>>, delay: Duration) -> MockApi {
    let count = AtomicUsize::new(0);
    start_mock(move |request: &MockRequest| {
        if request.method == "GET" {
            return MockReply::status(404, "{}");
        }
        let index = count.fetch_add(1, Ordering::SeqCst);
        MockReply::stream(
            replies
                .get(index)
                .cloned()
                .unwrap_or_else(|| text_turn("done")),
        )
        .with_head_delay(delay)
    })
    .await
}

async fn scripted(replies: Vec<Vec<Vec<u8>>>) -> MockApi {
    scripted_after(replies, Duration::ZERO).await
}

fn chats(mock: &MockApi) -> Vec<MockRequest> {
    mock.requests()
        .into_iter()
        .filter(|request| request.method == "POST")
        .collect()
}

fn tool_names(request: &MockRequest) -> Vec<String> {
    request.body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_string))
        .collect()
}

async fn project_thread(client: &mut Client, project: &std::path::Path) -> i64 {
    let response = call(
        client,
        1,
        json!({"id": 1, "method": "thread/start",
               "params": {"project": project.to_string_lossy()}}),
    )
    .await;
    let thread = response["result"]["thread_id"].as_i64().expect("thread");
    name_thread(client, thread).await;
    thread
}

async fn turn(client: &mut Client, id: u64, thread: i64, prompt: &str) -> Vec<Value> {
    client
        .1
        .write_json(
            id,
            &json!({"id": id, "method": "turn/start",
                    "params": {"thread_id": thread, "prompt": prompt}}),
        )
        .await
        .expect("send");
    let mut events = Vec::new();
    loop {
        let event = next_message(client, id).await;
        let kind = event["event"].as_str().unwrap_or_default().to_string();
        events.push(event);
        if matches!(kind.as_str(), "completed" | "failed" | "cancelled") {
            return events;
        }
    }
}

fn tool_results(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["message"]["message"]["body"]["role"] == "tool_result")
        .map(|event| {
            event["message"]["message"]["body"]["content"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
}

#[tokio::test]
async fn an_agent_file_of_the_project_is_a_member_with_only_its_tools() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let agents = project.join(".claude").join("agents");
        std::fs::create_dir_all(&agents).expect("agents");
        std::fs::write(
            agents.join("scout.md"),
            "---
name: scout
description: reads code and reports
tools: Read
             provider: second
model: claude-scout
---
Only read; never write.
",
        )
        .expect("agent file");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "scout", "task": "Look at a.txt."}),
            ),
            text_turn("all done"),
        ])
        .await;
        let member = scripted(vec![
            tool_turn("w1", "write", json!({"path": "a.txt", "content": "x"})),
            text_turn("Read only."),
        ])
        .await;
        let unused = scripted(Vec::new()).await;
        let mut settings = settings(&lead, &member, &unused);
        // No member of the settings is allowed: the agent file needs no
        // allow list.
        settings["allow"] = json!({"default": []});
        let core = core_with(&folder, settings).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "look at a.txt").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert!(
            results[0].starts_with("member scout (second/claude-scout), thread "),
            "{results:?}"
        );
        assert!(!project.join("a.txt").exists());
        let tools = chats(&lead)[0].body["tools"].to_string();
        assert!(
            tools.contains("scout | reads code and reports | second/claude-scout"),
            "{tools}"
        );
        let member_chats = chats(&member);
        assert_eq!(member_chats[0].body["model"], "claude-scout");
        assert_eq!(tool_names(&member_chats[0]), ["read"]);
        let sent = member_chats[0].body["messages"].to_string();
        assert!(sent.contains("Only read; never write."), "{sent}");
        let refused = member_chats[1].body["messages"].to_string();
        assert!(
            refused.contains("does not list the tool write"),
            "{refused}"
        );
        assert!(chats(&unused).is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_debate_goes_back_and_forth_until_one_accepts_the_other_design() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn("b1", "debate", json!({"question": "How should tokens expire?"})),
            text_turn("simplest first.\nDesign:\nplan A: tokens never expire\nVERDICT: CHANGES"),
            text_turn("right, a day.\nDesign:\nplan B: tokens expire after a day\nVERDICT: AGREE"),
            text_turn("We agreed on plan B."),
        ])
        .await;
        let member = scripted(vec![]).await;
        let reviewer = scripted(vec![text_turn(
            "plan A lets a stolen token work forever. why never?\nDesign:\nplan B: tokens expire after a day\nVERDICT: CHANGES",
        )])
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "design token expiry").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert_eq!(results.len(), 1, "{results:?}");
        let debated = &results[0];
        // The member of another vendor answered the lead's first design,
        // and the lead accepted the member's design unchanged.
        assert!(
            debated.starts_with("the lead agent ("),
            "{debated}"
        );
        assert!(
            debated.contains("accepted the design by doubter (listed/glm-reviewer) unchanged at turn 2"),
            "{debated}"
        );
        assert!(debated.contains("The talk:\n#1 the lead agent ("), "{debated}");
        assert!(debated.contains("): simplest first.\n"), "{debated}");
        assert!(
            debated.contains("doubter (listed/glm-reviewer): plan A lets a stolen token work forever. why never?"),
            "{debated}"
        );
        assert!(
            debated.ends_with("Agreed design:\nplan B: tokens expire after a day"),
            "{debated}"
        );
        // Each speech is shown with who speaks, before its steps.
        let speakers: Vec<String> = events
            .iter()
            .filter(|event| event["event"] == "helper")
            .map(|event| &event["result"]["step"])
            .filter(|step| step["kind"] == "speaker")
            .map(|step| format!("{} {}", step["turn"], step["name"].as_str().unwrap_or("")))
            .collect();
        assert_eq!(speakers.len(), 3, "{speakers:?}");
        assert!(speakers[0].starts_with("0 the lead agent ("), "{speakers:?}");
        assert_eq!(speakers[1], "1 doubter (listed/glm-reviewer)", "{speakers:?}");
        assert!(speakers[2].starts_with("2 the lead agent ("), "{speakers:?}");
        // The member was shown the lead's design to answer.
        let sent = chats(&reviewer)[0].body["messages"].to_string();
        assert!(sent.contains("plan A: tokens never expire"), "{sent}");
        assert!(sent.contains("simplest first."), "{sent}");
        // A debater can check facts in the project and on the web.
        let tools = chats(&reviewer)[0].body["tools"].to_string();
        for name in ["\"find\"", "\"read\"", "\"search\"", "\"fetch\""] {
            assert!(tools.contains(name), "{name} {tools}");
        }
        assert!(!tools.contains("\"edit\""), "{tools}");
        // The lead is told whom it may debate with and who is picked without a name.
        let debate = chats(&lead)[0].body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tool| tool["function"]["name"] == "debate")
            .map(|tool| tool["function"]["description"].to_string())
            .expect("debate tool");
        assert!(debate.contains("Without member, the harness picks"), "{debate}");
        assert!(
            debate.contains("- doubter | always doubts other vendors' code; strict reviewer | listed/glm-reviewer | vendor "),
            "{debate}"
        );
        // The lead answered seeing what the member said, not only its design.
        let sent = chats(&lead)[2].body["messages"].to_string();
        assert!(sent.contains("why never?"), "{sent}");
    })
    .await;
}

#[tokio::test]
async fn a_debater_near_its_input_limit_starts_over_from_the_short_talk() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "b1",
                "debate",
                json!({"question": "How should tokens expire?"}),
            ),
            text_turn("Design:\nplan A: tokens never expire\nVERDICT: CHANGES"),
            text_turn("Design:\nplan C: tokens expire after an hour\nVERDICT: CHANGES"),
            text_turn("We agreed on plan C."),
        ])
        .await;
        let member = scripted(vec![]).await;
        let long = "a stolen token works forever. ".repeat(100);
        let replies = [
            text_turn(&format!("{long}\nDesign:\nplan B: a day\nVERDICT: CHANGES")),
            text_turn("VERDICT: AGREE"),
        ];
        let answered = AtomicUsize::new(0);
        let reviewer = start_mock(move |request: &MockRequest| {
            if request.method == "GET" {
                return MockReply::status(
                    200,
                    &json!({"data": [{"id": "glm-reviewer", "context_window": 1000}]}).to_string(),
                );
            }
            let index = answered.fetch_add(1, Ordering::SeqCst);
            MockReply::stream(
                replies
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| text_turn("done")),
            )
        })
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "design token expiry").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert!(
            results[0].contains("accepted the design by the lead agent ("),
            "{results:?}"
        );
        // Its first speech and answer filled most of 1000 tokens, so the
        // second speech is one message from the short talk.
        let chats = chats(&reviewer);
        assert_eq!(chats.len(), 2, "{chats:?}");
        let messages = chats[1].body["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 2, "{messages:?}");
        let sent = messages[1]["content"].to_string();
        assert!(
            sent.contains("Your earlier messages were dropped"),
            "{sent}"
        );
        assert!(
            sent.contains("#2 doubter (listed/glm-reviewer): "),
            "{sent}"
        );
        assert!(sent.contains("Your last design:\\nplan B: a day"), "{sent}");
        assert!(
            sent.contains("plan C: tokens expire after an hour"),
            "{sent}"
        );
        assert!(!sent.contains(&long), "{sent}");
    })
    .await;
}

#[tokio::test]
async fn a_debate_pauses_for_what_a_debater_asks_the_lead_to_run_and_goes_on_with_the_report() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn("b1", "debate", json!({"question": "Why does test.cpp not build?"})),
            text_turn("Design:\nplan A: add the include\nVERDICT: CHANGES"),
            tool_turn(
                "b2",
                "debate",
                json!({"resume": "debate-1", "results": "ran g++ test.cpp: test.cpp:1: unknown type name"}),
            ),
            text_turn("the build shows line 1.\nDesign:\nplan B: fix line 1\nVERDICT: AGREE"),
            text_turn("We agreed on plan B."),
        ])
        .await;
        let member = scripted(vec![]).await;
        let reviewer = scripted(vec![text_turn(
            "line 1 looks wrong.\nRequests:\n- run g++ test.cpp\nDesign:\nplan B: fix line 1\nVERDICT: CHANGES",
        )])
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "fix the build").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert_eq!(results.len(), 2, "{results:?}");
        // The member's request paused the debate and went to the lead.
        assert!(results[0].starts_with("The debate is paused after turn 1: doubter"), "{}", results[0]);
        assert!(results[0].contains("run g++ test.cpp"), "{}", results[0]);
        assert!(results[0].contains("resume \"debate-1\""), "{}", results[0]);
        // Resumed with the lead's report, the lead accepted the member's design.
        assert!(
            results[1].contains("accepted the design by doubter (listed/glm-reviewer) unchanged at turn 2"),
            "{}",
            results[1]
        );
        assert!(results[1].contains("on what was asked: ran g++ test.cpp"), "{}", results[1]);
        assert!(results[1].ends_with("Agreed design:\nplan B: fix line 1"), "{}", results[1]);
        // The next speaker saw the report.
        let sent = chats(&lead)[3].body["messages"].to_string();
        assert!(sent.contains("unknown type name"), "{sent}");
    })
    .await;
}

#[tokio::test]
async fn a_long_debate_pauses_for_the_lead_to_go_on_or_narrow_it_once() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let say = |design: &str| text_turn(&format!("Design:\n{design}\nVERDICT: CHANGES"));
        let lead = scripted(vec![
            tool_turn("b1", "debate", json!({"question": "Which cache?"})),
            say("lru 1"),
            say("lru 2"),
            say("lru 3"),
            tool_turn("b2", "debate", json!({"resume": "debate-1"})),
            say("lru 4"),
            say("lru 5"),
            tool_turn(
                "b3",
                "debate",
                json!({"narrows": "debate-2", "question": "Only: evict by size or by count?"}),
            ),
            say("by size 1"),
            say("by size 2"),
            say("by size 3"),
            tool_turn(
                "b4",
                "debate",
                json!({"narrows": "debate-3", "question": "again"}),
            ),
            text_turn("No agreement; I pick by size."),
        ])
        .await;
        let member = scripted(vec![]).await;
        let reviewer = scripted(vec![
            say("ttl 1"),
            say("ttl 2"),
            say("ttl 3"),
            say("ttl 4"),
            say("by count 1"),
            say("by count 2"),
        ])
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "choose a cache").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert_eq!(results.len(), 4, "{results:?}");
        // After four turns past the first proposal the lead judges progress.
        assert!(
            results[0].starts_with("The debate is paused after turn 4 without agreement."),
            "{}",
            results[0]
        );
        assert!(results[0].contains("resume \"debate-1\""), "{}", results[0]);
        assert!(
            results[0].contains("narrows \"debate-1\""),
            "{}",
            results[0]
        );
        assert!(
            results[0].contains("The last design by doubter (listed/glm-reviewer):\nttl 2"),
            "{}",
            results[0]
        );
        // Going on adds no report line, and pauses again four turns later.
        assert!(
            results[1].starts_with("The debate is paused after turn 8 without agreement."),
            "{}",
            results[1]
        );
        assert!(!results[1].contains("on what was asked"), "{}", results[1]);
        // The second pause gives only the talk since the first.
        assert!(
            results[1].contains("The talk since the last pause (#1 to #5 are in the earlier answers of this debate):\n#6 "),
            "{}",
            results[1]
        );
        assert!(!results[1].contains("\n#5 "), "{}", results[1]);
        assert!(results[2].contains("The talk:\n#1 the lead agent ("), "{}", results[2]);
        // The narrowed debate starts over with the same member, and cannot be narrowed again.
        assert!(
            results[2].starts_with("The debate is paused after turn 4 without agreement."),
            "{}",
            results[2]
        );
        assert!(
            results[2].contains("It was narrowed once already."),
            "{}",
            results[2]
        );
        assert!(!results[2].contains("narrows \""), "{}", results[2]);
        assert!(
            results[3].starts_with("Not run: debate-3 already narrowed a debate once."),
            "{}",
            results[3]
        );
        let sent = chats(&reviewer)[4].body["messages"].to_string();
        assert!(sent.contains("Only: evict by size or by count?"), "{sent}");
        assert!(!sent.contains("ttl 4"), "{sent}");
    })
    .await;
}

#[tokio::test]
async fn what_the_person_says_to_a_running_debate_joins_the_talk_before_the_next_speech() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn("b1", "debate", json!({"question": "Where to keep sessions?"})),
            text_turn("Design:\nkeep sessions in memory\nVERDICT: CHANGES"),
            text_turn("the person wants Redis.\nDesign:\nkeep sessions in Redis\nVERDICT: AGREE"),
            text_turn("We agreed on Redis."),
        ])
        .await;
        let member = scripted(vec![]).await;
        // The member speaks slowly, so the person can speak meanwhile.
        let reviewer = scripted_after(
            vec![text_turn("memory is lost on restart.\nDesign:\nkeep sessions in Redis\nVERDICT: CHANGES")],
            Duration::from_millis(800),
        )
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let mut other = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let early = call(
            &mut other,
            3,
            json!({"id": 3, "method": "debate/say",
                   "params": {"thread_id": thread, "prompt": "too early"}}),
        )
        .await;
        assert_eq!(early["result"]["accepted"], false, "{early}");

        client
            .1
            .write_json(
                2,
                &json!({"id": 2, "method": "turn/start",
                        "params": {"thread_id": thread, "prompt": "design sessions"}}),
            )
            .await
            .expect("send");
        let mut events = Vec::new();
        loop {
            let event = next_message(&mut client, 2).await;
            let member_speaks = event["event"] == "helper"
                && event["result"]["step"]["kind"] == "speaker"
                && event["result"]["step"]["turn"] == 1;
            events.push(event);
            if member_speaks {
                break;
            }
        }
        let said = call(
            &mut other,
            4,
            json!({"id": 4, "method": "debate/say",
                   "params": {"thread_id": thread, "prompt": "use Redis, we already run it", "reply_to": 1}}),
        )
        .await;
        assert_eq!(said["result"]["accepted"], true, "{said}");
        loop {
            let event = next_message(&mut client, 2).await;
            let kind = event["event"].as_str().unwrap_or_default().to_string();
            events.push(event);
            if matches!(kind.as_str(), "completed" | "failed" | "cancelled") {
                break;
            }
        }
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        // The next speaker saw what the person said, after the member's speech.
        let messages = &chats(&lead)[2].body["messages"];
        let sent: String = messages
            .as_array()
            .expect("messages")
            .iter()
            .map(|message| message["content"].as_str().unwrap_or_default())
            .collect();
        let member_at = sent.find("memory is lost on restart.").expect("the member's speech");
        let person_at = sent
            .find("#3 the person, replying to #1 (\"(only a design)\"): use Redis, we already run it")
            .unwrap_or_else(|| panic!("the person's reply, by number: {sent}"));
        assert!(member_at < person_at, "{sent}");
        let results = tool_results(&events);
        assert!(results[0].contains("#2 doubter (listed/glm-reviewer): memory is lost on restart."), "{}", results[0]);
        assert!(results[0].contains("replying to #1"), "{}", results[0]);

        let late = call(
            &mut other,
            5,
            json!({"id": 5, "method": "debate/say",
                   "params": {"thread_id": thread, "prompt": "too late"}}),
        )
        .await;
        assert_eq!(late["result"]["accepted"], false, "{late}");
    })
    .await;
}

/// A debate on tabs where the member's answers are `reviewer_replies`;
/// returns the debate tool's result and the member's chat requests.
async fn debate_with_member(reviewer_replies: Vec<Vec<Vec<u8>>>) -> (String, usize) {
    let folder = folder();
    let project = folder.join("project");
    let lead = scripted(vec![
        tool_turn("b1", "debate", json!({"question": "Tabs or spaces?"})),
        text_turn(
            "Design:
tabs
VERDICT: CHANGES",
        ),
        text_turn("Tabs then."),
    ])
    .await;
    let member = scripted(vec![]).await;
    let reviewer = scripted(reviewer_replies).await;
    let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
    let (addr, _stop, _handle) = start_server(core).await;
    let mut client = connect(addr).await;
    let thread = project_thread(&mut client, &project).await;
    let events = turn(&mut client, 2, thread, "choose indentation").await;
    assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
    let results = tool_results(&events);
    assert_eq!(results.len(), 1, "{results:?}");
    (results[0].clone(), chats(&reviewer).len())
}

#[tokio::test]
async fn a_debater_whose_answer_breaks_off_is_asked_once_more() {
    with_timeout(async {
        // A stream without its end is an answer that broke off.
        let broken = vec![sse_delta("half an answer")];
        let (result, asked) = debate_with_member(vec![
            broken.clone(),
            text_turn(
                "fine.
Design:
tabs
VERDICT: AGREE",
            ),
        ])
        .await;
        assert!(
            result.contains("accepted the design by the lead agent"),
            "{result}"
        );
        assert_eq!(asked, 2);

        let (result, asked) = debate_with_member(vec![broken.clone(), broken]).await;
        assert!(
            result.starts_with("The debate stopped at turn 1: doubter"),
            "{result}"
        );
        assert_eq!(asked, 2);
    })
    .await;
}

#[tokio::test]
async fn a_debate_stops_when_both_say_more_talk_will_not_bring_agreement() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn("b1", "debate", json!({"question": "Tabs or spaces?"})),
            text_turn("Design:\ntabs\nVERDICT: CHANGES"),
            text_turn("same points again.\nDesign:\ntabs\nVERDICT: STUCK"),
            text_turn("We could not agree."),
        ])
        .await;
        let member = scripted(vec![]).await;
        let reviewer = scripted(vec![
            text_turn("spaces render the same everywhere.\nDesign:\nspaces\nVERDICT: STUCK"),
            text_turn("must not be asked again"),
        ])
        .await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "choose indentation").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert_eq!(results.len(), 1, "{results:?}");
        let stopped = &results[0];
        // The member said it first; the lead said it right after.
        assert!(
            stopped.starts_with("No agreement: both said at turn 2"),
            "{stopped}"
        );
        assert!(
            stopped.contains("The last design by the lead agent (gpt-lead):\ntabs"),
            "{stopped}"
        );
        assert!(
            stopped.ends_with("The last design by doubter (listed/glm-reviewer):\nspaces"),
            "{stopped}"
        );
        // The lead was told the member said it was stuck.
        let sent = chats(&lead)[2].body["messages"].to_string();
        assert!(
            sent.contains("says more talk will not bring agreement"),
            "{sent}"
        );
        assert_eq!(chats(&reviewer).len(), 1);
    })
    .await;
}

#[tokio::test]
async fn a_delegated_member_edits_a_file_and_a_member_of_another_vendor_reviews() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "coder", "task": "Write hello into b.txt.", "files": ["b.txt"]}),
            ),
            tool_turn("r1", "review", json!({"what": "b.txt, written for the person"})),
            text_turn("all done"),
        ])
        .await;
        let member = scripted(vec![
            tool_turn("w1", "write", json!({"path": "b.txt", "content": "hello\n"})),
            text_turn("Wrote b.txt."),
        ])
        .await;
        let reviewer = scripted(vec![text_turn("No findings.")]).await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "put hello in b.txt").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        assert_eq!(
            std::fs::read_to_string(project.join("b.txt")).expect("written"),
            "hello\n"
        );
        let results = tool_results(&events);
        assert_eq!(results.len(), 2, "{results:?}");
        let delegated = &results[0];
        assert!(
            delegated.starts_with("member coder (second/claude-member), thread "),
            "{delegated}"
        );
        assert!(delegated.contains(": completed\n"), "{delegated}");
        assert!(delegated.contains("\nedited: b.txt\n"), "{delegated}");
        assert!(delegated.ends_with("report:\nWrote b.txt."), "{delegated}");
        // The review went to the strict member of another vendor than the
        // lead's (openai), not to the strict one of its own vendor.
        let reviewed = &results[1];
        assert!(
            reviewed.starts_with("reviewer doubter (listed/glm-reviewer, vendor zai):"),
            "{reviewed}"
        );
        assert!(reviewed.ends_with("No findings."), "{reviewed}");

        // The lead was offered both tools, with the members named.
        let lead_chats = chats(&lead);
        let offered = tool_names(&lead_chats[0]);
        assert!(offered.contains(&"delegate".to_string()) && offered.contains(&"review".to_string()));
        let tools = lead_chats[0].body["tools"].to_string();
        assert!(tools.contains("coder | implements simple logic | second/claude-member | vendor anthropic"), "{tools}");
        // The member worked on its own model with the same tools as the
        // lead, without delegate or ask, and saw only the task.
        let member_chats = chats(&member);
        assert_eq!(member_chats.len(), 2);
        assert_eq!(member_chats[0].body["model"], "claude-member");
        let tools = tool_names(&member_chats[0]);
        for name in ["read", "edit", "write", "shell", "review"] {
            assert!(tools.contains(&name.to_string()), "{name} in {tools:?}");
        }
        assert!(!tools.contains(&"delegate".to_string()) && !tools.contains(&"ask".to_string()));
        let sent = member_chats[0].body["messages"].to_string();
        assert!(sent.contains("Task from the lead agent for you, the member coder. Your role: implements simple logic"), "{sent}");
        assert!(sent.contains("Write hello into b.txt."), "{sent}");
        // The person's request comes as theirs, the lead's task as not.
        assert!(sent.contains("[command file] /delegate put hello in b.txt\\nTask from"), "{sent}");
        // The reviewer only reads, with its own instructions.
        let review = &chats(&reviewer)[0];
        assert_eq!(tool_names(review), ["find", "read"]);
        assert!(review.body["messages"][0]["content"]
            .as_str()
            .is_some_and(|text| text.starts_with("You review another coding agent's work")));
        let asked = review.body["messages"][1]["content"].as_str().unwrap();
        assert!(asked.starts_with("Your role: always doubts other vendors' code; strict reviewer"), "{asked}");
        assert!(asked.contains("Work by the lead agent (gpt-lead) to review:\nb.txt, written for the person"), "{asked}");

        // The member's thread is kept and linked to the lead's.
        let listed = call(
            &mut client,
            3,
            json!({"id": 3, "method": "command/run",
                   "params": {"thread_id": thread, "text": "/members"}}),
        )
        .await;
        let delegated = &listed["result"]["delegated"][0];
        assert_eq!(delegated["member"], "coder");
        let child = delegated["thread_id"].as_i64().expect("thread");
        assert!(results[0].contains(&format!("thread {child}: completed")));
        let read = request(&mut client, 4, "thread/read", json!({"thread_id": child})).await;
        let messages = read["result"]["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 4, "{read}");
        // `/profiles` is the same command.
        let aliased = call(
            &mut client,
            5,
            json!({"id": 5, "method": "command/run",
                   "params": {"thread_id": thread, "text": "/profiles"}}),
        )
        .await;
        assert_eq!(aliased["result"]["members"].as_array().map(Vec::len), Some(3));
        // The lead's usage counts the member's and the reviewer's requests.
        assert_eq!(events.last().unwrap()["usage"]["requests"], 6);
    })
    .await;
}

#[tokio::test]
async fn reviews_the_member_had_done_come_back_with_its_report() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "coder", "task": "Write hello into b.txt.", "files": ["b.txt"]}),
            ),
            text_turn("all done"),
        ])
        .await;
        let member = scripted(vec![
            tool_turn(
                "w1",
                "write",
                json!({"path": "b.txt", "content": "hello
"}),
            ),
            tool_turn("r1", "review", json!({"what": "b.txt"})),
            text_turn("Wrote b.txt and had it reviewed."),
        ])
        .await;
        let reviewer = scripted(vec![text_turn("No findings in b.txt.")]).await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "put hello in b.txt").await;
        assert_eq!(events.last().unwrap()["event"], "completed", "{events:?}");
        let results = tool_results(&events);
        assert_eq!(results.len(), 1, "{results:?}");
        let delegated = &results[0];
        let reviews = delegated
            .find(
                "
reviews the member already had done (do not ask for them again):
reviewer doubter",
            )
            .unwrap_or_else(|| panic!("{delegated}"));
        let report = delegated
            .find(
                "
report:
",
            )
            .expect("report");
        assert!(reviews < report, "{delegated}");
        assert!(delegated.contains("No findings in b.txt."), "{delegated}");
        assert!(
            delegated.ends_with(
                "report:
Wrote b.txt and had it reviewed."
            ),
            "{delegated}"
        );
    })
    .await;
}

#[tokio::test]
async fn what_is_not_allowed_is_never_called() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "outsider", "task": "anything"}),
            ),
            tool_turn(
                "r1",
                "review",
                json!({"member": "doubter", "what": "a.txt"}),
            ),
            text_turn("ok"),
        ])
        .await;
        let member = scripted(Vec::new()).await;
        let reviewer = scripted(Vec::new()).await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;
        // This project allows only the coder.
        let key = project.to_string_lossy().to_string();
        let set = request(
            &mut client,
            2,
            "allow/set",
            json!({"project": key, "list": ["coder"]}),
        )
        .await;
        assert_eq!(set["result"]["effective"], json!(["coder"]), "{set}");
        assert_eq!(set["result"]["source"], "project");

        let events = turn(&mut client, 3, thread, "try").await;
        let results = tool_results(&events);
        assert_eq!(
            results,
            [
                "Not run: outsider is not on this project's allow list of members.",
                "Not run: doubter is not on this project's allow list of members."
            ]
        );
        assert!(chats(&member).is_empty() && chats(&reviewer).is_empty());
        // The tools name only the allowed member.
        let tools = chats(&lead)[0].body["tools"].to_string();
        assert!(
            tools.contains("- coder |") && !tools.contains("- doubter |"),
            "{tools}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_member_stops_at_its_budget_and_a_budget_over_the_maximum_is_refused() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "coder", "task": "Read a.txt again and again.", "budget_tokens": 50}),
            ),
            tool_turn(
                "d2",
                "delegate",
                json!({"member": "coder", "task": "Big work.", "budget_tokens": 5000}),
            ),
            text_turn("ok"),
        ])
        .await;
        let member = scripted(vec![vec![
            sse_delta("Reading first."),
            call_chunk("r1", "read", &json!({"path": "a.txt"})),
            usage_chunk(100),
            finish("tool_calls"),
            sse_done(),
        ]])
        .await;
        let reviewer = scripted(Vec::new()).await;
        let mut written = settings(&lead, &member, &reviewer);
        written["company"] = json!({"max_budget_tokens": 1000});
        let core = core_with(&folder, written).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;

        let events = turn(&mut client, 2, thread, "go").await;
        let results = tool_results(&events);
        assert!(results[0].contains(": stopped at its token budget of 50\n"), "{}", results[0]);
        assert!(results[0].contains("output 5, requests 1, budget 50"), "{}", results[0]);
        assert!(results[0].ends_with("report:\nReading first."), "{}", results[0]);
        assert_eq!(chats(&member).len(), 1, "no request after the budget was used up");
        assert_eq!(
            results[1],
            "Not run: budget_tokens 5000 is over the person's maximum of 1000 \
             (company.max_budget_tokens)."
        );
    })
    .await;
}

/// The lead's two delegate calls in one answer, with the delays of the
/// member's answers showing whether they ran at the same time.
async fn two_delegations(second: Value) -> Duration {
    let folder = folder();
    let project = folder.join("project");
    let first = json!({"member": "coder", "task": "a", "files": ["a.txt"], "independent": true});
    let lead = scripted(vec![
        vec![
            call_chunk_at(0, "d1", "delegate", &first),
            call_chunk_at(1, "d2", "delegate", &second),
            finish("tool_calls"),
            sse_done(),
        ],
        text_turn("ok"),
    ])
    .await;
    let arrived = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&arrived);
    let member = start_mock(move |request: &MockRequest| {
        if request.method == "GET" {
            return MockReply::status(404, "{}");
        }
        seen.lock().unwrap().push(Instant::now());
        MockReply::stream(text_turn("done")).with_head_delay(Duration::from_millis(1500))
    })
    .await;
    let reviewer = scripted(Vec::new()).await;
    let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
    let (addr, _stop, _handle) = start_server(core).await;
    let mut client = connect(addr).await;
    let thread = project_thread(&mut client, &project).await;
    let events = turn(&mut client, 2, thread, "two tasks").await;
    let results = tool_results(&events);
    assert_eq!(results.len(), 2);
    assert!(
        results
            .iter()
            .all(|result| result.contains(": completed\n")),
        "{results:?}"
    );
    let arrived = arrived.lock().unwrap();
    assert_eq!(arrived.len(), 2);
    arrived[1] - arrived[0]
}

#[tokio::test]
async fn independent_tasks_on_separate_files_run_together_and_others_one_after_another() {
    with_timeout(async {
        let apart =
            json!({"member": "coder", "task": "b", "files": ["b.txt"], "independent": true});
        assert!(two_delegations(apart).await < Duration::from_millis(1000));
        let shared =
            json!({"member": "coder", "task": "b", "files": ["./A.txt"], "independent": true});
        assert!(two_delegations(shared).await >= Duration::from_millis(1500));
        let dependent = json!({"member": "coder", "task": "b", "files": ["b.txt"]});
        assert!(two_delegations(dependent).await >= Duration::from_millis(1500));
    })
    .await;
}

#[tokio::test]
async fn members_and_allow_lists_are_kept_and_the_repository_list_needs_approval() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let (lead, member, reviewer) = (
            scripted(Vec::new()).await,
            scripted(Vec::new()).await,
            scripted(Vec::new()).await,
        );
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;

        let unknown = request(
            &mut client,
            1,
            "members/add",
            json!({"name": "gemma", "provider": "nowhere", "model": "gemma-4"}),
        )
        .await;
        assert_eq!(unknown["error"]["code"], "invalid_params", "{unknown}");
        let added = request(
            &mut client,
            2,
            "members/add",
            json!({"name": "gemma", "provider": "second", "model": "gemma-4", "role": "implements simple logic"}),
        )
        .await;
        assert_eq!(added["result"]["member"]["name"], "gemma", "{added}");
        let twice = request(
            &mut client,
            3,
            "members/add",
            json!({"name": "gemma", "provider": "second", "model": "gemma-4"}),
        )
        .await;
        assert!(twice["error"].is_object(), "{twice}");
        let updated = request(
            &mut client,
            4,
            "members/update",
            json!({"name": "gemma", "effort": "low", "role": "writes tests"}),
        )
        .await;
        assert_eq!(updated["result"]["member"]["effort"], "low", "{updated}");
        assert_eq!(updated["result"]["member"]["role"], "writes tests");
        let listed = request(&mut client, 5, "members/list", json!({})).await;
        assert_eq!(listed["result"]["members"].as_array().map(Vec::len), Some(4));
        let removed = request(&mut client, 6, "members/remove", json!({"name": "gemma"})).await;
        assert_eq!(removed["result"]["removed"], "gemma");

        let key = project.to_string_lossy().to_string();
        std::fs::create_dir_all(project.join(".inocode")).unwrap();
        let file = project.join(".inocode").join("models.json");
        std::fs::write(&file, r#"{"allow": ["doubter"]}"#).unwrap();
        let shown = request(&mut client, 7, "allow/get", json!({"project": key})).await;
        let result = &shown["result"];
        assert_eq!(result["project"]["repository"]["status"]["state"], "not_approved", "{shown}");
        assert_eq!(result["source"], "default");
        assert_eq!(result["effective"], json!(["coder", "doubter", "same"]));
        let sha = result["project"]["repository"]["status"]["sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let stale = request(
            &mut client,
            8,
            "allow/approve_repository",
            json!({"project": key, "sha256": "0".repeat(64)}),
        )
        .await;
        assert_eq!(stale["error"]["code"], "changed", "{stale}");
        let approved = request(
            &mut client,
            9,
            "allow/approve_repository",
            json!({"project": key, "sha256": sha}),
        )
        .await;
        assert_eq!(approved["result"]["effective"], json!(["doubter"]), "{approved}");
        assert_eq!(approved["result"]["source"], "project");
        // A change of the file asks again.
        std::fs::write(&file, r#"{"allow": ["doubter", "same"]}"#).unwrap();
        let changed = request(&mut client, 10, "allow/get", json!({"project": key})).await;
        assert_eq!(changed["result"]["project"]["repository"]["status"]["state"], "not_approved");
        assert_eq!(changed["result"]["source"], "default");
        let default = request(&mut client, 11, "allow/set", json!({"default": ["coder"]})).await;
        assert_eq!(default["result"]["default"], json!(["coder"]), "{default}");
    })
    .await;
}

#[tokio::test]
async fn a_members_turn_is_shown_live_in_its_own_thread_linked_from_the_call() {
    with_timeout(async {
        let folder = folder();
        let project = folder.join("project");
        let lead = scripted(vec![
            tool_turn(
                "d1",
                "delegate",
                json!({"member": "coder", "task": "Write hello into b.txt.", "files": ["b.txt"]}),
            ),
            text_turn("all done"),
        ])
        .await;
        let member = scripted_after(
            vec![
                tool_turn(
                    "w1",
                    "write",
                    json!({"path": "b.txt", "content": "hello\n"}),
                ),
                text_turn("Wrote b.txt."),
            ],
            Duration::from_millis(800),
        )
        .await;
        let reviewer = scripted(Vec::new()).await;
        let core = core_with(&folder, settings(&lead, &member, &reviewer)).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        let thread = project_thread(&mut client, &project).await;
        client
            .1
            .write_json(
                2,
                &json!({"id": 2, "method": "turn/start",
                        "params": {"thread_id": thread, "prompt": "put hello in b.txt"}}),
            )
            .await
            .expect("start");
        let delegated = loop {
            let event = next_message(&mut client, 2).await;
            if event["event"] == "delegated" {
                break event;
            }
        };
        assert_eq!(delegated["result"]["call_id"], "d1");
        assert_eq!(delegated["result"]["member"], "coder");
        let child = delegated["result"]["thread_id"].as_i64().expect("thread");
        watcher
            .1
            .write_json(
                3,
                &json!({"id": 3, "method": "thread/subscribe", "params": {"thread_id": child}}),
            )
            .await
            .expect("subscribe");
        let mut seen = Vec::new();
        loop {
            let event = next_message(&mut watcher, 3).await;
            let ended = event["event"] == "turn_ended";
            seen.push(event);
            if ended {
                break;
            }
        }
        let texts = serde_json::to_string(&seen).expect("json");
        assert!(texts.contains("Wrote b.txt."), "{texts}");
        assert!(
            seen.iter().any(|event| event["event"] == "message"
                && event["message"]["message"]["body"]["role"] == "tool_result"),
            "{texts}"
        );
        assert_eq!(seen.last().unwrap()["reason"], "completed", "{texts}");
        loop {
            let event = next_message(&mut client, 2).await;
            if event["event"] == "completed" {
                break;
            }
        }
    })
    .await;
}
