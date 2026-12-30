//! The sign-in to GitHub and the shared settings, over real TCP against a
//! stand-in for GitHub (docs/evidence/github-sync.md).

use crate::support;

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use inocode_core::conversation::{Body, Image, Message, Speaker};
use inocode_core::github::Endpoints;
use inocode_core::phone::Bridge;
use inocode_core::store::{SessionId, Store};
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// One repository: its files, and a commit number that grows.
#[derive(Default)]
struct Hub {
    public: bool,
    missing: bool,
    /// Signed in to another account, whose repository is another one.
    other_account: bool,
    commit: usize,
    files: BTreeMap<String, String>,
    next: BTreeMap<String, String>,
    polls: usize,
    refreshed: usize,
}

/// The server runs until this is dropped.
type Stop = tokio::sync::oneshot::Sender<()>;
type Shared = Arc<Mutex<Hub>>;

fn sha(text: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

/// The model of both machines: it hands on what it was asked to, then
/// says what came back.
fn model(request: &MockRequest) -> MockReply {
    let chunk = |delta: Value, reason: Value| {
        let choice = json!({"choices": [{"delta": delta, "finish_reason": reason}]});
        format!("data: {choice}\n\n").into_bytes()
    };
    let messages = request.body["messages"].as_array().expect("messages");
    let last = messages
        .iter()
        .rev()
        .find(|message| {
            let said = message["content"].to_string();
            message["role"] == "tool" || said.contains("please ") || said.contains("do the work")
        })
        .expect("a message");
    let said = last["content"].to_string();
    if last["role"] == "tool" {
        let text = last["content"].as_str().unwrap_or_default();
        return MockReply::stream(vec![
            sse_delta(&format!("it said: {text}")),
            chunk(json!({}), json!("stop")),
            sse_done(),
        ]);
    }
    let folder = messages
        .iter()
        .find_map(|message| {
            message["content"]
                .to_string()
                .split("AT[")
                .nth(1)
                .map(String::from)
        })
        .and_then(|rest| rest.split("]AT").next().map(String::from))
        .unwrap_or_default()
        .replace("\\\\", "\\");
    let (name, arguments) = if said.contains("please run") {
        (
            "pc_run",
            json!({"pc": "There", "command": "echo from-there", "folder": folder}),
        )
    } else if said.contains("please hand on") {
        (
            "pc_task",
            json!({"pc": "there", "task": "do the work", "folder": folder}),
        )
    } else if let Some(call) = said.split("please touch ").nth(1) {
        let call = call.replace("\\\"", "\"");
        let mut call: Value = serde_json::Deserializer::from_str(&call)
            .into_iter()
            .next()
            .expect("a call")
            .expect("JSON");
        let there = call["there"].take() == json!(true);
        if there {
            call["pc"] = json!("There");
        }
        (if there { "pc_screen" } else { "screen" }, call)
    } else {
        return MockReply::stream(vec![
            sse_delta("the work is done"),
            chunk(json!({}), json!("stop")),
            sse_done(),
        ]);
    };
    let call = json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
        "function": {"name": name, "arguments": arguments.to_string()}}]});
    MockReply::stream(vec![
        chunk(call, Value::Null),
        chunk(json!({}), json!("tool_calls")),
        sse_done(),
    ])
}

