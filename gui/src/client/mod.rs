//! Client for the InoCode app-server over WebSocket or stdio.
//!
//! The wire format is JSON-RPC without the "jsonrpc" field. One background thread
//! owns the connection: it performs initialize / initialized, lists threads, starts
//! or resumes one, and then serves commands from the UI (prompt, interrupt,
//! approvals, thread switching). Streaming deltas are coalesced to about one
//! flush per frame. If the connection drops it reconnects with a growing delay and
//! resumes the thread that was open.

mod approval;
mod ino;
mod ino_rpc;
mod mock;
mod notify;
mod parse;
mod remote;
mod session;
mod transport;
mod types;

use mock::mock_rpc;
use parse::*;
use serde_json::json;
use session::supervise;
use session::*;
use std::sync::mpsc;
use std::time::Duration;
use transport::*;

/// Starts the id of a row that names files gone from the project; the number of their turn follows.
pub(crate) const GONE: &str = "gone-";

pub use approval::{approval_info, elicitation_questions};
pub(crate) use ino::{home, port, Frames};
pub(crate) use ino_rpc::{gui_provider, server_provider};
pub use parse::{
    approve_by_id_params, clean_title, history_from_thread, is_running, one_line, parse_account,
    parse_models, parse_threads, rate_limit_text, shell_inner, tool_detail, tool_text,
};
pub use transport::{base_client_version, find_inocode, probe_models};
pub use types::*;

const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
const POLL: Duration = Duration::from_millis(8);
const MODELS_STALE: Duration = Duration::from_secs(300);

/// The other server's protocol is used: only when asked for by INOCODE_WS_URL or INOCODE_STDIO=1.
pub fn legacy() -> bool {
    std::env::var("INOCODE_WS_URL").is_ok()
        || std::env::var("INOCODE_STDIO").is_ok_and(|v| v == "1")
}

