//! The settings and account screens' requests over real TCP: editing the
//! MCP servers of `mcp.json`, turning skills off, signing out of the
//! default provider's account, and the ChatGPT rate-limit reset credits
//! against a mock backend, by method and by slash command
//! (docs/evidence/settings-screen.md).

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use inocode_core::oauth::{Credential, Store as Credentials};
use inocode_core::store::Store;
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

fn folder() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder = crate::support::output().join(format!(
        "inocode-settings-screen-{}-{index}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("folder");
    folder
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64
}

/// A core whose settings hold the provider `gpt` (kind `gpt-oauth`) at
/// `base_url`, with one ChatGPT account signed in when `signed_in`.
async fn core_for(folder: &std::path::Path, base_url: &str, signed_in: bool) -> Arc<Core> {
    isolate_home();
    std::fs::write(
        folder.join("settings.json"),
        json!({
            "providers": {"gpt": {"kind": "gpt-oauth", "base_url": base_url}},
            "default": {"provider": "gpt"},
        })
        .to_string(),
    )
    .expect("settings");
    // Temporary stores in tests: no OS store entries, no passphrase.
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    if signed_in {
        let mut credentials = Credentials::load(folder.join("auth.json")).expect("credentials");
        credentials
            .save(
                "gpt-oauth",
                Credential {
                    access: "stored-access".to_string(),
                    refresh: "stored-refresh".to_string(),
                    expires_at_ms: Some(now_ms() as u64 + 3_600_000),
                    account_id: Some("acct_test".to_string()),
                    email: Some("user@example.test".to_string()),
                    api_key: None,
                    oauth_access_token: None,
                },
            )
            .expect("save");
    }
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    Arc::new(
        Core::new()
            .with_store(store)
            .with_credentials(folder.join("auth.json")),
    )
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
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

async fn thread(client: &mut Client) -> i64 {
    let started = request(client, 1, "thread/start", json!({})).await;
    started["result"]["thread_id"].as_i64().expect("thread id")
}

fn mcp_file(folder: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(folder.join("mcp.json")).expect("mcp.json"))
        .expect("json")
}

async fn listed_server(client: &mut Client, id: u64, name: &str) -> Option<Value> {
    let listed = request(client, id, "mcp/list", json!({})).await;
    listed["result"]["servers"]
        .as_array()
        .expect("servers")
        .iter()
        .find(|server| server["name"] == name)
        .cloned()
}

#[tokio::test]
async fn config_value_write_adds_turns_off_and_removes_mcp_servers() {
    with_timeout(async {
        let folder = folder();
        let core = core_for(&folder, "http://127.0.0.1:9/v1", false).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        std::fs::write(
            folder.join("mcp.json"),
            json!({"pluginVariables": ["HOME"], "mcpServers": {"kept": {"command": "kept"}}})
                .to_string(),
        )
        .expect("mcp.json");

        let added = request(
            &mut client,
            2,
            "config/value/write",
            json!({"keyPath": "mcp_servers.docs",
                   "value": {"command": "node", "args": ["docs.js"], "env": {"A": "1"}},
                   "mergeStrategy": "replace"}),
        )
        .await;
        assert_eq!(added["result"]["server"], "docs", "{added}");
        let file = mcp_file(&folder);
        assert_eq!(file["mcpServers"]["docs"]["args"][0], "docs.js");
        assert_eq!(file["mcpServers"]["kept"]["command"], "kept");
        assert_eq!(
            file["pluginVariables"][0], "HOME",
            "the rest of the file stays"
        );
        let docs = listed_server(&mut client, 3, "docs").await.expect("listed");
        assert_eq!(docs["enabled"], true);

        let off = request(
            &mut client,
            4,
            "config/value/write",
            json!({"keyPath": "mcp_servers.docs.enabled", "value": false}),
        )
        .await;
        assert_eq!(off["result"]["settings"]["enabled"], false, "{off}");
        let docs = listed_server(&mut client, 5, "docs").await.expect("listed");
        assert_eq!(docs["enabled"], false);
        request(
            &mut client,
            6,
            "config/value/write",
            json!({"keyPath": "mcp_servers.docs.enabled", "value": true}),
        )
        .await;
        assert_eq!(mcp_file(&folder)["mcpServers"]["docs"].get("enabled"), None);

        let http = request(
            &mut client,
            7,
            "config/value/write",
            json!({"keyPath": "mcp_servers.web", "value": {"url": "https://mcp.example.test/mcp"}}),
        )
        .await;
        assert_eq!(
            http["result"]["settings"]["url"],
            "https://mcp.example.test/mcp"
        );
        for (id, key, value) in [
            (
                8,
                "mcp_servers.web",
                json!({"url": "https://x.test", "bearer_token_env_var": "T"}),
            ),
            (9, "mcp_servers.web", json!({"url": "ftp://x.test"})),
            (
                10,
                "mcp_servers.web",
                json!({"command": "a", "url": "https://x.test"}),
            ),
            (11, "mcp_servers.none.enabled", json!(false)),
            (12, "mcp_servers.none", Value::Null),
            (13, "approval_policy", json!("never")),
        ] {
            let refused = request(
                &mut client,
                id,
                "config/value/write",
                json!({"keyPath": key, "value": value}),
            )
            .await;
            assert_eq!(
                refused["error"]["code"], "invalid_params",
                "{key}: {refused}"
            );
        }
        assert_eq!(
            mcp_file(&folder)["mcpServers"]["web"]["url"],
            "https://mcp.example.test/mcp"
        );

        request(
            &mut client,
            14,
            "config/value/write",
            json!({"keyPath": "mcp_servers.docs", "value": null}),
        )
        .await;
        assert_eq!(mcp_file(&folder)["mcpServers"].get("docs"), None);
        assert!(listed_server(&mut client, 15, "docs").await.is_none());
    })
    .await;
}

#[tokio::test]
async fn the_mcp_command_edits_mcp_json_too() {
    with_timeout(async {
        let folder = folder();
        let core = core_for(&folder, "http://127.0.0.1:9/v1", false).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = thread(&mut client).await;
        let added = command(
            &mut client,
            2,
            thread,
            "/mcp add files npx -y server-files /tmp",
        )
        .await;
        assert_eq!(added["result"]["server"], "files", "{added}");
        let file = mcp_file(&folder);
        assert_eq!(file["mcpServers"]["files"]["command"], "npx");
        assert_eq!(
            file["mcpServers"]["files"]["args"],
            json!(["-y", "server-files", "/tmp"])
        );
        command(
            &mut client,
            3,
            thread,
            "/mcp add web https://mcp.example.test/mcp",
        )
        .await;
        assert_eq!(
            mcp_file(&folder)["mcpServers"]["web"]["url"],
            "https://mcp.example.test/mcp"
        );
        command(&mut client, 4, thread, "/mcp disable files").await;
        assert_eq!(mcp_file(&folder)["mcpServers"]["files"]["enabled"], false);
        let listed = command(&mut client, 5, thread, "/mcp").await;
        let files = listed["result"]["servers"]
            .as_array()
            .expect("servers")
            .iter()
            .find(|server| server["name"] == "files")
            .cloned()
            .expect("listed");
        assert_eq!(files["enabled"], false, "{listed}");
        command(&mut client, 6, thread, "/mcp enable files").await;
        assert_eq!(
            mcp_file(&folder)["mcpServers"]["files"].get("enabled"),
            None
        );
        command(&mut client, 7, thread, "/mcp remove web").await;
        assert_eq!(mcp_file(&folder)["mcpServers"].get("web"), None);
    })
    .await;
}

fn skill_entry(listed: &Value, name: &str) -> Value {
    listed["result"]["commands"]
        .as_array()
        .expect("commands")
        .iter()
        .find(|command| command["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("{name} in {listed}"))
}

#[tokio::test]
async fn a_skill_turned_off_stays_listed_and_cannot_be_run() {
    with_timeout(async {
        let folder = folder();
        let skill = folder.join("skills").join("notes").join("SKILL.md");
        std::fs::create_dir_all(skill.parent().expect("folder")).expect("folder");
        std::fs::write(&skill, "---\ndescription: Keep notes\n---\nbody").expect("skill");
        let core = core_for(&folder, "http://127.0.0.1:9/v1", false).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let listed = request(&mut client, 2, "commands/list", json!({})).await;
        let notes = skill_entry(&listed, "user:notes");
        assert_eq!(notes["enabled"], true);
        let path = notes["path"].as_str().expect("path").to_string();

        let off = request(
            &mut client,
            3,
            "skills/config/write",
            json!({"path": path, "enabled": false}),
        )
        .await;
        assert_eq!(off["result"]["changed"], true, "{off}");
        let listed = request(&mut client, 4, "commands/list", json!({})).await;
        let notes = skill_entry(&listed, "user:notes");
        assert_eq!(notes["enabled"], false);
        assert_eq!(notes["available"], false);
        let thread = thread(&mut client).await;
        let refused = command(&mut client, 5, thread, "/user:notes").await;
        assert!(refused.get("error").is_some(), "{refused}");
        let skills = command(&mut client, 6, thread, "/skills").await;
        assert_eq!(skills["result"]["skills"][0]["enabled"], false, "{skills}");

        let on = command(&mut client, 7, thread, "/skills enable user:notes").await;
        assert_eq!(on["result"]["enabled"], true, "{on}");
        let listed = request(&mut client, 8, "commands/list", json!({})).await;
        assert_eq!(skill_entry(&listed, "user:notes")["enabled"], true);
        let disabled = command(&mut client, 9, thread, "/skills disable user:notes").await;
        assert_eq!(disabled["result"]["enabled"], false, "{disabled}");

        let refused = request(
            &mut client,
            10,
            "skills/config/write",
            json!({"path": folder.join("notes.md"), "enabled": false}),
        )
        .await;
        assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
    })
    .await;
}

#[tokio::test]
async fn account_logout_removes_the_default_providers_account_in_use() {
    with_timeout(async {
        let folder = folder();
        let core = core_for(&folder, "http://127.0.0.1:9/v1", true).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let listed = request(&mut client, 2, "accounts/list", json!({"provider": "gpt"})).await;
        let id = listed["result"]["accounts"][0]["id"].clone();
        assert_eq!(listed["result"]["accounts"][0]["active"], true, "{listed}");
        let out = call(
            &mut client,
            3,
            json!({"id": 3, "method": "account/logout", "params": null}),
        )
        .await;
        assert_eq!(out["result"]["removed"], id, "{out}");
        let listed = request(&mut client, 4, "accounts/list", json!({"provider": "gpt"})).await;
        assert_eq!(listed["result"]["accounts"], json!([]));
        let again = call(&mut client, 5, json!({"id": 5, "method": "account/logout"})).await;
        assert_eq!(again["error"]["code"], "invalid_params", "{again}");
    })
    .await;
}

/// A ChatGPT backend stand-in for the reset credits: the first spend is
/// answered with HTTP 503 when `fail_first`, the others with `reset`.
async fn credits_mock(fail_first: bool) -> (MockApi, Arc<AtomicUsize>) {
    let spends = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&spends);
    let mock = start_mock(move |request: &MockRequest| {
        assert_eq!(request.authorization.as_deref(), Some("Bearer stored-access"));
        assert_eq!(request.headers["chatgpt-account-id"], "acct_test");
        match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/v1/wham/rate-limit-reset-credits/consume") => {
                assert!(request.body["redeem_request_id"].as_str().is_some());
                match counted.fetch_add(1, Ordering::SeqCst) {
                    0 if fail_first => MockReply::status(503, "{}"),
                    _ => MockReply::status(200, r#"{"code":"reset"}"#),
                }
            }
            ("GET", "/v1/wham/rate-limit-reset-credits") => MockReply::status(
                200,
                r#"{"credits":[{"granted_at":"2026-11-01T00:00:00Z","expires_at":"2026-12-31T00:00:00Z"}]}"#,
            ),
            other => panic!("unexpected request {other:?}"),
        }
    })
    .await;
    (mock, spends)
}

#[tokio::test]
async fn a_reset_credit_is_spent_once_per_operation_and_listed() {
    with_timeout(async {
        let folder = folder();
        let (mock, spends) = credits_mock(false).await;
        let core = core_for(&folder, &mock.base_url, true).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let listed = request(&mut client, 2, "accounts/list", json!({"provider": "gpt"})).await;
        let id = listed["result"]["accounts"][0]["id"].clone();

        let spent = request(
            &mut client,
            3,
            "accounts/resetCredit/consume",
            json!({"id": id}),
        )
        .await;
        let result = &spent["result"];
        assert_eq!(result["ok"], true, "{spent}");
        assert_eq!(result["code"], "reset");
        assert_eq!(result["replayed"], false);
        assert_eq!(result["failure"], Value::Null);
        let operation = result["operationId"]
            .as_str()
            .expect("operation")
            .to_string();
        assert_eq!(operation.len(), 36);
        assert_eq!(spends.load(Ordering::SeqCst), 1);

        let again = request(
            &mut client,
            4,
            "accounts/resetCredit/consume",
            json!({"id": id, "operationId": operation}),
        )
        .await;
        assert_eq!(again["result"]["ok"], true, "{again}");
        assert_eq!(again["result"]["replayed"], true);
        assert_eq!(
            spends.load(Ordering::SeqCst),
            1,
            "a settled spend is not sent again"
        );

        let history = request(
            &mut client,
            5,
            "accounts/resetCredit/history",
            json!({"id": id}),
        )
        .await;
        let entries = history["result"]["entries"].as_array().expect("entries");
        assert_eq!(entries.len(), 2, "{history}");
        assert_eq!(entries[0]["kind"], "used");
        assert_eq!(entries[0]["source"], "journal");
        assert_eq!(entries[0]["ok"], true);
        assert_eq!(entries[1]["kind"], "granted");
        assert_eq!(entries[1]["source"], "endpoint");
        assert_eq!(entries[1]["ts"], 1_793_491_200);

        let unknown = request(
            &mut client,
            6,
            "accounts/resetCredit/consume",
            json!({"id": "nobody"}),
        )
        .await;
        assert_eq!(unknown["error"]["code"], "account_unknown", "{unknown}");
    })
    .await;
}

#[tokio::test]
async fn a_spend_without_an_answer_can_be_retried_with_its_operation() {
    with_timeout(async {
        let folder = folder();
        let (mock, spends) = credits_mock(true).await;
        let core = core_for(&folder, &mock.base_url, true).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let thread = thread(&mut client).await;
        let listed = request(&mut client, 2, "accounts/list", json!({"provider": "gpt"})).await;
        let id = listed["result"]["accounts"][0]["id"]
            .as_str()
            .expect("id")
            .to_string();

        let failed = command(
            &mut client,
            3,
            thread,
            &format!("/accounts reset-credit gpt {id}"),
        )
        .await;
        let result = &failed["result"];
        assert_eq!(result["ok"], false, "{failed}");
        assert_eq!(result["failure"]["reason"], "networkError");
        assert_eq!(result["failure"]["retryable"], true);
        let operation = result["operationId"].clone();
        let history = command(
            &mut client,
            4,
            thread,
            &format!("/accounts reset-history gpt {id}"),
        )
        .await;
        assert_eq!(
            history["result"]["entries"][0]["result"], "unknown",
            "{history}"
        );

        let retried = request(
            &mut client,
            5,
            "accounts/resetCredit/consume",
            json!({"id": id, "operationId": operation}),
        )
        .await;
        assert_eq!(retried["result"]["ok"], true, "{retried}");
        assert_eq!(retried["result"]["operationId"], operation);
        assert_eq!(spends.load(Ordering::SeqCst), 2);
        let sent: Vec<Value> = mock
            .requests()
            .into_iter()
            .filter(|request| request.method == "POST")
            .map(|request| request.body["redeem_request_id"].clone())
            .collect();
        assert_eq!(
            sent,
            [operation.clone(), operation],
            "the same request id both times"
        );
    })
    .await;
}

fn settings_file(folder: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(folder.join("settings.json")).expect("settings"))
        .expect("json")
}

