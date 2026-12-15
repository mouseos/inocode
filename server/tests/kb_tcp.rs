//! The knowledge base requests of the screen over real TCP: overview, pages,
//! tags, index, checklists, prohibitions and their relaxations, failure
//! records and candidates, the `kb_changed` notice, and `/kb`
//! (docs/evidence/kb-screens.md).

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use inocode_core::store::{NewNote, NoteKind, Source, Store};
use inocode_core::Core;
use serde_json::{json, Value};
use support::*;

/// A folder of its own for each test, with settings and a project folder.
fn folder() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let index = NEXT.fetch_add(1, Ordering::SeqCst);
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-kb-{}-{index}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("demo-project")).expect("folder");
    std::fs::write(
        folder.join("settings.json"),
        json!({"language": "Japanese"}).to_string(),
    )
    .expect("settings");
    folder
}

async fn core_in(folder: &std::path::Path) -> (Arc<Core>, Store) {
    let store = Store::open(folder.join("inocode.db")).await.expect("store");
    (Arc::new(Core::new().with_store(store.clone())), store)
}

async fn request(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    call(
        client,
        id,
        json!({"id": id, "method": method, "params": params}),
    )
    .await
}

/// The result of a request that must succeed.
async fn ok(client: &mut Client, id: u64, method: &str, params: Value) -> Value {
    let answer = request(client, id, method, params).await;
    assert!(answer.get("error").is_none(), "{method}: {answer}");
    answer["result"].clone()
}

fn with(cwd: &str, mut params: Value) -> Value {
    params["cwd"] = json!(cwd);
    params
}

