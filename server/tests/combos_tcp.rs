//! Combos and models turned off, over real TCP
//! (docs/evidence/model-combos.md).

use crate::support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use inocode_core::store::Store;
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// A core of its own whose settings hold `settings` and whose credential
/// store holds a key for the providers `one`, `two` and `gone`.
async fn core_with(settings: Value) -> Arc<Core> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder =
        crate::support::output().join(format!("inocode-combos-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("settings.json"), settings.to_string()).expect("settings");
    let credentials = folder.join("auth.json");
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    let mut store = inocode_core::oauth::Store::load(credentials.clone()).expect("credentials");
    for id in ["one", "two", "gone"] {
        store
            .update(&inocode_core::settings::api_key_name(id), |credential| {
                credential.api_key = Some("test-key".into())
            })
            .expect("key");
    }
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    Arc::new(Core::new().with_store(store).with_credentials(credentials))
}

/// A provider listing `models`; it answers "done", or HTTP `status` while
/// `down` is set.
async fn provider(models: &'static [&'static str], status: u16, down: Arc<AtomicBool>) -> MockApi {
    start_mock(move |request: &MockRequest| {
        if request.method == "GET" {
            let listed: Vec<Value> = models.iter().map(|id| json!({ "id": id })).collect();
            return MockReply::status(200, &json!({ "data": listed }).to_string());
        }
        if down.load(Ordering::SeqCst) {
            return MockReply::status(status, r#"{"error":{"message":"not now"}}"#);
        }
        let end = json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] });
        MockReply::stream(vec![
            sse_delta("done"),
            format!("data: {end}\n\n").into_bytes(),
            sse_done(),
        ])
    })
    .await
}

fn up() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn settings(one: &MockApi, two: &MockApi, combos: Value) -> Value {
    json!({
        "providers": {
            "one": {"kind": "openai", "base_url": one.base_url, "default_model": "m"},
            "two": {"kind": "openai", "base_url": two.base_url, "default_model": "m"},
        },
        "default": {"provider": "one"},
        "combos": combos,
    })
}

fn both(strategy: &str) -> Value {
    json!({"both": {"strategy": strategy, "targets": [
        {"provider": "one", "model": "m"},
        {"provider": "two", "model": "m"},
    ]}})
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
}

/// A thread that is named already and chose the combo `both`.
async fn combo_thread(client: &mut Client, id: u64) -> i64 {
    let thread = request(client, id, "thread/start", json!({})).await["result"]["thread_id"]
        .as_i64()
        .expect("thread");
    name_thread(client, thread).await;
    let chosen = request(
        client,
        id + 1,
        "thread/settings",
        json!({"thread_id": thread, "provider": "combo", "model": "both"}),
    )
    .await;
    assert_eq!(chosen["result"]["model"], "both", "{chosen}");
    assert_eq!(chosen["result"]["combo_target"], Value::Null, "{chosen}");
    thread
}