fn param<'a>(listed: &'a Value, key: &str) -> &'a Value {
    listed["result"]["params"]
        .as_array()
        .expect("params")
        .iter()
        .find(|param| param["key"] == key)
        .expect("listed")
}

#[tokio::test]
async fn flags_and_params_are_read_and_written_with_their_defaults_left_out() {
    with_timeout(async {
        let folder = folder();
        let core = core_for(&folder, "http://127.0.0.1:9/v1", false).await;
        let (addr, _stop, _handle) = start_checked_server(core).await;
        let mut client = connect(addr).await;

        let flags = request(&mut client, 2, "flags/read", json!({})).await;
        let flags = flags["result"]["flags"].as_object().expect("flags").clone();
        let mut keys: Vec<&str> = flags.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "advisor.enabled",
                "evidence.enabled",
                "knowledge.enabled",
                "knowledge.guard",
                "metrics.enabled",
                "request.check"
            ]
        );
        assert!(flags.values().all(|on| on == true));

        let off = request(
            &mut client,
            3,
            "flags/write",
            json!({"key": "metrics.enabled", "value": false}),
        )
        .await;
        assert_eq!(off["result"]["flags"]["metrics.enabled"], false, "{off}");
        assert_eq!(
            settings_file(&folder)["flags"],
            json!({"metrics.enabled": false})
        );
        request(
            &mut client,
            4,
            "flags/write",
            json!({"key": "metrics.enabled", "value": true}),
        )
        .await;
        assert_eq!(
            settings_file(&folder).get("flags"),
            None,
            "the default is not kept"
        );

        let listed = request(&mut client, 5, "params/read", json!({})).await;
        assert_eq!(
            listed["result"]["params"].as_array().expect("params").len(),
            5
        );
        assert_eq!(
            param(&listed, "advisor.model"),
            &json!({"key": "advisor.model", "kind": "string", "value": "", "default": ""})
        );
        assert_eq!(param(&listed, "advisor.no_progress_turns")["default"], 7);
        assert_eq!(
            param(&listed, "compaction.max_consecutive_failures")["value"],
            0
        );

        let set = request(
            &mut client,
            6,
            "params/write",
            json!({"key": "advisor.repeat_n", "value": 4}),
        )
        .await;
        assert_eq!(param(&set, "advisor.repeat_n")["value"], 4, "{set}");
        assert_eq!(
            settings_file(&folder)["params"],
            json!({"advisor.repeat_n": 4})
        );
        request(
            &mut client,
            7,
            "params/write",
            json!({"key": "advisor.repeat_n", "value": null}),
        )
        .await;
        assert_eq!(settings_file(&folder).get("params"), None);

        let model = request(
            &mut client,
            8,
            "params/write",
            json!({"key": "advisor.model", "value": "gpt-colleague"}),
        )
        .await;
        assert_eq!(
            param(&model, "advisor.model")["value"],
            "gpt-colleague",
            "{model}"
        );
        assert_eq!(
            settings_file(&folder)["roles"]["colleague"],
            json!({"provider": "gpt", "model": "gpt-colleague"})
        );
        request(
            &mut client,
            9,
            "params/write",
            json!({"key": "advisor.model", "value": ""}),
        )
        .await;
        assert_eq!(settings_file(&folder)["roles"].get("colleague"), None);

        let limit = request(
            &mut client,
            10,
            "params/write",
            json!({"key": "compaction.max_consecutive_failures", "value": 2}),
        )
        .await;
        assert!(limit.get("error").is_none(), "{limit}");
        let thread = thread(&mut client).await;
        let state = request(
            &mut client,
            11,
            "compaction/state",
            json!({"threadId": thread.to_string()}),
        )
        .await;
        assert_eq!(state["result"]["maxFailures"], 2, "{state}");
        assert_eq!(state["result"]["breakerTripped"], false);

        let before = settings_file(&folder);
        for (id, method, params) in [
            (
                12,
                "flags/write",
                json!({"key": "wait.event_driven", "value": false}),
            ),
            (
                13,
                "flags/write",
                json!({"key": "advisor.enabled", "value": "off"}),
            ),
            (
                14,
                "params/write",
                json!({"key": "advisor.repeat_n", "value": 0}),
            ),
            (
                15,
                "params/write",
                json!({"key": "advisor.repeat_n", "value": 101}),
            ),
            (
                16,
                "params/write",
                json!({"key": "advisor.repeat_n", "value": "4"}),
            ),
            (
                17,
                "params/write",
                json!({"key": "team.task_secs", "value": 60}),
            ),
            (
                18,
                "params/write",
                json!({"key": "advisor.model", "value": 3}),
            ),
        ] {
            let refused = request(&mut client, id, method, params).await;
            assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
        }
        assert_eq!(settings_file(&folder), before, "nothing is written");
    })
    .await;
}