#[tokio::test]
async fn overview_pages_tags_index_and_checklists_are_kept_by_project() {
    with_timeout(async {
        let folder = folder();
        let (core, _) = core_in(&folder).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let mut watcher = connect(addr).await;
        watcher
            .1
            .write_json(5, &json!({"id": 5, "method": "thread/status/subscribe", "params": {}}))
            .await
            .expect("subscribe");
        assert_eq!(next_message(&mut watcher, 5).await["event"], "started");
        let project = folder.join("demo-project");
        let cwd = project.to_string_lossy().into_owned();
        let cwd = cwd.as_str();

        let named = ok(&mut client, 1, "kb/project/get", with(cwd, json!({}))).await;
        assert_eq!(named["name"], "demo-project", "{named}");
        let missing = request(&mut client, 2, "kb/overview/read", json!({})).await;
        assert_eq!(missing["error"]["code"], "invalid_params", "{missing}");

        let empty = ok(&mut client, 3, "kb/overview/read", with(cwd, json!({}))).await;
        assert_eq!((&empty["text"], &empty["rev"]), (&json!(""), &json!("r0")));
        let text = "# demo-project\n目的: 試す\n[API の契約] と [SQLite のロック] を参照。";
        let written = ok(
            &mut client,
            4,
            "kb/overview/write",
            with(cwd, json!({"text": text, "baseRev": "r0"})),
        )
        .await;
        assert_eq!(written["rev"], "r1");
        let changed = next_message(&mut watcher, 5).await;
        assert_eq!(changed["event"], "kb_changed", "{changed}");
        assert_eq!(changed["params"], json!({"cwd": cwd, "area": "overview"}));
        let stale = request(
            &mut client,
            6,
            "kb/overview/write",
            with(cwd, json!({"text": "x", "baseRev": "r0"})),
        )
        .await;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");
        assert!(stale["error"]["message"].as_str().unwrap().contains("conflict"));
        let read = ok(&mut client, 7, "kb/overview/read", with(cwd, json!({}))).await;
        assert_eq!((&read["text"], &read["rev"]), (&json!(text), &json!("r1")));

        let body = "#調査 #決定\n[WAL の設定] を見る。\n> quote:src_0001: database is locked\n";
        let page = ok(
            &mut client,
            8,
            "kb/page/write",
            with(cwd, json!({"title": "SQLite のロック", "body": body, "by": "user", "confirm": true})),
        )
        .await;
        assert_eq!(page["rev"], "r1", "{page}");
        assert_eq!(page["title"], "SQLite のロック");
        assert_eq!(page["tags"], json!(["調査", "決定"]));
        assert_eq!(page["links"], json!([{"title": "WAL の設定", "exists": false}]));
        assert_eq!(page["quoteErrors"], json!([]));
        assert_eq!(next_message(&mut watcher, 5).await["params"]["area"], "page");
        let again = request(
            &mut client,
            9,
            "kb/page/write",
            with(cwd, json!({"title": "SQLite のロック", "body": "x"})),
        )
        .await;
        assert_eq!(again["error"]["code"], "conflict", "{again}");
        ok(
            &mut client,
            10,
            "kb/page/write",
            with(cwd, json!({"title": "WAL の設定", "body": "#調査\nWAL にする。[SQLite のロック]"})),
        )
        .await;
        let edited = ok(
            &mut client,
            11,
            "kb/page/write",
            with(cwd, json!({"title": "SQLite のロック", "body": format!("{body}追記"),
                             "baseRev": "r1", "by": "user", "confirm": false})),
        )
        .await;
        assert_eq!(edited["rev"], "r2");
        let stale = request(
            &mut client,
            12,
            "kb/page/write",
            with(cwd, json!({"title": "SQLite のロック", "body": "y", "baseRev": "r1"})),
        )
        .await;
        assert_eq!(stale["error"]["code"], "conflict", "{stale}");

        let read = ok(&mut client, 13, "kb/page/read", with(cwd, json!({"title": "SQLite のロック"}))).await;
        assert_eq!(read["rev"], "r2", "{read}");
        assert_eq!(read["confirmed"], false);
        assert_eq!(read["links"], json!([{"title": "WAL の設定", "exists": true}]));
        assert_eq!(read["backlinks"], json!(["WAL の設定", "概要"]));
        assert_eq!(read["quotes"][0]["text"], "database is locked");
        assert_eq!(read["quotes"][0]["sourceRef"], "src_0001");
        let revs: Vec<&Value> = read["revs"].as_array().unwrap().iter().map(|r| &r["rev"]).collect();
        assert_eq!(revs, [&json!("r2"), &json!("r1")]);
        assert_eq!(read["revs"][0]["by"], "user");

        let listed = ok(
            &mut client,
            14,
            "kb/page/list",
            with(cwd, json!({"query": null, "tag": null, "limit": 100, "cursor": null})),
        )
        .await;
        let pages = listed["pages"].as_array().unwrap();
        let mut titles: Vec<&str> = pages.iter().map(|p| p["title"].as_str().unwrap()).collect();
        titles.sort();
        assert_eq!(titles, ["SQLite のロック", "WAL の設定"], "{listed}");
        let locking = pages.iter().find(|p| p["title"] == "SQLite のロック").unwrap();
        assert_eq!(locking["snippet"], "[WAL の設定] を見る。 追記");
        assert_eq!((&locking["by"], &locking["confirmed"]), (&json!("user"), &json!(false)));
        let by_tag = ok(&mut client, 15, "kb/page/list", with(cwd, json!({"tag": "決定"}))).await;
        assert_eq!(by_tag["pages"].as_array().unwrap().len(), 1, "{by_tag}");
        let by_query = ok(&mut client, 16, "kb/page/list", with(cwd, json!({"query": "wal にする"}))).await;
        assert_eq!(by_query["pages"][0]["title"], "WAL の設定", "{by_query}");
        let tags = ok(&mut client, 17, "kb/tag/list", with(cwd, json!({"prefix": ""}))).await;
        assert_eq!(tags["tags"], json!([{"tag": "調査", "count": 2}, {"tag": "決定", "count": 1}]));
        let tags = ok(&mut client, 18, "kb/tag/list", with(cwd, json!({"prefix": "決"}))).await;
        assert_eq!(tags["tags"], json!([{"tag": "決定", "count": 1}]));

        // Checklists: the lead's role is there before any item; items are
        // replaced by role and keep their state.
        let lists = ok(&mut client, 19, "kb/checklist/list", with(cwd, json!({}))).await;
        assert_eq!(lists, json!({"roles": ["リード"], "items": []}));
        let items = ok(
            &mut client,
            20,
            "kb/checklist/write",
            with(cwd, json!({"role": "実装", "items": [
                {"id": null, "text": "テストを走らせる", "when": "afterChange", "check": "user", "origin": null},
                {"id": null, "text": "報告の前に見直す", "when": "beforeReport", "check": "self", "origin": null},
            ]})),
        )
        .await;
        assert_eq!(next_message(&mut watcher, 5).await["params"]["area"], "page");
        assert_eq!(next_message(&mut watcher, 5).await["params"]["area"], "page");
        assert_eq!(next_message(&mut watcher, 5).await["params"]["area"], "checklist");
        let first = items["items"][0]["id"].as_str().unwrap().to_string();
        let second = items["items"][1]["id"].as_str().unwrap().to_string();
        ok(
            &mut client,
            21,
            "kb/checklist/setDone",
            with(cwd, json!({"role": "実装", "itemId": first, "done": true})),
        )
        .await;
        let lists = ok(&mut client, 22, "kb/checklist/list", with(cwd, json!({"role": "実装"}))).await;
        assert_eq!(lists["roles"], json!(["リード", "実装"]));
        assert_eq!(lists["items"][0]["done"], true, "{lists}");
        assert_eq!(lists["items"][0]["when"], "afterChange");
        assert_eq!(lists["items"][1]["check"], "self");
        let machine = request(
            &mut client,
            23,
            "kb/checklist/write",
            with(cwd, json!({"role": "実装", "items": [{"id": null, "text": "x", "check": "machine"}]})),
        )
        .await;
        assert_eq!(machine["error"]["code"], "invalid_params", "{machine}");
        ok(
            &mut client,
            24,
            "kb/checklist/write",
            with(cwd, json!({"role": "実装", "items": [
                {"id": first, "text": "テストを走らせる", "when": "afterChange", "check": "user", "origin": null},
            ]})),
        )
        .await;
        let lists = ok(&mut client, 25, "kb/checklist/list", with(cwd, json!({"role": "実装"}))).await;
        assert_eq!(lists["items"].as_array().unwrap().len(), 1, "{lists}");
        assert_eq!((&lists["items"][0]["id"], &lists["items"][0]["done"]), (&json!(first), &json!(true)));
        let gone = request(
            &mut client,
            26,
            "kb/checklist/setDone",
            with(cwd, json!({"itemId": second, "done": true})),
        )
        .await;
        assert_eq!(gone["error"]["code"], "invalid_params", "{gone}");
        ok(
            &mut client,
            27,
            "kb/checklist/write",
            with(cwd, json!({"role": "実装", "items": [
                {"id": first, "text": "テストを走らせる", "when": "afterChange", "check": "user", "origin": null},
                {"id": null, "text": "差分を読む", "when": "beforeReport", "check": "user", "origin": null},
            ]})),
        )
        .await;

        let index = ok(&mut client, 28, "kb/index/get", with(cwd, json!({}))).await;
        assert_eq!(index["tags"], json!([{"tag": "調査", "count": 2}, {"tag": "決定", "count": 1}]));
        assert_eq!(index["unresolvedLinks"], json!([{"title": "API の契約", "fromPages": ["概要"]}]));
        assert_eq!(index["openChecklist"], json!([{"role": "実装", "open": 1, "total": 2}]));
        assert_eq!(index["activeProhibitions"], json!([]));
        assert_eq!(index["pageCount"], 2);

        let deleted = ok(&mut client, 29, "kb/page/delete", with(cwd, json!({"title": "WAL の設定"}))).await;
        assert_eq!(deleted["movedTo"], "trash");
        let read = request(&mut client, 30, "kb/page/read", with(cwd, json!({"title": "WAL の設定"}))).await;
        assert_eq!(read["error"]["code"], "invalid_params", "{read}");
        let anew = ok(&mut client, 31, "kb/page/write", with(cwd, json!({"title": "WAL の設定", "body": "新"}))).await;
        assert_eq!(anew["rev"], "r1", "{anew}");

        // Another folder is another project.
        let other = folder.join("other").to_string_lossy().into_owned();
        let elsewhere = ok(&mut client, 32, "kb/page/list", with(&other, json!({}))).await;
        assert_eq!(elsewhere["pages"], json!([]));
        let elsewhere = ok(&mut client, 33, "kb/overview/read", with(&other, json!({}))).await;
        assert_eq!(elsewhere["rev"], "r0");
        let unknown = request(&mut client, 34, "kb/nothing", with(cwd, json!({}))).await;
        assert_eq!(unknown["error"]["code"], "method_not_found", "{unknown}");
    })
    .await;
}