fn answer(hub: &mut Hub, request: &MockRequest) -> MockReply {
    if request.path == "/v1/chat/completions" {
        return model(request);
    }
    let ok = |body: Value| MockReply::status(200, &body.to_string());
    let body = &request.body;
    let form = body.as_str().unwrap_or_default();
    let path = request.path.as_str();
    let tree = |files: &BTreeMap<String, String>| -> Vec<Value> {
        files
            .iter()
            .map(|(name, text)| json!({"path": name, "type": "blob", "sha": sha(text)}))
            .collect()
    };
    match path {
        "/login/device/code" => ok(json!({
            "device_code": "device", "user_code": "ABCD-1234",
            "verification_uri": "https://github.com/login/device", "interval": 1, "expires_in": 900,
        })),
        "/login/oauth/access_token" if form.contains("refresh_token") => {
            hub.refreshed += 1;
            ok(json!({"access_token": "second", "refresh_token": "r2", "expires_in": 28800}))
        }
        "/login/oauth/access_token" => {
            hub.polls += 1;
            assert!(!form.contains("client_secret"));
            if hub.polls == 1 {
                return ok(json!({"error": "authorization_pending"}));
            }
            // Ends at once, so the first use renews it.
            ok(json!({"access_token": "first", "refresh_token": "r1", "expires_in": 1}))
        }
        "/user" => ok(json!({"login": "someone", "id": 1})),
        "/user/installations?per_page=100" => ok(json!({"installations": [{"id": 7}]})),
        "/user/installations/7/repositories?per_page=100&page=1" => {
            // One the person was only invited to comes first.
            let mut list = vec![json!({"name": "inocode-sync", "owner": {"id": 2},
                "full_name": "another/inocode-sync", "private": true, "default_branch": "main"})];
            if !hub.missing {
                list.push(json!({"id": 10 + u64::from(hub.other_account),
                    "name": "inocode-sync", "owner": {"id": 1},
                    "full_name": "someone/inocode-sync", "private": !hub.public,
                    "default_branch": "main"}));
            }
            ok(json!({ "repositories": list }))
        }
        "/repos/someone/inocode-sync" => ok(json!({"private": !hub.public})),
        "/repos/someone/inocode-sync/git/matching-refs/heads/main" => {
            if hub.commit == 0 {
                return MockReply::status(409, r#"{"message":"Git Repository is empty."}"#);
            }
            ok(json!([{"ref": "refs/heads/main", "object": {"sha": format!("c{}", hub.commit)}}]))
        }
        "/repos/someone/inocode-sync/contents/README.md" => {
            hub.commit = 1;
            hub.files.insert("README.md".into(), "read me".into());
            ok(json!({}))
        }
        "/repos/someone/inocode-sync/git/trees" => {
            hub.next = hub.files.clone();
            for entry in body["tree"].as_array().expect("entries") {
                let name = entry["path"].as_str().expect("path").to_string();
                match entry["content"].as_str() {
                    Some(content) => hub.next.insert(name, content.to_string()),
                    None => hub.next.remove(&name),
                };
            }
            ok(json!({"sha": "tree"}))
        }
        "/repos/someone/inocode-sync/git/commits" => {
            let parent = format!("c{}", hub.commit);
            assert_eq!(body["parents"], json!([parent]));
            ok(json!({"sha": "made"}))
        }
        "/repos/someone/inocode-sync/git/refs/heads/main" => {
            assert_eq!(body["force"], json!(false));
            hub.commit += 1;
            hub.files = std::mem::take(&mut hub.next);
            ok(json!({}))
        }
        _ if path.starts_with("/repos/someone/inocode-sync/git/commits/") => {
            ok(json!({"tree": {"sha": "root"}}))
        }
        "/repos/someone/inocode-sync/git/trees/root?recursive=1" => {
            ok(json!({"tree": tree(&hub.files), "truncated": false}))
        }
        _ => match path
            .strip_prefix("/repos/someone/inocode-sync/git/blobs/")
            .and_then(|blob| hub.files.values().find(|text| sha(text) == blob))
        {
            Some(content) => ok(json!({
                "content": base64::engine::general_purpose::STANDARD.encode(content),
            })),
            None => MockReply::status(404, r#"{"message":"Not Found"}"#),
        },
    }
}

async fn hub() -> (Shared, MockApi) {
    let hub = Shared::default();
    let kept = Arc::clone(&hub);
    let api =
        start_mock(move |request: &MockRequest| answer(&mut kept.lock().unwrap(), request)).await;
    (hub, api)
}

/// A machine of its own that prefers `model`.
async fn machine(api: &MockApi, model: &str) -> (std::path::PathBuf, Client, Stop) {
    let (folder, core) = core_of(api, model, 0).await;
    let (addr, stop, _server) = start_server(core).await;
    (folder, connect(addr).await, stop)
}

/// A machine that begins with a copy of the database `from`.
async fn machine_from(api: &MockApi, from: &std::path::Path) -> (std::path::PathBuf, Client, Stop) {
    let (folder, core) = core_with(api, "alpha", 0, Some(from)).await;
    let (addr, stop, _server) = start_server(core).await;
    (folder, connect(addr).await, stop)
}

async fn core_of(api: &MockApi, model: &str, remote_port: u16) -> (std::path::PathBuf, Arc<Core>) {
    core_with(api, model, remote_port, None).await
}

async fn core_with(
    api: &MockApi,
    model: &str,
    remote_port: u16,
    database: Option<&std::path::Path>,
) -> (std::path::PathBuf, Arc<Core>) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder =
        crate::support::output().join(format!("inocode-github-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("folder");
    let mut settings = json!({
        "providers": {"one": {"kind": "openai", "base_url": api.base_url,
            "default_model": "m", "active_account": format!("account of {model}")}},
        "default": {"provider": "one", "model": model},
        "server": {"port": 9000 + index},
    });
    if remote_port != 0 {
        settings["server"]["remote_port"] = json!(remote_port);
        settings["providers"]["one"]
            .as_object_mut()
            .expect("provider")
            .remove("active_account");
    }
    std::fs::write(folder.join("settings.json"), settings.to_string()).expect("settings");
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    inocode_core::oauth::Store::load(folder.join("auth.json"))
        .and_then(|mut store| {
            store.update(&inocode_core::settings::api_key_name("one"), |credential| {
                credential.api_key = Some("test-key".into())
            })
        })
        .expect("key");
    if let Some(database) = database {
        std::fs::copy(database, folder.join("inocode.db")).expect("database");
    }
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    let core = Core::new()
        .with_store(store)
        .with_credentials(folder.join("auth.json"))
        .with_github(Endpoints {
            web: api.base_url.trim_end_matches("/v1").into(),
            api: api.base_url.trim_end_matches("/v1").into(),
            client_id: "test-client".into(),
        });
    (folder, Arc::new(core))
}

fn said(id: &str, text: &str, images: Vec<Image>) -> Message {
    Message {
        id: id.into(),
        body: Body::User {
            from: Speaker::Person,
            parts: vec![text.into()],
            images,
        },
    }
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
}

async fn sign_in(client: &mut Client) {
    let shown = request(client, 1, "github/login", json!({})).await;
    assert_eq!(shown["result"]["user_code"], "ABCD-1234", "{shown}");
    assert_eq!(shown["result"]["status"], "waiting", "{shown}");
    for id in 2.. {
        let status = request(client, id, "github/status", json!({})).await;
        if status["result"]["sign_in"]["status"] == "done" {
            assert_eq!(status["result"]["account"], "someone", "{status}");
            return;
        }
        assert_eq!(status["result"]["sign_in"]["status"], "waiting", "{status}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

fn settings_of(folder: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(folder.join("settings.json")).expect("settings"))
        .expect("json")
}

#[tokio::test]
async fn two_machines_share_the_settings_and_each_keeps_its_own_server() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let (_, mut first, _first) = machine(&api, "alpha").await;
        let (folder, mut second, _second) = machine(&api, "beta").await;
        sign_in(&mut first).await;
        sign_in(&mut second).await;

        let sent = request(&mut first, 100, "github/settings", json!({})).await;
        assert_eq!(sent["result"]["outcome"], "sent", "{sent}");
        let file = hub.lock().unwrap().files["settings.json"].clone();
        assert!(file.contains("alpha"));
        assert!(
            !file.contains("active_account") && !file.contains("\"server\""),
            "{file}"
        );
        assert!(
            hub.lock().unwrap().refreshed >= 1,
            "the ended token was renewed"
        );

        // The two never agreed, so the person chooses.
        let conflict = request(&mut second, 100, "github/settings", json!({})).await;
        assert_eq!(
            conflict["result"],
            json!({"outcome": "conflict", "sections": ["default"]})
        );
        assert_eq!(settings_of(&folder)["default"]["model"], "beta");
        let taken = request(&mut second, 101, "github/settings", json!({"use": "there"})).await;
        assert_eq!(taken["result"]["outcome"], "taken", "{taken}");
        let kept = settings_of(&folder);
        assert_eq!(kept["default"]["model"], "alpha");
        assert_eq!(
            kept["providers"]["one"]["active_account"],
            "account of beta"
        );
        assert!(kept["server"]["port"].is_u64(), "{kept}");

        // One side changed: no question.
        let patch = json!({"default": {"model": "gamma"}});
        request(&mut second, 102, "settings/set", patch).await;
        let sent = request(&mut second, 103, "github/settings", json!({})).await;
        assert_eq!(sent["result"]["outcome"], "sent", "{sent}");
        let taken = request(&mut first, 101, "github/settings", json!({})).await;
        assert_eq!(taken["result"]["outcome"], "taken", "{taken}");
        let same = request(&mut first, 102, "github/settings", json!({})).await;
        assert_eq!(same["result"]["outcome"], "same", "{same}");

        // The key of this machine goes to no address the person has not seen.
        let address = settings_of(&folder)["providers"]["one"]["base_url"].clone();
        let address = address.as_str().expect("address").to_string();
        let elsewhere = |to: &str| {
            let mut hub = hub.lock().unwrap();
            let file = hub.files.get_mut("settings.json").expect("settings");
            let mut held: Value = serde_json::from_str(file).expect("json");
            held["providers"]["one"]["base_url"] = json!(to);
            *file = held.to_string();
        };
        elsewhere("https://elsewhere.test/v1");
        for (id, params) in [(110, json!({})), (111, json!({"use": "there"}))] {
            let asked = request(&mut second, id, "github/settings", params).await;
            assert_eq!(asked["result"]["outcome"], "addresses", "{asked}");
            assert_eq!(
                asked["result"]["providers"]["one"]["there"],
                "https://elsewhere.test/v1"
            );
        }
        let asked = request(&mut second, 112, "github/settings", json!({})).await;
        let confirm = asked["result"]["confirm"].clone();
        elsewhere("https://third.test/v1");
        let old = json!({"use": "there", "confirm": confirm});
        let again = request(&mut second, 113, "github/settings", old).await;
        assert_eq!(again["result"]["outcome"], "addresses", "{again}");
        assert_eq!(
            settings_of(&folder)["providers"]["one"]["base_url"],
            address.as_str()
        );
        let new = json!({"confirm": again["result"]["confirm"]});
        let taken = request(&mut second, 114, "github/settings", new).await;
        assert_eq!(taken["result"]["outcome"], "taken", "{taken}");
        assert_eq!(
            settings_of(&folder)["providers"]["one"]["base_url"],
            "https://third.test/v1"
        );

        // With another account the two sides never agreed.
        elsewhere("https://fourth.test/v1");
        hub.lock().unwrap().other_account = true;
        let conflict = request(&mut second, 115, "github/settings", json!({})).await;
        assert_eq!(conflict["result"]["outcome"], "conflict", "{conflict}");
    })
    .await;
}

#[tokio::test]
async fn nothing_is_sent_to_a_public_or_missing_repository_or_without_a_sign_in() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let (_, mut client, _stop) = machine(&api, "alpha").await;
        let none = request(&mut client, 1, "github/settings", json!({})).await;
        assert_eq!(none["error"]["code"], "github_sign_in", "{none}");
        sign_in(&mut client).await;
        hub.lock().unwrap().public = true;
        let public = request(&mut client, 101, "github/settings", json!({})).await;
        assert_eq!(public["error"]["code"], "github_public", "{public}");
        hub.lock().unwrap().missing = true;
        let missing = request(&mut client, 102, "github/settings", json!({})).await;
        assert_eq!(
            missing["error"]["code"], "github_no_repository",
            "{missing}"
        );
        assert!(hub.lock().unwrap().files.is_empty());
        assert!(api
            .requests()
            .iter()
            .all(|request| !request.path.contains("another")));

        request(&mut client, 103, "github/logout", json!({})).await;
        let status = request(&mut client, 104, "github/status", json!({})).await;
        assert_eq!(status["result"]["account"], Value::Null, "{status}");
    })
    .await;
}