async fn turn(client: &mut Client, id: u64, thread: i64) -> Vec<Value> {
    client
        .1
        .write_json(
            id,
            &json!({"id": id, "method": "turn/start",
                    "params": {"thread_id": thread, "prompt": "hello"}}),
        )
        .await
        .expect("send");
    let mut events = Vec::new();
    loop {
        let event = next_message(client, id).await;
        let ended = matches!(
            event["event"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        events.push(event);
        if ended {
            return events;
        }
    }
}

fn last(events: &[Value]) -> &str {
    events
        .last()
        .and_then(|event| event["event"].as_str())
        .unwrap_or_default()
}

fn asked(mock: &MockApi) -> usize {
    mock.requests()
        .iter()
        .filter(|request| request.method == "POST")
        .count()
}

async fn target(client: &mut Client, id: u64, thread: i64) -> Value {
    request(client, id, "thread/settings", json!({"thread_id": thread})).await["result"]
        ["combo_target"]["provider"]
        .clone()
}

#[tokio::test]
async fn a_combo_goes_on_with_its_next_model_and_the_thread_stays_there() {
    with_timeout(async {
        let down = Arc::new(AtomicBool::new(true));
        let one = provider(&["m"], 503, down.clone()).await;
        let two = provider(&["m"], 503, up()).await;
        let core = core_with(settings(&one, &two, both("failover"))).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = combo_thread(&mut client, 10).await;

        let events = turn(&mut client, 20, thread).await;
        assert_eq!(last(&events), "completed", "{events:?}");
        let moved = events
            .iter()
            .find(|event| event["event"] == "moved")
            .expect("moved");
        assert_eq!(moved["result"]["combo"], "both", "{moved}");
        assert_eq!(moved["result"]["from"]["provider"], "one", "{moved}");
        assert_eq!(moved["result"]["to"]["provider"], "two", "{moved}");
        assert_eq!((asked(&one), asked(&two)), (1, 1));
        assert_eq!(target(&mut client, 21, thread).await, "two");

        // The first model answers again, yet the thread stays.
        down.store(false, Ordering::SeqCst);
        let events = turn(&mut client, 22, thread).await;
        assert_eq!(last(&events), "completed", "{events:?}");
        assert_eq!((asked(&one), asked(&two)), (1, 2));

        // A new thread passes over the model that just failed.
        let new = combo_thread(&mut client, 30).await;
        turn(&mut client, 32, new).await;
        assert_eq!((asked(&one), asked(&two)), (1, 3));
        let combos = request(&mut client, 33, "combos/list", json!({})).await;
        let targets = &combos["result"]["combos"][0]["targets"];
        assert!(targets[0]["rests_until_ms"].is_u64(), "{combos}");
        assert_eq!(targets[1]["rests_until_ms"], Value::Null, "{combos}");
    })
    .await;
}

#[tokio::test]
async fn a_request_no_model_could_answer_is_not_sent_to_the_next() {
    with_timeout(async {
        let one = provider(&["m"], 400, Arc::new(AtomicBool::new(true))).await;
        let two = provider(&["m"], 503, up()).await;
        let core = core_with(settings(&one, &two, both("failover"))).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = combo_thread(&mut client, 10).await;
        let events = turn(&mut client, 20, thread).await;
        assert_eq!(last(&events), "failed", "{events:?}");
        assert_eq!((asked(&one), asked(&two)), (1, 0));
    })
    .await;
}

#[tokio::test]
async fn every_model_failing_ends_the_turn_after_each_was_asked_once() {
    with_timeout(async {
        let one = provider(&["m"], 429, Arc::new(AtomicBool::new(true))).await;
        let two = provider(&["m"], 401, Arc::new(AtomicBool::new(true))).await;
        let core = core_with(settings(&one, &two, both("failover"))).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = combo_thread(&mut client, 10).await;
        let events = turn(&mut client, 20, thread).await;
        assert_eq!(last(&events), "failed", "{events:?}");
        assert_eq!((asked(&one), asked(&two)), (1, 1));
    })
    .await;
}

#[tokio::test]
async fn round_robin_and_least_used_place_new_threads_in_turn() {
    with_timeout(async {
        for strategy in ["round-robin", "least-used"] {
            let one = provider(&["m"], 503, up()).await;
            let two = provider(&["m"], 503, up()).await;
            let core = core_with(settings(&one, &two, both(strategy))).await;
            let (addr, _stop, _handle) = start_server(core).await;
            let mut client = connect(addr).await;
            let mut placed = Vec::new();
            for index in 0..3u64 {
                let thread = combo_thread(&mut client, 100 + index * 10).await;
                turn(&mut client, 102 + index * 10, thread).await;
                placed.push(target(&mut client, 103 + index * 10, thread).await);
            }
            let expected = match strategy {
                "round-robin" => vec![json!("one"), json!("two"), json!("one")],
                // The mocks share a host, so both labels count the same.
                _ => vec![json!("one"); 3],
            };
            assert_eq!(placed, expected, "{strategy}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_model_turned_off_is_used_nowhere() {
    with_timeout(async {
        let one = provider(&["m", "other"], 503, up()).await;
        let two = provider(&["m"], 503, up()).await;
        let mut written = settings(&one, &two, both("failover"));
        written["roles"] = json!({"review": {"provider": "one", "model": "m"}});
        let core = core_with(written).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let off = request(
            &mut client,
            1,
            "models/enabled",
            json!({"provider": "one", "model": "m", "enabled": false}),
        )
        .await;
        assert_eq!(off["result"]["disabled_models"], json!(["m"]), "{off}");

        let ids = |answer: &Value| -> Vec<Value> {
            answer["result"]["models"]
                .as_array()
                .expect("models")
                .iter()
                .map(|model| model["id"].clone())
                .collect()
        };
        let listed = request(&mut client, 2, "models/list", json!({"provider": "one"})).await;
        assert_eq!(ids(&listed), [json!("other")], "{listed}");
        assert_eq!(listed["result"]["disabled_models"], json!(["m"]));
        let all = request(
            &mut client,
            3,
            "models/list",
            json!({"provider": "one", "include_hidden": true}),
        )
        .await;
        assert_eq!(ids(&all), [json!("m"), json!("other")], "{all}");

        // A thread on it is told, and cannot choose it.
        let thread = request(&mut client, 4, "thread/start", json!({})).await["result"]
            ["thread_id"]
            .as_i64()
            .expect("thread");
        name_thread(&mut client, thread).await;
        let refused = turn(&mut client, 5, thread).await;
        assert_eq!(
            refused.last().expect("event")["error"]["code"],
            "model_disabled",
            "{refused:?}"
        );
        let refused = request(
            &mut client,
            6,
            "thread/settings",
            json!({"thread_id": thread, "provider": "one", "model": "m"}),
        )
        .await;
        assert_eq!(refused["error"]["code"], "model_disabled", "{refused}");

        // A combo passes over it, and the role that names it is left out.
        let thread = combo_thread(&mut client, 10).await;
        let events = turn(&mut client, 20, thread).await;
        assert_eq!(last(&events), "completed", "{events:?}");
        assert_eq!((asked(&one), asked(&two)), (0, 1));
    })
    .await;
}

#[tokio::test]
async fn models_of_the_same_name_are_merged_only_when_asked() {
    with_timeout(async {
        let one = provider(&["gpt-6-luna", "alone"], 503, up()).await;
        let two = provider(&["openai/GPT-6-Luna"], 503, up()).await;
        let core = core_with(settings(&one, &two, json!({}))).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let suggested = request(&mut client, 1, "combos/suggest", json!({})).await;
        let suggestion = &suggested["result"]["suggestions"][0];
        assert_eq!(suggestion["name"], "gpt-6-luna", "{suggested}");
        assert_eq!(
            suggested["result"]["suggestions"].as_array().map(Vec::len),
            Some(1)
        );
        let combos = request(&mut client, 2, "combos/list", json!({})).await;
        assert_eq!(combos["result"]["combos"], json!([]), "{combos}");

        let made = request(&mut client, 3, "combos/set", suggestion.clone()).await;
        assert_eq!(
            made["result"]["combos"][0]["targets"][1]["model"], "openai/GPT-6-Luna",
            "{made}"
        );
        let listed = request(&mut client, 4, "models/list", json!({"provider": "combo"})).await;
        assert_eq!(listed["result"]["models"][0]["id"], "gpt-6-luna");
        let suggested = request(&mut client, 5, "combos/suggest", json!({})).await;
        assert_eq!(suggested["result"]["suggestions"], json!([]));

        for bad in [
            json!({"name": "x", "targets": []}),
            json!({"name": "x", "targets": [{"provider": "nope", "model": "m"}]}),
            json!({"name": "x", "targets": [{"provider": "one", "model": "m", "weight": 0}]}),
            json!({"name": "x/y", "targets": [{"provider": "one", "model": "m"}]}),
            json!({"name": "gpt-6-luna", "strategy": "best"}),
        ] {
            let refused = request(&mut client, 6, "combos/set", bad).await;
            assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
        }
        // A provider a combo uses is not removed under it.
        let refused = request(&mut client, 7, "providers/remove", json!({"id": "two"})).await;
        assert_eq!(refused["error"]["code"], "provider_in_use", "{refused}");
    })
    .await;
}

#[tokio::test]
async fn a_provider_that_cannot_be_read_leaves_the_others_compared() {
    with_timeout(async {
        let one = provider(&["same"], 503, up()).await;
        let two = provider(&["same"], 503, up()).await;
        // It keeps its connection open until the others were asked, then drops it.
        let gone = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let mut settings = settings(&one, &two, json!({}));
        settings["providers"]["gone"] = json!({
            "kind": "openai",
            "base_url": format!("http://{}/v1", gone.local_addr().expect("address")),
        });
        let core = core_with(settings).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let hold = async {
            let held = gone.accept().await.expect("asked");
            while one.requests().is_empty() || two.requests().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            drop(held);
            drop(gone);
        };
        let (suggested, ()) = tokio::join!(
            request(&mut client, 1, "combos/suggest", json!({})),
            async {
                tokio::time::timeout(std::time::Duration::from_secs(10), hold)
                    .await
                    .expect("asked together")
            },
        );
        let result = &suggested["result"];
        assert_eq!(result["suggestions"][0]["name"], "same", "{suggested}");
        assert_eq!(result["checked"], json!(["one", "two"]), "{suggested}");
        assert_eq!(result["errors"][0]["provider"], "gone", "{suggested}");
    })
    .await;
}

#[tokio::test]
async fn the_threads_of_a_removed_combo_keep_their_model() {
    with_timeout(async {
        let one = provider(&["m"], 503, Arc::new(AtomicBool::new(true))).await;
        let two = provider(&["m"], 503, up()).await;
        let core = core_with(settings(&one, &two, both("failover"))).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let used = combo_thread(&mut client, 10).await;
        turn(&mut client, 20, used).await;
        let fresh = combo_thread(&mut client, 30).await;
        let removed = request(&mut client, 40, "combos/remove", json!({"name": "both"})).await;
        assert_eq!(removed["result"]["combos"], json!([]), "{removed}");
        for (id, thread, provider) in [(41, used, "two"), (42, fresh, "one")] {
            let now = request(
                &mut client,
                id,
                "thread/settings",
                json!({"thread_id": thread}),
            )
            .await;
            assert_eq!(now["result"]["provider"], provider, "{now}");
            assert_eq!(now["result"]["model"], "m", "{now}");
        }
    })
    .await;
}

#[tokio::test]
async fn a_limited_thread_sends_nothing_to_other_models() {
    with_timeout(async {
        let down = up();
        down.store(true, Ordering::SeqCst);
        let one = provider(&["m", "other"], 503, Arc::clone(&down)).await;
        let two = provider(&["m"], 503, up()).await;
        let mut written = settings(&one, &two, both("failover"));
        written["roles"] = json!({"refused": {"models": [{"provider": "two", "model": "m"}]}});
        let core = core_with(written).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = combo_thread(&mut client, 1).await;
        let limit = |allowed: Value| json!({"thread_id": thread, "allowed_models": allowed});

        let empty = request(&mut client, 10, "thread/settings", limit(json!([]))).await;
        assert_eq!(empty["error"]["code"], "invalid_params", "{empty}");
        let unknown = json!([{"provider": "nobody"}]);
        let unknown = request(&mut client, 11, "thread/settings", limit(unknown)).await;
        assert_eq!(unknown["error"]["code"], "invalid_params", "{unknown}");
        let only = json!([{"provider": "one", "model": "m"}]);
        let limited = request(&mut client, 12, "thread/settings", limit(only.clone())).await;
        assert_eq!(limited["result"]["allowed_models"], only, "{limited}");

        // The combo would go on with `two`; the limit keeps it from there.
        let events = turn(&mut client, 20, thread).await;
        assert_eq!(last(&events), "failed", "{events:?}");
        assert_eq!(asked(&two), 0);
        down.store(false, Ordering::SeqCst);
        let events = turn(&mut client, 21, thread).await;
        assert_eq!(last(&events), "completed", "{events:?}");
        assert_eq!(asked(&two), 0);

        // Neither another provider nor another model can be chosen, and a
        // fork keeps the limit.
        let fork = request(&mut client, 30, "thread/fork", json!({"thread_id": thread})).await
            ["result"]["thread_id"]
            .as_i64()
            .expect("fork");
        for (id, thread, provider, model) in [
            (31, thread, "two", "m"),
            (32, thread, "one", "other"),
            (33, fork, "two", "m"),
        ] {
            let patch = json!({"thread_id": thread, "provider": provider, "model": model});
            let refused = request(&mut client, id, "thread/settings", patch).await;
            assert_eq!(refused["error"]["code"], "model_not_allowed", "{refused}");
        }

        let retry = json!({"thread_id": thread, "text": "/retry two/m"});
        let started = request(&mut client, 34, "command/run", retry).await;
        assert_eq!(started["event"], "command", "{started}");
        let refused = next_message(&mut client, 34).await;
        assert_eq!(refused["error"]["code"], "model_not_allowed", "{refused}");
        assert_eq!(asked(&two), 0);

        // Off again, the thread goes where it is told.
        let off = request(&mut client, 40, "thread/settings", limit(Value::Null)).await;
        assert_eq!(off["result"]["allowed_models"], Value::Null, "{off}");
        let patch = json!({"thread_id": thread, "provider": "two", "model": "m"});
        let moved = request(&mut client, 41, "thread/settings", patch).await;
        assert_eq!(moved["result"]["provider"], "two", "{moved}");
    })
    .await;
}