#[tokio::test]
async fn prohibitions_relaxations_failures_and_candidates_come_from_rules_and_notes() {
    with_timeout(async {
        let folder = folder();
        let (core, store) = core_in(&folder).await;
        let project_folder = folder.join("demo-project");
        let cwd = project_folder.to_string_lossy().into_owned();
        let cwd = cwd.as_str();
        let project = store.project(cwd).await.expect("project");
        let other = store.project("elsewhere").await.expect("project");
        let note = |project, kind, title: &str, source| NewNote {
            project: Some(project),
            kind,
            title: title.into(),
            summary: String::new(),
            keywords: String::new(),
            condition: "fastboot の最中".into(),
            body: format!("{title} の本文"),
            source,
            tags: Vec::new(),
        };
        let failure = store
            .add_note(note(project, NoteKind::Lesson, "adb shell が失敗する", Source::Person))
            .await
            .expect("lesson");
        store
            .add_note(note(other, NoteKind::Lesson, "ほかのプロジェクト", Source::Person))
            .await
            .expect("lesson");
        let candidate = store
            .add_note(note(project, NoteKind::Lesson, "提案された教訓", Source::Model))
            .await
            .expect("candidate");
        let imported = store.add_rule(Some(project), "Never push to main.").await.expect("rule");
        let thread = store.start_session(Some(project), "t").await.expect("thread");

        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;

        let failures = ok(
            &mut client,
            1,
            "kb/failure/list",
            with(cwd, json!({"query": null, "status": null})),
        )
        .await;
        assert_eq!(
            failures["failures"],
            json!([{"id": failure.0.to_string(), "title": "adb shell が失敗する",
                    "conditions": "fastboot の最中", "body": "adb shell が失敗する の本文",
                    "summary": "", "status": "verified", "tags": []}])
        );
        let candidates = ok(&mut client, 2, "kb/candidate/list", with(cwd, json!({}))).await;
        assert_eq!(candidates["candidates"][0]["id"], candidate.0.to_string(), "{candidates}");
        assert_eq!(candidates["candidates"][0]["kind"], "failureCase");
        assert_eq!(candidates["candidates"][0]["payload"]["conditions"], "fastboot の最中");
        assert_eq!(candidates["candidates"].as_array().unwrap().len(), 1);
        let approved = ok(
            &mut client,
            3,
            "kb/candidate/approve",
            with(cwd, json!({"id": candidate.0.to_string()})),
        )
        .await;
        assert_eq!(approved["status"], "registered", "{approved}");
        let failures = ok(&mut client, 4, "kb/failure/list", with(cwd, json!({}))).await;
        assert_eq!(failures["failures"].as_array().unwrap().len(), 2, "{failures}");
        let again = request(
            &mut client,
            5,
            "kb/candidate/reject",
            with(cwd, json!({"id": candidate.0.to_string()})),
        )
        .await;
        assert_eq!(again["error"]["code"], "invalid_params", "{again}");
        ok(
            &mut client,
            6,
            "kb/reject",
            with(cwd, json!({"kind": "failureCase", "id": failure.0.to_string(), "by": "user",
                             "reason": "古い"})),
        )
        .await;
        let failures = ok(&mut client, 7, "kb/failure/list", with(cwd, json!({}))).await;
        assert_eq!(failures["failures"][0]["id"], candidate.0.to_string(), "{failures}");
        assert_eq!(failures["failures"].as_array().unwrap().len(), 1);
        let events = store.events(failure).await.expect("events");
        assert!(
            events.iter().any(|e| e.event == "rejected" && e.detail == "古い"),
            "{events:?}"
        );

        let written = ok(
            &mut client,
            8,
            "kb/prohibition/write",
            with(cwd, json!({"id": null, "title": "プロセスを名前で止めない",
                             "reason": "使っているアプリを落とす", "strength": "block",
                             "match": {"commands": ["taskkill /IM"]}, "role": null,
                             "expires": null, "irreversible": false, "origin": {"kind": "ui"}})),
        )
        .await;
        let rule = written["id"].as_str().unwrap().to_string();
        let listed = ok(&mut client, 9, "kb/prohibition/list", with(cwd, json!({"status": "active"}))).await;
        let made = &listed["prohibitions"][0];
        assert_eq!(made["id"], rule, "{listed}");
        assert_eq!(made["title"], "プロセスを名前で止めない");
        assert_eq!(made["reason"], "使っているアプリを落とす");
        assert_eq!(made["strength"], "block");
        assert_eq!(made["match"], json!({"commands": ["taskkill /IM"]}));
        assert_eq!(made["origin"], json!({"kind": "ui"}));
        assert_eq!(listed["prohibitions"][1]["id"], imported.0.to_string());
        assert_eq!(listed["prohibitions"][1]["strength"], "warn");
        let regex = request(
            &mut client,
            10,
            "kb/prohibition/write",
            with(cwd, json!({"title": "x", "strength": "block", "match": {"commands": ["re:x"]}})),
        )
        .await;
        assert_eq!(regex["error"]["code"], "invalid_params", "{regex}");
        ok(
            &mut client,
            11,
            "kb/prohibition/write",
            with(cwd, json!({"id": rule, "title": "プロセスを名前で止めない", "reason": "",
                             "strength": "warn", "match": {"commands": ["taskkill /IM"]}})),
        )
        .await;
        let listed = ok(&mut client, 12, "kb/prohibition/list", with(cwd, json!({"status": "active"}))).await;
        assert_eq!(listed["prohibitions"][0]["strength"], "warn", "{listed}");
        assert_eq!(listed["prohibitions"][0]["reason"], "");
        ok(
            &mut client,
            13,
            "kb/prohibition/write",
            with(cwd, json!({"id": rule, "title": "プロセスを名前で止めない", "reason": "理由",
                             "strength": "block", "match": {"commands": ["taskkill /IM"]}})),
        )
        .await;

        let relaxed = ok(
            &mut client,
            14,
            "kb/relaxation/add",
            with(cwd, json!({"prohibitionId": rule, "effect": "allowOnly",
                             "allow": {"commands": ["taskkill /IM myapp.exe"]}, "scope": "session",
                             "by": "user-ui", "threadId": thread.0.to_string()})),
        )
        .await;
        let relaxation = relaxed["id"].as_str().unwrap().to_string();
        let no_thread = request(
            &mut client,
            15,
            "kb/relaxation/add",
            with(cwd, json!({"prohibitionId": rule, "effect": "allowOnly",
                             "allow": {"commands": ["x"]}, "scope": "request", "by": "user-ui"})),
        )
        .await;
        assert_eq!(no_thread["error"]["code"], "invalid_params", "{no_thread}");
        let index = ok(&mut client, 16, "kb/index/get", with(cwd, json!({}))).await;
        assert_eq!(
            index["activeProhibitions"][0],
            json!({"id": rule, "title": "プロセスを名前で止めない", "strength": "block", "relaxed": true})
        );
        let listed = ok(&mut client, 17, "kb/prohibition/list", with(cwd, json!({"status": "active"}))).await;
        let shown = &listed["prohibitions"][0]["relaxations"][0];
        assert_eq!(shown["id"], relaxation, "{listed}");
        assert_eq!((&shown["scope"], &shown["active"]), (&json!("session"), &json!(true)));
        assert_eq!(shown["allow"], json!({"commands": ["taskkill /IM myapp.exe"]}));
        ok(
            &mut client,
            18,
            "kb/relaxation/revoke",
            with(cwd, json!({"prohibitionId": rule, "relaxationId": relaxation})),
        )
        .await;
        let listed = ok(&mut client, 19, "kb/prohibition/list", with(cwd, json!({"status": "active"}))).await;
        let shown = &listed["prohibitions"][0]["relaxations"][0];
        assert_eq!(shown["active"], false, "{listed}");
        assert!(shown["revokedAt"].is_string());
        let twice = request(&mut client, 20, "kb/relaxation/revoke", with(cwd, json!({"id": relaxation}))).await;
        assert_eq!(twice["error"]["code"], "invalid_params", "{twice}");

        ok(&mut client, 21, "kb/prohibition/retract", with(cwd, json!({"id": rule}))).await;
        let active = ok(&mut client, 22, "kb/prohibition/list", with(cwd, json!({"status": "active"}))).await;
        assert_eq!(active["prohibitions"].as_array().unwrap().len(), 1, "{active}");
        let all = ok(&mut client, 23, "kb/prohibition/list", with(cwd, json!({"status": null}))).await;
        assert_eq!(all["prohibitions"][0]["status"], "retracted", "{all}");
        let foreign = request(
            &mut client,
            24,
            "kb/prohibition/retract",
            with(&folder.join("other").to_string_lossy(), json!({"id": imported.0.to_string()})),
        )
        .await;
        assert_eq!(foreign["error"]["code"], "invalid_params", "{foreign}");
    })
    .await;
}