pub fn spawn(cfg: Config, on_event: impl Fn(Event) + Send + 'static) -> Handle {
    let (tx, rx) = mpsc::channel();
    let legacy = legacy();
    let thread = std::thread::spawn(move || {
        if legacy {
            supervise(cfg, rx, on_event)
        } else {
            ino::supervise(cfg.host, rx, on_event)
        }
    });
    Handle {
        tx,
        thread: std::sync::Mutex::new(Some(thread)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::time::Instant;

    #[test]
    fn command_item_text() {
        let item = json!({"type":"commandExecution","id":"a","command":"dir","status":"completed","exitCode":2});
        assert_eq!(tool_text(&item).unwrap(), "実行: dir — 完了 (終了コード 2)");
        // InoCode's own tools in the history read as they did live
        let own = |tool: &str, args: Value, out: &str| json!({"type":"dynamicToolCall","tool":tool,"arguments":args,"status":"completed","contentItems":[{"type":"inputText","text":out}]});
        assert_eq!(
            tool_text(&own(
                "search_knowledge",
                json!({"query":"WAL"}),
                "{\"count\":2}"
            ))
            .unwrap(),
            "知識を検索しました: WAL — 2 件"
        );
        assert_eq!(
            tool_text(&own("search_evidence", json!({}), "{\"count\":0}")).unwrap(),
            "根拠を検索しました — 0 件"
        );
        assert_eq!(
            tool_text(&own(
                "kb_propose",
                json!({"kind":"failure","title":"copy が失敗"}),
                "{}"
            ))
            .unwrap(),
            "失敗を記録しました: copy が失敗"
        );
        assert_eq!(
            tool_text(&own("kb_prohibit", json!({"title":"out を消さない"}), "{}")).unwrap(),
            "禁止事項を登録しました: out を消さない"
        );
        let thread = json!({"turns":[{"id":"t1","items":[
            own("record_evidence", json!({"claim":"A"}), "{}"),
            {"type":"reasoning","status":"completed"},
            own("record_evidence", json!({"claim":"B"}), "{}"),
            own("record_evidence", json!({"claim":"C"}), "{}"),
            {"type":"agentMessage","text":"done"}]}]});
        let h = history_from_thread(&thread);
        assert_eq!(h.len(), 2, "{h:?}");
        assert_eq!(h[0].text, "根拠を 3 件記録しました");
        assert_eq!(
            h[0].detail,
            "- A
- B
- C"
        );
        // a command of several lines is one line in the row
        let many = json!({"type":"commandExecution","command":"$urls = @{
  'a' = 'x';
  'b' = 'y'
}","status":"completed"});
        assert_eq!(
            tool_text(&many).unwrap(),
            "実行: $urls = @{ 'a' = 'x'; 'b' = 'y' } — 完了"
        );
        assert_eq!(
            tool_text(&json!({"type":"reasoning","status":"completed"})).unwrap(),
            "思考しました"
        );
        assert!(tool_text(&json!({"type":"userMessage"})).is_none());
        let out = json!({"type":"commandExecution","command":"dir","aggregatedOutput":"a\nb"});
        assert_eq!(tool_detail(&out), "$ dir\na\nb");
        let c = json!({"type":"collabAgentToolCall","tool":"wait","status":"inProgress","agentsStates":{"x":{"status":"running","message":null}}});
        assert_eq!(tool_text(&c).unwrap(), "待機中 (1 件実行中)");
    }

    #[test]
    fn a_shell_launch_line_shows_the_command_inside() {
        let c = r#""C:\\WINDOWS\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -NoProfile -Command 'Get-ChildItem -LiteralPath C:\\x'"#;
        assert_eq!(shell_inner(c), r"Get-ChildItem -LiteralPath C:\x");
        assert_eq!(shell_inner(r#"bash -lc "ls -la""#), "ls -la");
        assert_eq!(shell_inner("cargo build"), "cargo build");
        assert_eq!(
            unescape_command(r"\\server\\share a\\b"),
            r"\\server\share a\b"
        );
    }

    #[test]
    fn a_refused_review_is_approved_by_its_id() {
        // the notification as the server sends it when the automatic review refuses
        let n = json!({ "threadId": "t1", "turnId": "u1", "reviewId": "rev-7", "startedAtMs": 1, "completedAtMs": 2,
            "targetItemId": "c1", "decisionSource": "agent",
            "review": { "status": "denied", "riskLevel": "high", "rationale": "writes outside the folder" },
            "action": { "type": "command", "source": "shell", "command": "del x", "cwd": "C:\\w" } });
        assert_eq!(
            approve_by_id_params("t1", &n),
            json!({ "threadId": "t1", "reviewId": "rev-7" })
        );
    }

    #[test]
    fn a_title_is_taken_from_fenced_or_wrapped_json() {
        assert_eq!(
            clean_title("```json\n{\"title\": \"計算の結果\"}\n```").as_deref(),
            Some("計算の結果")
        );
        assert_eq!(
            clean_title("タイトルです: {\"title\":\"abc\"} 以上").as_deref(),
            Some("abc")
        );
        assert_eq!(
            clean_title("```\nplain words\n```").as_deref(),
            Some("plain words")
        );
    }

    #[test]
    fn a_made_title_is_cleaned() {
        assert_eq!(
            clean_title("{\"title\":\"「V100 の調査」\"}").unwrap(),
            "V100 の調査"
        );
        assert_eq!(
            clean_title(
                "\"Fix the build.\"
more"
            )
            .unwrap(),
            "Fix the build."
        );
        assert!(clean_title("  ").is_none());
    }

    #[test]
    fn thinking_and_search_rows_say_what_is_going_on() {
        let r =
            |a: i64, b: Option<i64>| json!({"type":"reasoning","startedAtMs":a,"completedAtMs":b});
        assert_eq!(
            tool_text(&json!({"type":"reasoning"})).unwrap(),
            "思考しています…"
        );
        assert_eq!(tool_text(&r(0, Some(300))).unwrap(), "思考しました");
        assert_eq!(tool_text(&r(0, Some(4200))).unwrap(), "4秒間思考しました");
        let begin = json!({"type":"webSearch","id":"w","query":""});
        assert_eq!(tool_text(&begin).unwrap(), "ウェブを検索しています…");
        let end = json!({"type":"webSearch","id":"w","query":"v100","action":{"type":"search","query":"v100"},
            "results":[{"engine":"bing","title":"T","url":"https://x","snippet":"s"}]});
        assert_eq!(tool_text(&end).unwrap(), "ウェブを検索しました: v100");
        assert_eq!(
            tool_detail(&end),
            "T
https://x
s"
        );
        assert!(is_running("コードを実行しています…") && !is_running("思考しました"));
    }

    #[test]
    fn threads_and_history() {
        let list = json!({"data":[{"id":"t1","preview":"hello\nworld","cwd":"D:\\x\\proj"}]});
        let t = parse_threads(&list);
        assert_eq!(t[0].title, "hello");
        let thread = json!({"turns":[{"items":[
            {"type":"userMessage","id":"u","content":[{"type":"text","text":"hi"}]},
            {"type":"fileChange","id":"f","changes":[{},{}],"status":"completed"},
            {"type":"agentMessage","id":"m","text":"ok"}
        ]}]});
        let h = history_from_thread(&thread);
        assert_eq!(h.len(), 3);
        assert_eq!(h[1].text, "ファイル変更 2 件 — 完了");
    }

    #[test]
    fn missing_binary_message() {
        let e = find_inocode("no-such-dir/inocode-missing.exe").unwrap_err();
        assert!(e.contains("INOCODE_BIN"));
    }

    #[test]
    fn cyber_programs() {
        let m = |programs: &[&str]| ModelInfo {
            id: "m".into(),
            provider: "openai".into(),
            name: "m".into(),
            description: String::new(),
            efforts: vec![],
            default_effort: String::new(),
            hidden: false,
            is_default: false,
            programs: programs.iter().map(|s| s.to_string()).collect(),
            service_tiers: vec![],
            default_service_tier: None,
            min_version: None,
        };
        let sol = m(&["daybreakBlue"]);
        assert_eq!(sol.cyber_program(true), Some("daybreakBlue"));
        assert_eq!(sol.cyber_program(false), None);
        assert!(!sol.has_daybreak_variant());
        assert_eq!(sol.program_for(false), Some("daybreakBlue"));
        let std = m(&["standard"]);
        assert_eq!(std.cyber_program(false), Some("standard"));
        assert!(!std.has_daybreak_variant());
        assert!(m(&["standard", "daybreakBlue"]).has_daybreak_variant());
        assert_eq!(m(&[]).program_for(true), None);
        let mut p = json!({});
        let mut s = Settings {
            model: Some("m".into()),
            programs: vec![sol],
            ..Settings::default()
        };
        s.daybreak = true;
        turn_overrides(&s, false, &mut p);
        assert_eq!(p["cyberAccessProgram"], "daybreakBlue");
        assert!(p.get("approvalPolicy").is_none());
        s.perm = Some(Perm::Guardian);
        turn_overrides(&s, true, &mut p);
        assert_eq!(p["approvalsReviewer"], "auto_review");
        assert_eq!(
            Perm::from_server("never", "dangerFullAccess", "user"),
            Perm::Full
        );
        assert_eq!(
            Perm::from_server("on-request", "workspaceWrite", "auto_review"),
            Perm::Guardian
        );
    }

    #[test]
    fn coding_works_without_choosing_a_permission() {
        // Not chosen: ask for approval, workspace-write, with the folder.
        let mut s = Settings {
            cwd: Some("D:/w".into()),
            ..Settings::default()
        };
        let p = thread_start_params(&s);
        assert_eq!(
            (
                p["approvalPolicy"].as_str(),
                p["sandbox"].as_str(),
                p["cwd"].as_str()
            ),
            (Some("on-request"), Some("workspace-write"), Some("D:/w"))
        );
        let mut turn = json!({});
        turn_overrides(&s, true, &mut turn);
        assert_eq!(turn["approvalPolicy"], "on-request");
        assert_eq!(turn["sandboxPolicy"]["type"], "workspaceWrite");
        // Requirements that forbid it: the server's own values.
        s.allowed_sandboxes = Some(vec!["read-only".into()]);
        s.server_policy = Some("untrusted".into());
        s.server_sandbox = Some("read-only".into());
        let p = thread_start_params(&s);
        assert_eq!(
            (p["approvalPolicy"].as_str(), p["sandbox"].as_str()),
            (Some("untrusted"), Some("read-only"))
        );
        // Custom: what the configuration says; nothing when it says nothing.
        let mut c = Settings {
            perm: Some(Perm::Server),
            server_sandbox: Some("workspace-write".into()),
            ..Settings::default()
        };
        let p = thread_start_params(&c);
        assert_eq!(p["sandbox"], "workspace-write");
        assert!(p.get("approvalPolicy").is_none());
        c.server_sandbox = None;
        assert!(thread_start_params(&c).get("sandbox").is_none());
        // Full access is still what the user chose.
        let full = Settings {
            perm: Some(Perm::Full),
            ..Settings::default()
        };
        assert_eq!(thread_start_params(&full)["sandbox"], "danger-full-access");
    }

    #[test]
    fn a_running_turn_is_found_in_a_resumed_thread() {
        let t = json!({ "turns": [{ "id": "a", "status": "completed" }, { "id": "b", "status": "inProgress" }] });
        assert_eq!(running_turn(&t).as_deref(), Some("b"));
        assert_eq!(
            running_turn(&json!({ "turns": [{ "id": "a", "status": "completed" }] })),
            None
        );
        assert_eq!(running_turn(&json!({})), None);
    }

    #[test]
    fn account_label_has_no_email() {
        let reply = json!({
            "account": { "type": "chatgpt", "email": "someone@example.com", "planType": "pro", "name": "A B" },
            "requiresOpenaiAuth": true
        });
        let (ok, label) = parse_account(&reply);
        assert!(ok);
        assert!(!label.contains('@') && !label.contains("example") && !label.contains("someone"));
        assert_eq!(label, "pro");
        let no_plan = json!({ "account": { "type": "chatgpt", "email": "x@y.zz" } });
        assert_eq!(parse_account(&no_plan).1, "アカウント");
    }

    #[test]
    fn codex_version_parse() {
        assert_eq!(
            parse_codex_version(
                "codex-cli 0.155.0-alpha.16.4
"
            )
            .as_deref(),
            Some("0.155.0")
        );
        assert_eq!(parse_codex_version("nothing here"), None);
    }

    #[test]
    fn approval_wire() {
        let r = approval_result(
            "item/commandExecution/requestApproval",
            &Value::Null,
            Decision::AcceptForSession,
        );
        assert_eq!(r["decision"], "acceptForSession");
        assert!(is_auth_error("unexpected status 401 Unauthorized"));
    }

    /// Live check against a running app-server (WS_URL, or INOCODE_BIN for stdio).
    /// Run with: cargo test live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live() {
        let cfg = Config {
            ws_url: std::env::var("INOCODE_WS_URL")
                .unwrap_or_else(|_| "ws://127.0.0.1:18802".into()),
            stdio_program: std::env::var("INOCODE_BIN").unwrap_or_default(),
            use_stdio: std::env::var("INOCODE_WS_URL").is_err(),
            host: None,
        };
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let h = spawn(cfg, move |e| {
            let _ = tx.lock().unwrap().send(e);
        });
        let mut sent = false;
        let mut text = String::new();
        let deadline = Instant::now() + Duration::from_secs(40);
        while Instant::now() < deadline {
            let Ok(e) = rx.recv_timeout(Duration::from_millis(200)) else {
                continue;
            };
            println!("{e:?}");
            match e {
                Event::Status(s, Level::Ok) if !sent && s == crate::i18n::tr("接続済み") => {
                    sent = true;
                    if std::env::var("LIVE_SETTINGS").is_ok() {
                        // thread/settings/update and thread/metadata/update, without a model call.
                        let st = Settings {
                            model: Some("gpt-5.6-luna".into()),
                            effort: Some("low".into()),
                            service_tier: Some(None),
                            perm: Some(Perm::Guardian),
                            ..Settings::default()
                        };
                        h.send(Command::SetSettings(Box::new(st)));
                        h.send(Command::SetDaybreak(false));
                        std::thread::sleep(Duration::from_secs(3));
                        while let Ok(e) = rx.try_recv() {
                            println!("{e:?}");
                        }
                        break;
                    }
                    if std::env::var("LIVE_PROMPT").is_ok() {
                        h.send(Command::Prompt("hello".into()));
                    } else {
                        // Give the model / account replies time to arrive, then stop.
                        std::thread::sleep(Duration::from_secs(4));
                        while let Ok(e) = rx.try_recv() {
                            println!("{e:?}");
                        }
                        break;
                    }
                }
                Event::Delta(d) => text.push_str(&d),
                Event::TurnDone { .. } => break,
                _ => {}
            }
        }
        println!("TEXT={text}");
        assert!(sent);
    }

    #[test]
    fn thread_list_flags() {
        let list = json!({"data":[
            {"id":"a","preview":"x","cwd":"C:/p","section":{"id":"s","name":"Pinned"},"status":{"type":"active","activeFlags":["waitingOnApproval"]}},
            {"id":"b","preview":"y","cwd":"C:/p","section":null,"status":{"type":"idle"}}
        ],"readStates":{"b":{"firstUnread":{"type":"threadStart"},"revision":"r1"}}});
        let t = parse_threads(&list);
        assert!(t[0].pinned && t[0].status == 4 && !t[0].unread);
        assert!(!t[1].pinned && t[1].unread && t[1].revision == "r1" && t[1].status == 0);
    }
}