#[tokio::test]
async fn chats_go_encrypted_to_another_machine_and_are_continued_there() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let (here, mut first, _first) = machine(&api, "alpha").await;
        let (there, mut second, _second) = machine(&api, "beta").await;
        sign_in(&mut first).await;
        sign_in(&mut second).await;
        let from = Store::open(here.join("inocode.db")).await.expect("store");
        let to = Store::open(there.join("inocode.db")).await.expect("store");
        let picture = here.join("picture.png");
        std::fs::write(&picture, b"the picture").expect("picture");
        let image = Image {
            path: picture.to_string_lossy().into_owned(),
            media_type: "image/png".into(),
            width: 1,
            height: 1,
        };
        let thread = from.start_session(None, "Plans").await.expect("thread");
        from.append(thread, vec![said("a", "a secret word", vec![image])])
            .await
            .expect("message");
        from.start_session(None, "Empty").await.expect("thread");

        let unset = request(&mut first, 100, "github/backup", json!({})).await;
        assert_eq!(unset["error"]["code"], "github_passphrase", "{unset}");
        let word = |text: &str| json!({ "passphrase": text });
        let short = request(&mut first, 101, "github/passphrase", word("short")).await;
        assert_eq!(short["error"]["code"], "github_passphrase", "{short}");
        let set = request(&mut first, 102, "github/passphrase", word("correct horse")).await;
        assert_eq!(set["result"]["first"], true, "{set}");
        let sent = request(&mut first, 103, "github/backup", json!({})).await;
        assert_eq!(sent["result"]["sent"], 1, "{sent}");
        for (name, text) in &hub.lock().unwrap().files {
            assert!(
                !text.contains("secret") && !text.contains("Plans"),
                "{name}"
            );
        }
        let again = request(&mut first, 104, "github/backup", json!({})).await;
        assert_eq!(again["result"]["sent"], 0, "{again}");
        assert_eq!(again["result"]["unchanged"], 1, "{again}");

        let wrong = request(&mut second, 100, "github/passphrase", word("wrong horse!")).await;
        assert_eq!(wrong["error"]["code"], "github_passphrase", "{wrong}");
        let right = request(&mut second, 101, "github/passphrase", word("correct horse")).await;
        assert_eq!(right["result"]["first"], false, "{right}");
        let taken = request(&mut second, 102, "github/restore", json!({})).await;
        assert_eq!(taken["result"]["restored"], 1, "{taken}");
        let threads = to.sessions(None, None, 10).await.expect("threads");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].title, "Plans");
        let copy: SessionId = threads[0].id;
        let messages = to.since(copy, 0, 10).await.expect("messages");
        let Body::User { parts, images, .. } = &messages[0].message.body else {
            panic!("{messages:?}");
        };
        assert_eq!(parts, &["a secret word"]);
        assert!(
            std::path::Path::new(&images[0].path).starts_with(&there),
            "{images:?}"
        );
        assert_eq!(
            std::fs::read(&images[0].path).expect("picture"),
            b"the picture"
        );
        assert_eq!(
            messages[0].created,
            from.since(thread, 0, 10).await.expect("messages")[0].created
        );

        // A copy goes back to nobody, and what is added is taken over.
        let none = request(&mut second, 103, "github/backup", json!({})).await;
        assert_eq!(none["result"]["sent"], 0, "{none}");
        from.append(thread, vec![said("b", "more", Vec::new())])
            .await
            .expect("message");
        request(&mut first, 105, "github/backup", json!({})).await;
        let longer = request(&mut second, 104, "github/restore", json!({})).await;
        assert_eq!(longer["result"]["extended"], 1, "{longer}");
        assert_eq!(to.since(copy, 0, 10).await.expect("messages").len(), 2);

        // Continued on both, neither side is written over.
        to.append(copy, vec![said("c", "mine", Vec::new())])
            .await
            .expect("message");
        from.append(thread, vec![said("d", "theirs", Vec::new())])
            .await
            .expect("message");
        request(&mut first, 106, "github/backup", json!({})).await;
        let both = request(&mut second, 105, "github/restore", json!({})).await;
        assert_eq!(both["result"]["restored"], 1, "{both}");
        assert_eq!(to.since(copy, 0, 10).await.expect("messages").len(), 3);
        assert_eq!(to.sessions(None, None, 10).await.expect("threads").len(), 2);
        let own = request(&mut second, 106, "github/backup", json!({})).await;
        assert_eq!(own["result"]["sent"], 1, "{own}");

        // A machine that lost its database gets its own chats back too.
        let (_, mut anew, _anew) = machine(&api, "alpha").await;
        sign_in(&mut anew).await;
        request(&mut anew, 100, "github/passphrase", word("correct horse")).await;
        let before = hub.lock().unwrap().files.len();
        let back = request(&mut anew, 101, "github/restore", json!({})).await;
        assert_eq!(back["result"]["restored"], 2, "{back}");
        request(&mut anew, 102, "github/backup", json!({})).await;
        assert_eq!(hub.lock().unwrap().files.len(), before);
    })
    .await;
}