/// The same knowledge base from the command line: `/kb` in a thread of the
/// project.
#[tokio::test]
async fn the_kb_command_reads_and_changes_the_threads_project() {
    with_timeout(async {
        let folder = folder();
        let (core, _) = core_in(&folder).await;
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;
        let cwd = folder.join("demo-project").to_string_lossy().into_owned();
        let started = ok(&mut client, 1, "thread/start", json!({"project": cwd})).await;
        let thread = started["thread_id"].as_i64().unwrap();
        let mut next = 10;
        let mut run = |text: &str| {
            next += 1;
            (next, json!({"thread_id": thread, "text": text}))
        };

        let (id, params) = run("/kb write メモ\n#決定 本文");
        let written = ok(&mut client, id, "command/run", params).await;
        assert_eq!(written["rev"], "r1", "{written}");
        let (id, params) = run("/kb write メモ\n#決定 直した");
        let written = ok(&mut client, id, "command/run", params).await;
        assert_eq!(written["rev"], "r2", "{written}");
        let (id, params) = run("/kb page メモ");
        let page = ok(&mut client, id, "command/run", params).await;
        assert_eq!(page["body"], "#決定 直した", "{page}");
        let (id, params) = run("/kb overview # 題");
        ok(&mut client, id, "command/run", params).await;
        let (id, params) = run("/kb add 実装 テストを走らせる");
        let added = ok(&mut client, id, "command/run", params).await;
        let item = added["items"][0]["id"].as_str().unwrap().to_string();
        let (id, params) = run(&format!("/kb done {item}"));
        ok(&mut client, id, "command/run", params).await;
        let (id, params) = run("/kb");
        let shown = ok(&mut client, id, "command/run", params).await;
        assert_eq!(shown["overview"]["text"], "# 題", "{shown}");
        assert_eq!(shown["index"]["tags"], json!([{"tag": "決定", "count": 1}]));
        assert_eq!(
            shown["index"]["openChecklist"],
            json!([{"role": "実装", "open": 0, "total": 1}])
        );
        let (id, params) = run(&format!("/kb remove {item}"));
        ok(&mut client, id, "command/run", params).await;
        let (id, params) = run("/kb checklist 実装");
        let listed = ok(&mut client, id, "command/run", params).await;
        assert_eq!(listed["items"], json!([]), "{listed}");

        let (id, params) = run("/kb prohibit block 名前で止めない\n落とすから");
        let made = ok(&mut client, id, "command/run", params).await;
        let rule = made["id"].as_str().unwrap().to_string();
        let (id, params) = run(&format!("/kb relax {rule} session taskkill /IM myapp.exe"));
        let relaxed = ok(&mut client, id, "command/run", params).await;
        let relaxation = relaxed["id"].as_str().unwrap().to_string();
        let (id, params) = run(&format!("/kb revoke {relaxation}"));
        ok(&mut client, id, "command/run", params).await;
        let (id, params) = run("/kb delete メモ");
        let deleted = ok(&mut client, id, "command/run", params).await;
        assert_eq!(deleted["movedTo"], "trash", "{deleted}");
        let (id, params) = run("/kb pages");
        let pages = ok(&mut client, id, "command/run", params).await;
        assert_eq!(pages["pages"], json!([]), "{pages}");
    })
    .await;
}

