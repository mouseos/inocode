//! The sign-in to GitHub and the shared settings, over real TCP against a
//! stand-in for GitHub (docs/evidence/github-sync.md).

use crate::support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use inocode_core::conversation::{Body, Image, Message, Speaker};
use inocode_core::github::Endpoints;
use inocode_core::store::{SessionId, Store};
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// One repository: its files, and a commit number that grows.
#[derive(Default)]
struct Hub {
    public: bool,
    missing: bool,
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

fn answer(hub: &mut Hub, request: &MockRequest) -> MockReply {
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
        "/user" => ok(json!({"login": "someone"})),
        "/user/installations?per_page=100" => ok(json!({"installations": [{"id": 7}]})),
        "/user/installations/7/repositories?per_page=100&page=1" => {
            let list = if hub.missing {
                json!([])
            } else {
                json!([{"name": "inocode-sync", "full_name": "someone/inocode-sync",
                    "private": !hub.public, "default_branch": "main"}])
            };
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
    let api = start_mock(move |request: &MockRequest| answer(&mut kept.lock().unwrap(), request)).await;
    (hub, api)
}

/// A machine of its own that prefers `model`.
async fn machine(api: &MockApi, model: &str) -> (std::path::PathBuf, Client, Stop) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder =
        crate::support::output().join(format!("inocode-github-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("folder");
    let settings = json!({
        "providers": {"one": {"kind": "openai", "base_url": "http://127.0.0.1:9/v1",
            "default_model": "m", "active_account": format!("account of {model}")}},
        "default": {"provider": "one", "model": model},
        "server": {"port": 9000 + index},
    });
    std::fs::write(folder.join("settings.json"), settings.to_string()).expect("settings");
    inocode_core::secrets::set_mode(inocode_core::secrets::StoreMode::Plaintext);
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    let core = Core::new()
        .with_store(store)
        .with_credentials(folder.join("auth.json"))
        .with_github(Endpoints {
            web: api.base_url.trim_end_matches("/v1").into(),
            api: api.base_url.trim_end_matches("/v1").into(),
            client_id: "test-client".into(),
        });
    let (addr, stop, _server) = start_server(Arc::new(core)).await;
    (folder, connect(addr).await, stop)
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
    call(client, id, json!({"id": id, "method": method, "params": params})).await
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
        assert!(!file.contains("active_account") && !file.contains("\"server\""), "{file}");
        assert!(hub.lock().unwrap().refreshed >= 1, "the ended token was renewed");

        // The two never agreed, so the person chooses.
        let conflict = request(&mut second, 100, "github/settings", json!({})).await;
        assert_eq!(conflict["result"], json!({"outcome": "conflict", "sections": ["default"]}));
        assert_eq!(settings_of(&folder)["default"]["model"], "beta");
        let taken = request(&mut second, 101, "github/settings", json!({"use": "there"})).await;
        assert_eq!(taken["result"]["outcome"], "taken", "{taken}");
        let kept = settings_of(&folder);
        assert_eq!(kept["default"]["model"], "alpha");
        assert_eq!(kept["providers"]["one"]["active_account"], "account of beta");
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
        assert_eq!(missing["error"]["code"], "github_no_repository", "{missing}");
        assert!(hub.lock().unwrap().files.is_empty());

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
            assert!(!text.contains("secret") && !text.contains("Plans"), "{name}");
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
        assert!(std::path::Path::new(&images[0].path).starts_with(&there), "{images:?}");
        assert_eq!(std::fs::read(&images[0].path).expect("picture"), b"the picture");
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
        assert_eq!(both["result"]["errors"].as_array().map(Vec::len), Some(1), "{both}");
        assert_eq!(to.since(copy, 0, 10).await.expect("messages").len(), 3);
        let own = request(&mut second, 106, "github/backup", json!({})).await;
        assert_eq!(own["result"]["sent"], 1, "{own}");
    })
    .await;
}