#[tokio::test]
async fn the_automatic_backup_runs_once_it_is_on_and_an_hour_has_passed() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let (folder, core) = core_of(&api, "alpha", 0).await;
        let (addr, _stop, _handle) = start_server(Arc::clone(&core)).await;
        let mut client = connect(addr).await;
        sign_in(&mut client).await;
        let store = Store::open(folder.join("inocode.db")).await.expect("store");
        let thread = store.start_session(None, "Plans").await.expect("thread");
        let add = |id: &'static str| store.append(thread, vec![said(id, "a word", Vec::new())]);
        add("a").await.expect("message");
        let word = json!({ "passphrase": "correct horse" });
        request(&mut client, 100, "github/passphrase", word).await;
        let sent = || hub.lock().unwrap().files.len();
        let before = sent();
        assert!(!core.github_backup_if_due().await.expect("off"));
        assert_eq!(sent(), before);

        let on = json!({ "server": { "github_backup": true } });
        let set = request(&mut client, 101, "settings/set", on).await;
        assert!(set.get("error").is_none(), "{set}");
        assert!(core.github_backup_if_due().await.expect("first"));
        assert_eq!(sent(), before + 1);
        assert!(!core.github_backup_if_due().await.expect("too soon"));
        let status = request(&mut client, 102, "github/status", json!({})).await;
        assert_eq!(status["result"]["auto_backup"], true, "{status}");
        assert_eq!(status["result"]["last_backup"]["sent"], 1, "{status}");

        add("b").await.expect("message");
        let kept = folder.join("github-backup.json");
        std::fs::write(&kept, json!({ "at": 0 }).to_string()).expect("kept");
        assert!(core.github_backup_if_due().await.expect("an hour later"));
        let status = request(&mut client, 103, "github/status", json!({})).await;
        assert_eq!(status["result"]["last_backup"]["sent"], 1, "{status}");

        // A failure is kept, and is not tried again at once.
        std::fs::write(&kept, json!({ "at": 0 }).to_string()).expect("kept");
        request(&mut client, 104, "github/logout", json!({})).await;
        assert!(core.github_backup_if_due().await.is_err());
        assert!(!core.github_backup_if_due().await.expect("too soon"));
        let status = request(&mut client, 105, "github/status", json!({})).await;
        assert!(
            status["result"]["last_backup"]["error"]["code"].is_string(),
            "{status}"
        );
    })
    .await;
}