#[tokio::test]
async fn a_proposed_overview_is_added_to_the_overview_when_approved() {
    with_timeout(async {
        let folder = folder();
        let (core, store) = core_in(&folder).await;
        let cwd = folder.join("demo-project").to_string_lossy().into_owned();
        let cwd = cwd.as_str();
        let project = store.project(cwd).await.expect("project");
        let proposed = |body: &str| NewNote {
            project: Some(project),
            kind: NoteKind::Knowledge,
            title: "Project overview".into(),
            summary: String::new(),
            keywords: String::new(),
            condition: String::new(),
            body: body.into(),
            source: Source::Model,
            tags: vec!["overview".into()],
        };
        let first = store
            .add_note(proposed("A Rust workspace."))
            .await
            .expect("note");
        store
            .set_status(first, "candidate")
            .await
            .expect("candidate");
        let second = store
            .add_note(proposed("Tests: cargo test."))
            .await
            .expect("note");
        store
            .set_status(second, "candidate")
            .await
            .expect("candidate");
        let (addr, _stop, _handle) = start_server(core).await;
        let mut client = connect(addr).await;

        let candidates = ok(&mut client, 1, "kb/candidate/list", with(cwd, json!({}))).await;
        assert_eq!(
            candidates["candidates"][0]["kind"], "overviewAppend",
            "{candidates}"
        );
        assert_eq!(
            candidates["candidates"][1]["payload"]["text"],
            "A Rust workspace."
        );
        for (id, note) in [(2, first), (3, second)] {
            let approved = ok(
                &mut client,
                id,
                "kb/candidate/approve",
                with(cwd, json!({"id": note.0.to_string()})),
            )
            .await;
            assert_eq!(approved["target"]["sub"], "overview", "{approved}");
        }
        let read = ok(&mut client, 4, "kb/overview/read", with(cwd, json!({}))).await;
        assert_eq!(
            read["text"], "A Rust workspace.\n\nTests: cargo test.",
            "{read}"
        );
        assert_eq!(read["rev"], "r2");
        let candidates = ok(&mut client, 5, "kb/candidate/list", with(cwd, json!({}))).await;
        assert_eq!(candidates["candidates"], json!([]), "{candidates}");
    })
    .await;
}