#[tokio::test]
async fn the_flags_and_params_commands_show_and_change_the_same_settings() {
    with_timeout(async {
        let folder = folder();
        let core = core_for(&folder, "http://127.0.0.1:9/v1", false).await;
        let (addr, _stop, _handle) = start_checked_server(core).await;
        let mut client = connect(addr).await;
        let thread = thread(&mut client).await;

        let listed = command(&mut client, 2, thread, "/flags").await;
        assert_eq!(
            listed["result"]["flags"]["knowledge.guard"], true,
            "{listed}"
        );
        let off = command(&mut client, 3, thread, "/flags knowledge.guard off").await;
        assert_eq!(off["result"]["flags"]["knowledge.guard"], false, "{off}");
        assert_eq!(off["result"]["applies"], "next_turn");
        assert_eq!(
            settings_file(&folder)["flags"],
            json!({"knowledge.guard": false})
        );
        let missing = command(&mut client, 4, thread, "/flags knowledge.guard").await;
        assert_eq!(missing["error"]["code"], "invalid_arguments", "{missing}");
        let unknown = command(&mut client, 5, thread, "/flags protocol.enabled off").await;
        assert!(unknown.get("error").is_some(), "{unknown}");

        let set = command(&mut client, 6, thread, "/params advisor.same_failure_k 5").await;
        assert_eq!(param(&set, "advisor.same_failure_k")["value"], 5, "{set}");
        assert_eq!(
            settings_file(&folder)["params"],
            json!({"advisor.same_failure_k": 5})
        );
        let back = command(
            &mut client,
            7,
            thread,
            "/params advisor.same_failure_k default",
        )
        .await;
        assert_eq!(param(&back, "advisor.same_failure_k")["value"], 3, "{back}");
        assert_eq!(settings_file(&folder).get("params"), None);
        let model = command(
            &mut client,
            8,
            thread,
            "/params advisor.model gpt-colleague",
        )
        .await;
        assert_eq!(
            param(&model, "advisor.model")["value"],
            "gpt-colleague",
            "{model}"
        );
        let shown = command(&mut client, 9, thread, "/params").await;
        assert_eq!(param(&shown, "advisor.model")["value"], "gpt-colleague");
        let bad = command(&mut client, 10, thread, "/params advisor.repeat_n many").await;
        assert_eq!(bad["error"]["code"], "invalid_arguments", "{bad}");
    })
    .await;
}