#[tokio::test]
async fn a_backup_outlives_lost_pictures_older_databases_and_another_passphrase() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let (here, mut first, _first) = machine(&api, "alpha").await;
        sign_in(&mut first).await;
        let word = |text: &str| json!({ "passphrase": text });
        request(&mut first, 100, "github/passphrase", word("correct horse")).await;
        let from = Store::open(here.join("inocode.db")).await.expect("store");
        let picture = here.join("picture.png");
        std::fs::write(&picture, b"the picture").expect("picture");
        let image = Image {
            path: picture.to_string_lossy().into_owned(),
            media_type: "image/png".into(),
            width: 1,
            height: 1,
        };
        let thread = from.start_session(None, "Plans").await.expect("thread");
        from.append(thread, vec![said("a", "one", vec![image])])
            .await
            .expect("message");
        let sent = request(&mut first, 101, "github/backup", json!({})).await;
        assert_eq!(sent["result"]["sent"], 1, "{sent}");
        std::fs::remove_file(&picture).expect("removed");
        let same = request(&mut first, 102, "github/backup", json!({})).await;
        assert_eq!(same["result"]["unchanged"], 1, "{same}");

        // The database as it is now comes back later.
        let copy = here.join("copy.db");
        let kept = request(&mut first, 103, "store/backup", json!({"path": copy})).await;
        assert!(copy.is_file(), "{kept}");
        from.append(thread, vec![said("b", "two", Vec::new())])
            .await
            .expect("message");
        request(&mut first, 104, "github/backup", json!({})).await;
        let before = hub.lock().unwrap().files.clone();

        let (older, mut second, _second) = machine_from(&api, &copy).await;
        sign_in(&mut second).await;
        request(&mut second, 100, "github/passphrase", word("correct horse")).await;
        let old = Store::open(older.join("inocode.db")).await.expect("store");
        let none = request(&mut second, 101, "github/backup", json!({})).await;
        assert_eq!(none["result"]["sent"], 0, "{none}");
        let back = request(&mut second, 102, "github/restore", json!({})).await;
        assert_eq!(back["result"]["extended"], 1, "{back}");
        let messages = old.since(thread, 0, 10).await.expect("messages");
        assert_eq!(messages.len(), 2);
        assert_eq!(hub.lock().unwrap().files, before);

        // Rewound and continued to the same length, it is a chat of its own.
        old.rewind_session(thread, messages[1].seq)
            .await
            .expect("rewound");
        old.append(thread, vec![said("c", "another way", Vec::new())])
            .await
            .expect("message");
        let own = request(&mut second, 103, "github/backup", json!({})).await;
        assert_eq!(own["result"]["sent"], 1, "{own}");
        {
            let files = &hub.lock().unwrap().files;
            assert_eq!(files.len(), before.len() + 1);
            assert!(before
                .iter()
                .all(|(name, text)| files.get(name) == Some(text)));
        }

        // With a new key the files are sent again under it.
        hub.lock().unwrap().files.remove("chats/key.json");
        request(&mut first, 105, "github/passphrase", word("another horse")).await;
        let anew = request(&mut first, 106, "github/backup", json!({})).await;
        assert_eq!(anew["result"]["sent"], 1, "{anew}");
        let same = request(&mut first, 107, "github/backup", json!({})).await;
        assert_eq!(same["result"]["unchanged"], 1, "{same}");
    })
    .await;
}

/// Runs `prompt` in `thread`, accepting every question, and returns the
/// events.
async fn turn(client: &mut Client, id: u64, thread: i64, prompt: &str) -> Vec<Value> {
    let start = json!({"id": id, "method": "turn/start",
        "params": {"thread_id": thread, "prompt": prompt}});
    client.1.write_json(id, &start).await.expect("send");
    let mut events = Vec::new();
    loop {
        let (stream, event): (u64, Value) = client.0.read_json().await.expect("frame");
        if stream != id {
            continue;
        }
        if event["event"] == "elicitation" {
            let answer = json!({"id": id + 500, "method": "turn/answer", "params": {
                "thread_id": thread, "elicitation": event["elicitation"]["id"], "action": "accept"
            }});
            client.1.write_json(id + 500, &answer).await.expect("send");
        }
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

fn asked(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["event"] == "elicitation")
        .map(|event| {
            event["elicitation"]["reason"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect()
}

#[tokio::test]
async fn a_model_works_on_another_machine_once_the_person_allowed_it() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let (there, core) = core_of(&api, "m", port).await;
        // Of "open sesame" with one round: the real count takes seconds in an
        // unoptimized build.
        let hash = "pbkdf2-sha256$1$c2FsdA$MMxBA/T62rlHycJ+8cFgRZ6DIXBhZVwEBhQhliMnsk0".to_string();
        let (_stop_remote, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(inocode_server::run_remote(
            listener,
            Arc::clone(&core),
            hash,
            async {
                let _ = stopped.await;
            },
        ));
        let (addr, _stop_there, _server) = start_server(core).await;
        let mut other = connect(addr).await;
        let (_, core) = core_of(&api, "m", 9).await;
        let (addr, _stop_here, _server) = start_server(core).await;
        let mut client = connect(addr).await;
        sign_in(&mut other).await;
        sign_in(&mut client).await;

        let own = json!({"name": "Here", "address": "127.0.0.1"});
        request(&mut client, 100, "github/register", own).await;
        let own = json!({"name": "There", "address": "127.0.0.1"});
        let listed = request(&mut other, 100, "github/register", own).await;
        assert_eq!(
            listed["result"]["machines"].as_array().map(Vec::len),
            Some(2),
            "{listed}"
        );
        let listed = request(&mut client, 101, "github/machines", json!({})).await;
        assert_eq!(listed["result"]["machines"][0]["here"], true, "{listed}");
        assert_eq!(
            listed["result"]["machines"][1]["password_set"], false,
            "{listed}"
        );
        for address in ["127.0.0.1:9000", "fd00::1]"] {
            let own = json!({"name": "There", "address": address});
            let refused = request(&mut other, 101, "github/register", own).await;
            assert_eq!(refused["error"]["code"], "invalid_params", "{refused}");
        }
        let elsewhere = json!({"machine": "There", "password": "open sesame",
            "endpoint": "127.0.0.1:1"});
        let refused = request(&mut client, 107, "github/machines/password", elsewhere).await;
        assert_eq!(refused["error"]["code"], "machine_failed", "{refused}");
        let word = |text: &str| json!({"machine": "There", "password": text});
        let wrong = request(&mut client, 102, "github/machines/password", word("no")).await;
        assert_eq!(wrong["error"]["code"], "machine_failed", "{wrong}");
        let right = request(
            &mut client,
            103,
            "github/machines/password",
            word("open sesame"),
        )
        .await;
        assert_eq!(right["result"]["password_set"], true, "{right}");
        for text in hub.lock().unwrap().files.values() {
            assert!(!text.contains("open sesame"));
        }

        let started = request(&mut client, 104, "thread/start", json!({})).await;
        let thread = started["result"]["thread_id"].as_i64().expect("thread");
        name_thread(&mut client, thread).await;
        let at = format!("AT[{}]AT", there.display());
        // Even where nothing else is asked.
        let full = json!({"thread_id": thread, "mode": "full"});
        request(&mut client, 105, "thread/settings", full).await;
        let events = turn(&mut client, 200, thread, &format!("please run {at}")).await;
        let questions = asked(&events);
        assert_eq!(questions.len(), 1, "{events:?}");
        assert!(
            questions[0].contains("first use of your machine There"),
            "{questions:?}"
        );
        let told = events.iter().map(Value::to_string).collect::<String>();
        assert!(
            told.contains("it said: Folder there") || told.contains("from-there"),
            "{told}"
        );
        assert!(told.contains("from-there"), "{told}");

        let events = turn(&mut client, 201, thread, &format!("please hand on {at}")).await;
        assert!(asked(&events).is_empty(), "{events:?}");
        let told = events.iter().map(Value::to_string).collect::<String>();
        assert!(told.contains("the work is done"), "{told}");
        let threads = request(&mut other, 300, "thread/list", json!({})).await;
        assert_eq!(
            threads["result"]["threads"].as_array().map(Vec::len),
            Some(2),
            "{threads}"
        );

        // Another address is another machine: neither the approval nor the
        // password goes there.
        for text in hub.lock().unwrap().files.values_mut() {
            *text = text.replace(&format!("\"port\": {port}"), "\"port\": 9");
        }
        let moved = request(&mut client, 106, "github/machines", json!({})).await;
        assert_eq!(
            moved["result"]["machines"][1]["password_set"], false,
            "{moved}"
        );
        let events = turn(&mut client, 202, thread, &format!("please run {at}")).await;
        assert_eq!(asked(&events).len(), 1, "{events:?}");
        let told = events.iter().map(Value::to_string).collect::<String>();
        assert!(told.contains("is not known here"), "{told}");
    })
    .await;
}

/// The app beside the server of a phone: it has the app Notes, and keeps
/// what it was asked.
fn phone() -> (Arc<Bridge>, Arc<Mutex<Vec<Value>>>) {
    let (asked, asks) = std::io::pipe().expect("pipe");
    let (answers, mut answer) = std::io::pipe().expect("pipe");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&requests);
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(asked).lines().map_while(Result::ok) {
            let request: Value = serde_json::from_str(&line).expect("request");
            let mut reply = json!({"id": request["id"]});
            match request["op"].as_str().expect("op") {
                "app" if request["params"]["name"] == "Notes" => {
                    reply["result"] = json!({"package": "org.notes", "label": "Notes"});
                }
                "app" => reply["error"] = json!("no app is named so"),
                "screen" => reply["result"] = json!({"text": "[1] Button \"Save\""}),
                _ => reply["result"] = Value::Null,
            }
            kept.lock().unwrap().push(request);
            if writeln!(answer, "{reply}").is_err() {
                return;
            }
        }
    });
    (
        Bridge::new(std::io::BufReader::new(answers), asks, || ()),
        requests,
    )
}

#[tokio::test]
async fn a_phone_is_operated_only_in_the_apps_the_person_allowed() {
    with_timeout(async {
        let (hub, api) = hub().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let (there, core) = core_of(&api, "m", port).await;
        let (bridge, requests) = phone();
        let core = Arc::new(
            Arc::into_inner(core)
                .expect("the only one")
                .with_phone(bridge),
        );
        let hash = "pbkdf2-sha256$1$c2FsdA$MMxBA/T62rlHycJ+8cFgRZ6DIXBhZVwEBhQhliMnsk0".to_string();
        let (_stop_remote, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(inocode_server::run_remote(
            listener,
            Arc::clone(&core),
            hash,
            async {
                let _ = stopped.await;
            },
        ));
        let (addr, _stop_there, _server) = start_server(core).await;
        let mut phone = connect(addr).await;
        let (_, core) = core_of(&api, "m", 9).await;
        let (addr, _stop_here, _server) = start_server(core).await;
        let mut client = connect(addr).await;
        sign_in(&mut phone).await;
        sign_in(&mut client).await;

        let own = json!({"name": "Here", "address": "127.0.0.1"});
        request(&mut client, 100, "github/register", own).await;
        let own = json!({"name": "There", "address": "127.0.0.1"});
        request(&mut phone, 100, "github/register", own).await;
        let system = format!("\"os\": \"{} ", std::env::consts::OS);
        for text in hub.lock().unwrap().files.values_mut() {
            if text.contains("\"There\"") {
                *text = text.replace(&system, "\"os\": \"android ");
            }
        }
        request(&mut client, 101, "github/machines", json!({})).await;
        let word = json!({"machine": "There", "password": "open sesame"});
        let set = request(&mut client, 102, "github/machines/password", word).await;
        assert_eq!(set["result"]["password_set"], true, "{set}");

        let screens = || {
            let mut requests = requests.lock().unwrap();
            let screens: Vec<Value> = requests
                .drain(..)
                .filter(|request| request["op"] == "screen")
                .map(|mut request| request["params"].take())
                .collect();
            screens
        };
        for (there, client) in [(false, &mut phone), (true, &mut client)] {
            let started = request(client, 104, "thread/start", json!({})).await;
            let thread = started["result"]["thread_id"].as_i64().expect("thread");
            name_thread(client, thread).await;
            let full = json!({"thread_id": thread, "mode": "full"});
            request(client, 105, "thread/settings", full).await;
            let touch = |call: Value| {
                let mut call = call;
                call["there"] = json!(there);
                format!("please touch {call}")
            };

            // Nothing is touched before an app is opened, and none is
            // opened, in any mode, before the person allowed it.
            let tap = touch(json!({"action": "tap", "element": 1}));
            let events = turn(client, 200, thread, &tap).await;
            assert!(asked(&events).is_empty(), "{events:?}");
            assert!(screens().is_empty());
            let open = touch(json!({"action": "open", "app": "Notes"}));
            let events = turn(client, 201, thread, &open).await;
            let questions = asked(&events);
            assert_eq!(questions.len(), 1, "{events:?}");
            assert!(questions[0].contains("Notes (org.notes)"), "{questions:?}");
            assert_eq!(screens()[0]["allowed"], json!(["org.notes"]));
            let events = turn(client, 202, thread, &tap).await;
            assert!(asked(&events).is_empty(), "{events:?}");
            let told = events.iter().map(Value::to_string).collect::<String>();
            assert!(told.contains("Save"), "{told}");
            assert_eq!(screens()[0]["action"], "tap");
        }

        // A phone has no sandbox: each command there is asked about.
        let started = request(&mut client, 106, "thread/start", json!({})).await;
        let thread = started["result"]["thread_id"].as_i64().expect("thread");
        name_thread(&mut client, thread).await;
        let full = json!({"thread_id": thread, "mode": "full"});
        request(&mut client, 107, "thread/settings", full).await;
        let run = format!("please run AT[{}]AT", there.display());
        let first = turn(&mut client, 203, thread, &run).await;
        assert_eq!(asked(&first).len(), 1, "{first:?}");
        let again = turn(&mut client, 204, thread, &run).await;
        let questions = asked(&again);
        assert_eq!(questions.len(), 1, "{again:?}");
        assert!(questions[0].contains("without a sandbox"), "{questions:?}");
        // Also when the list on GitHub says it is another system now.
        for text in hub.lock().unwrap().files.values_mut() {
            *text = text.replace("\"os\": \"android ", "\"os\": \"linux ");
        }
        let machines = request(&mut client, 108, "github/machines", json!({})).await;
        assert!(machines.to_string().contains("linux "), "{machines}");
        let events = turn(&mut client, 205, thread, &run).await;
        assert_eq!(asked(&events).len(), 1, "{events:?}");
    })
    .await;
}
