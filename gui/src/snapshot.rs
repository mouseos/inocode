//! A way to look at the window without the mouse, the keyboard or the front: with
//! INOCODE_GUI_SNAPSHOT=<file.png> the app opens the tab INOCODE_GUI_TAB (0 = chat ... 3 = team),
//! waits, writes what the window shows (rendered by the app itself) to the file and quits.

use crate::*;
use std::cell::RefCell;
use std::time::Duration;

thread_local! {
    static TIMERS: RefCell<Vec<slint::Timer>> = const { RefCell::new(Vec::new()) };
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// One step of INOCODE_GUI_PROMPT: "@decide:<answer>" answers the first approval card, "@run-plan"
/// is what the button under a plan does, "@stop" presses the stop button once the answer has begun, "@attach:<file>" attaches a file for the next message,
/// "@side:<question>" asks in the side chat,
/// anything else is sent the way a typed message is.
fn run_step(app: &AppWindow, step: String) {
    if let Some(d) = step.strip_prefix("@decide:") {
        let first = app.global::<AppState>().get_approvals().row_data(0);
        if let Ok(path) = std::env::var("INOCODE_GUI_STEP_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(
                    f,
                    "decide {d}: {}",
                    first
                        .as_ref()
                        .map(|a| a.key.to_string())
                        .unwrap_or_else(|| "(no approval)".into())
                );
            }
        }
        if let Some(a) = first {
            app.global::<AppState>().invoke_decide(a.key, d.into());
        }
    } else if step == "@stop" {
        app.global::<AppState>().invoke_interrupt();
    } else if let Some(id) = step.strip_prefix("@open-id:") {
        // "@open-id:<thread id>": that session (a click on it in the list).
        app.global::<AppState>()
            .invoke_open_thread(id.trim().into());
    } else if let Some(word) = step.strip_prefix("@open:") {
        // "@open:<words>": the first session whose title has the words (a click on it in the list).
        let id = STATE.with(|s| {
            s.borrow()
                .threads
                .iter()
                .find(|t| t.title.contains(word))
                .map(|t| t.id.clone())
        });
        if let Some(id) = id {
            app.global::<AppState>().invoke_open_thread(id.into());
        }
    } else if let Some(spec) = step.strip_prefix("@pick:") {
        // "@pick:<provider>/<model id>": the row of that model in the picker, as a click on it.
        let (provider, id) = spec.split_once('/').unwrap_or(("openai", spec));
        let index = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.rail = provider.to_string();
            st.model_filter.clear();
            st.show_more = true;
            shown_models(&st)
                .iter()
                .position(|it| matches!(it, Item::Model(m) if m.id == id && m.provider == provider))
        });
        if let Some(i) = index {
            app.global::<AppState>().invoke_pick_model(i as i32);
        }
    } else if let Some(spec) = step.strip_prefix("@retry:") {
        // "@retry:<provider>/<model id>": the last message answered again by that model, as a
        // click on its row.
        let (provider, id) = spec.split_once('/').unwrap_or(("openai", spec));
        let model = crate::model_field::Chosen {
            provider: provider.into(),
            id: id.into(),
            name: String::new(),
        };
        crate::chat_actions::retry(app, &model);
    } else if let Some(spec) = step.strip_prefix("@endpoint:") {
        // "@endpoint:<name>=<base URL>": the form of an OpenAI-compatible provider, filled and sent
        // as by hand (without a key).
        let (name, url) = spec.split_once('=').unwrap_or((spec, ""));
        crate::accounts_page::begin(app, "");
        let st = app.global::<AccountsState>();
        st.set_add_step(3);
        st.set_np_name(name.into());
        st.set_np_url(url.into());
        st.invoke_add_compatible();
    } else if let Some(i) = step.strip_prefix("@refused:") {
        // "@refused:<row>": that row of the models for refused turns, as a click on it (the list is
        // read when the picker opens: INOCODE_GUI_OPEN=refused).
        app.global::<RefusedState>()
            .invoke_pick(i.trim().parse().unwrap_or(0));
    } else if let Some(spec) = step.strip_prefix("@act:") {
        // "@act:<kind>:<row>": a hover action under a message (regenerate, rewind, edit, fork, copy),
        // as a click on its button.
        let (kind, row) = spec.split_once(':').unwrap_or((spec, "0"));
        app.global::<MessageActions>()
            .invoke_act(kind.into(), row.parse().unwrap_or(0));
    } else if let Some(row) = step.strip_prefix("@more:") {
        // "@more:<row>": the menu of 「その他」 under a message.
        app.global::<MessageActions>()
            .invoke_more(row.parse().unwrap_or(0), 640.0, 260.0);
    } else if let Some(q) = step.strip_prefix("@side:") {
        // "@side:<question>": the question sent from the side chat.
        app.global::<crate::MockData>().invoke_side_send(q.into());
    } else if step == "@run-plan" {
        crate::reply::act(app, "run-plan", 0);
    } else if let Some(f) = step.strip_prefix("@attach:") {
        crate::attach::attach_file(app, std::path::Path::new(f));
    } else {
        app.invoke_submit(step.into());
    }
}

pub(crate) fn install(app: &AppWindow) {
    let Ok(path) = std::env::var("INOCODE_GUI_SNAPSHOT") else {
        return;
    };
    // INOCODE_GUI_SIZE=<width>x<height> (logical pixels): a window as tall as the screen to look at.
    if let Some((w, h)) = std::env::var("INOCODE_GUI_SIZE").ok().and_then(|v| {
        v.split_once('x')
            .map(|(a, b)| (a.to_string(), b.to_string()))
    }) {
        if let (Ok(w), Ok(h)) = (w.parse::<f32>(), h.parse::<f32>()) {
            app.window().set_size(slint::LogicalSize::new(w, h));
        }
    }
    // INOCODE_GUI_TOUCH=1: the sizes for a finger, as on a phone. INOCODE_GUI_FOLD=list|panel: the
    // list or the side panel open over a narrow window.
    app.global::<Theme>()
        .set_touch(std::env::var("INOCODE_GUI_TOUCH").is_ok());
    let tab = env_num("INOCODE_GUI_TAB", 0) as i32;
    let delay = env_num("INOCODE_GUI_SNAPSHOT_DELAY", 8);
    let weak = app.as_weak();
    let open = slint::Timer::default();
    open.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs(delay),
        move || {
            if let Some(app) = weak.upgrade() {
                app.global::<Tabs>().invoke_select(tab);
                match std::env::var("INOCODE_GUI_FOLD").as_deref() {
                    Ok("list") => app.set_sidebar_open(true),
                    Ok("panel") => app.set_panel_open(true),
                    _ => {}
                }
            }
        },
    );
    // INOCODE_GUI_ATTACH=<picture>;<file>...: a sent message with the files, and chips in the composer.
    let mut extra: Vec<slint::Timer> = Vec::new();
    if let Ok(file) = std::env::var("INOCODE_GUI_ATTACH") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                if let Some(app) = weak.upgrade() {
                    let mut files = file.split(';');
                    let first = files.next().unwrap_or_default();
                    let more: Vec<&str> = files.collect();
                    let attach_more = || {
                        for f in &more {
                            crate::attach::attach_file(&app, std::path::Path::new(f));
                        }
                    };
                    attach_more();
                    crate::attach::demo(&app, std::path::Path::new(first));
                    attach_more();
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_GOAL=1: the request to change the goal text and the completion record, open.
    if std::env::var("INOCODE_GUI_GOAL").is_ok() {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let g = app.global::<GoalState>();
                let lines = |texts: &[&str]| {
                    let v: Vec<GoalLine> = texts
                        .iter()
                        .map(|t| GoalLine {
                            text: (*t).into(),
                            kind: 0,
                        })
                        .collect();
                    slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(v)))
                };
                g.set_edit_reason("対象のファイルが増えたので、範囲を書き直したい。".into());
                g.set_edit_meta("1,200 トークン · 3 分".into());
                g.set_edit_open(true);
                g.set_evidence_objective("テストを全部通し、結果を記録する。".into());
                g.set_claims(lines(&[
                    "テスト 12 件が通った。",
                    "README の手順を直した。",
                ]));
                g.set_facts(lines(&[
                    "cargo test -p core: 終了コード 0",
                    "変更したファイル: 2 件",
                ]));
                g.set_evidence_expanded(true);
                g.set_evidence_open(true);
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_SEND=1: messages sent while a turn runs: taken, not taken (with a retry), sent again.
    if std::env::var("INOCODE_GUI_SEND").is_ok() {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                if let Some(app) = weak.upgrade() {
                    crate::prompts::demo(&app);
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_THREAD=<id>: that thread is opened (to look at a stored conversation).
    if let Ok(id) = std::env::var("INOCODE_GUI_THREAD") {
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay.saturating_sub(4).max(2)),
            move || {
                crate::settings_page::send(client::Command::OpenThread(id.clone()));
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_TYPE=<text>: the text in the composer as if typed (the slash menu shows for "/..");
    // INOCODE_GUI_SUBMIT=<text>: the text sent from the composer (a slash command runs).
    if let Ok(text) = std::env::var("INOCODE_GUI_TYPE") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                if let Some(app) = weak.upgrade() {
                    app.set_prompt(text.clone().into());
                    app.global::<AttachState>()
                        .invoke_text_changed(text.clone().into());
                }
            },
        );
        extra.push(t);
    }
    if let Ok(text) = std::env::var("INOCODE_GUI_SUBMIT") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                if let Some(app) = weak.upgrade() {
                    app.invoke_submit(text.clone().into());
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_LONG=<turns>: a long conversation (long answers with a table, code, lists, many
    // command rows) put in as the history of a thread, to look for rows that overlap or are cut off.
    if let Some(n) = std::env::var("INOCODE_GUI_LONG")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, Duration::from_secs(delay + 1), move || {
            let Some(app) = weak.upgrade() else { return };
            let mut rows: Vec<client::Msg> = Vec::new();
            let mut push = |role: &str, text: String, detail: String| {
                let id = format!("m{}", rows.len());
                rows.push(client::Msg { id, role: role.into(), text, detail, turn_id: String::new(), item_index: 0, stats: String::new() });
            };
            for i in 0..n {
                push("user", format!("{}番目の質問です。{}", i + 1, if i % 4 == 0 { "とても長い依頼の文章が、折り返して何行にもなるときの高さを見るために、同じ文を何度も書きます。".repeat(6) } else { String::new() }), String::new());
                push("tool", "思考しました".into(), "調べる順番を考えた。".into());
                push(
                    "tool",
                    format!("実行: Get-ChildItem -LiteralPath 'D:\\work\\software\\OSS\\ino-code\\gui\\inocode-desktop-codex\\src' -Recurse | Select-String 'pattern{i}' — 完了"),
                    format!("$ Get-ChildItem ...\n{}", "src\\main.rs:12: match\n".repeat(30)),
                );
                let table = "| 項目 | 値 | 備考 |\n|---|---|---|\n| 速度 | 120 トークン/秒 | 実測 |\n| 価格 | $2 / $10 | 参考 |\n";
                let code = "```rust\nfn main() {\n    let long_variable_name = some_function_with_a_long_name(argument_one, argument_two, argument_three);\n    println!(\"{long_variable_name}\");\n}\n```\n";
                push(
                    "assistant",
                    format!("## 答え {}\n\n長い段落です。{}\n\n- 箇条書きの一つ目\n- 箇条書きの二つ目\n\n{table}\n{code}\n最後の一文。", i + 1, "文が続きます。".repeat(20 + (i % 5) * 10)),
                    String::new(),
                );
            }
            STATE.with(|s| crate::events::apply(&app, s, client::Event::History(rows)));
        });
        extra.push(t);
    }
    // INOCODE_GUI_REVERT=1 (with INOCODE_GUI_LONG): the history is cut back to its first message,
    // as a rewind or a regenerate does, and a new turn's rows come in after it.
    if std::env::var("INOCODE_GUI_REVERT").is_ok() {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, Duration::from_secs(delay + 3), move || {
            let Some(app) = weak.upgrade() else { return };
            let first = app.global::<AppState>().get_messages().row_data(0);
            let Some(first) = first else { return };
            let rows = vec![client::Msg { id: "m0".into(), role: "user".into(), text: first.text.to_string(), detail: String::new(), turn_id: String::new(), item_index: 0, stats: String::new() }];
            STATE.with(|s| crate::events::apply(&app, s, client::Event::History(rows)));
            crate::view::messages_with(&app, |m| {
                crate::view::push(m, "", "assistant", "まずプロジェクトの既存ノートを確認し、そのうえで各ランタイムの公式ドキュメントを当たります。");
                crate::view::upsert_tool(m, "x1", "実行: $urls = @('https://tokio.rs', 'https://docs.rs/smol')", Some("$ ...\nok"));
                crate::view::upsert_tool(m, "x2", "5秒間思考しました", Some("考えた。"));
                crate::view::upsert_tool(m, "x3", "実行: Get-Content -Raw .\\research\\smol_readme.html — 完了", Some("$ Get-Content\n<html>"));
            });
        });
        extra.push(t);
    }
    // INOCODE_GUI_THINK=1: thinking and search rows (running, done, with a body), through the
    // same functions the server's items go through; INOCODE_GUI_THINK=busy also shows the turn running.
    if let Ok(mode) = std::env::var("INOCODE_GUI_THINK") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(slint::TimerMode::SingleShot, Duration::from_secs(delay + 1), move || {
            let Some(app) = weak.upgrade() else { return };
            app.global::<AppState>().set_tools_open(true);
            let rows = [
                serde_json::json!({"type":"reasoning","id":"r1","startedAtMs":0,"completedAtMs":4200,"summary":["ファイルの構成を確認してから、テストを直す方針にする。"],"content":[]}),
                serde_json::json!({"type":"webSearch","id":"w1","query":"","action":null,"results":null}),
                serde_json::json!({"type":"webSearch","id":"w2","query":"Tesla V100 CUDA 12","action":{"type":"search","query":"Tesla V100 CUDA 12"},"tool":"web_search","provider":"yahoo_jp","results":[{"engine":"bing","title":"NVIDIA Tesla V100 | NVIDIA","url":"https://www.nvidia.com/ja-jp/data-center/tesla-v100/","snippet":"Volta 世代の GPU"},{"engine":"bing","title":"CUDA Toolkit Archive","url":"https://developer.nvidia.com/cuda-toolkit-archive"}]}),
                serde_json::json!({"type":"webSearch","id":"w3","query":"RTX 4090 価格","action":{"type":"search","query":"RTX 4090 価格"},"tool":"shopping_search","results":[]}),
                serde_json::json!({"type":"reasoning","id":"r2"}),
                serde_json::json!({"type":"dynamicToolCall","id":"e1","tool":"exec","status":"inProgress"}),
            ];
            crate::view::messages_with(&app, |m| {
                crate::view::push(m, "", "user", "V100 でも CUDA 12 が動くか調べて");
                for it in &rows {
                    if let (Some(id), Some(text)) = (it.get("id").and_then(|v| v.as_str()), client::tool_text(it)) {
                        let d = client::tool_detail(it);
                        crate::view::upsert_tool(m, id, &text, if d.is_empty() { None } else { Some(&d) });
                    }
                }
            });
            if mode == "busy" {
                app.global::<AppState>().set_busy(true);
            }
        });
        extra.push(t);
    }
    // INOCODE_GUI_STREAM=<text>: an answer written piece by piece (four characters every 40 ms),
    // through the events a turn's deltas become.
    if let Ok(text) = std::env::var("INOCODE_GUI_STREAM") {
        let weak = app.as_weak();
        let pieces: Vec<String> = text
            .replace("\\n", "\n")
            .chars()
            .collect::<Vec<_>>()
            .chunks(4)
            .map(|c| c.iter().collect())
            .collect();
        let next = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(40),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let i = next.get();
                if i > pieces.len() {
                    return;
                }
                next.set(i + 1);
                STATE.with(|s| {
                    let event = match i {
                        0 => client::Event::AssistantStart,
                        _ => client::Event::Delta(pieces[i - 1].clone()),
                    };
                    crate::events::apply(&app, s, event);
                });
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_DIFF=1: the edits of a turn as the chat shows them, open.
    if std::env::var("INOCODE_GUI_DIFF").is_ok() {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                let Some(app) = weak.upgrade() else { return };
                app.global::<AppState>().set_tools_open(true);
                crate::view::messages_with(&app, |m| {
                    crate::view::push(m, "", "user", "src/main.rs を直して、NOTES.md を足して");
                    crate::view::upsert_tool(
                        m,
                        "turn-diff",
                        "2 件のファイルを編集しました",
                        Some(DEMO_DIFF),
                    );
                });
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_ENRICH=<file>: an inocode/models/enrich reply (the `response`) for the picker.
    if let Ok(file) = std::env::var("INOCODE_GUI_ENRICH") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 2),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let Ok(text) = std::fs::read_to_string(&file) else {
                    return;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return;
                };
                let (map, credits, _) =
                    crate::models_enrich::parse(v.get("response").unwrap_or(&v));
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.enrich = map;
                    st.enrich_credits = credits;
                    crate::view::refresh_pickers(&app, &st);
                });
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_MODELS=<file>: a model/list reply (the `result`) that is shown as the list of
    // models; INOCODE_GUI_OPEN=picker opens the model popup.
    if let Ok(file) = std::env::var("INOCODE_GUI_MODELS") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        // After the real server's own list, so that this one stays.
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 2),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let Ok(text) = std::fs::read_to_string(&file) else {
                    return;
                };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return;
                };
                let list = crate::client::parse_models(v.get("response").unwrap_or(&v));
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.settings.programs = list.clone();
                    st.models = list;
                    st.models_loaded = true;
                });
                crate::model_init::on_models(&app);
                STATE.with(|s| crate::view::refresh_pickers(&app, &s.borrow()));
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_USE=<use> (price, general, coding, agentic, reasoning, speed): the order the
    // picker's 「並び」 menu chooses, the way a click on it does.
    if let Ok(use_) = std::env::var("INOCODE_GUI_USE") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay.saturating_sub(4).max(2)),
            move || {
                if let Some(app) = weak.upgrade() {
                    let i = crate::models_enrich::sort_index(Some(use_.as_str()));
                    app.global::<AppState>().invoke_pick_sort(i as i32);
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_OPEN=picker opens the model popup (=sort: with its 「並び」 menu open; =refused:
    // with the list of the models for refused turns open); =retry: the models under the last answer;
    // =effort: at its reasoning step in a narrow window; =perm opens the permission popup, =full the
    // full access confirmation;
    // =compare opens the table of the models from the popup's link; =project opens the folder popup.
    let open_what = std::env::var("INOCODE_GUI_OPEN").unwrap_or_default();
    if matches!(
        open_what.as_str(),
        "picker"
            | "sort"
            | "refused"
            | "retry"
            | "effort"
            | "perm"
            | "full"
            | "compare"
            | "project"
    ) {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay.saturating_sub(4).max(2)),
            move || {
                let Some(app) = weak.upgrade() else { return };
                if open_what == "compare" {
                    app.global::<CompareState>().set_open(true);
                    app.global::<CompareState>().invoke_opened();
                } else if open_what == "project" {
                    app.global::<PickerDemo>().set_project_open(true);
                } else if open_what == "perm" {
                    app.global::<PickerDemo>().set_perm_open(true);
                } else if open_what == "retry" {
                    app.global::<PickerDemo>().set_retry_open(true);
                } else if open_what == "full" {
                    app.global::<AppState>().set_full_confirm_open(true);
                } else {
                    app.global::<PickerDemo>()
                        .set_sort_open(open_what == "sort");
                    app.global::<PickerDemo>()
                        .set_refused_open(open_what == "refused");
                    app.global::<PickerDemo>()
                        .set_effort_open(open_what == "effort");
                    app.global::<PickerDemo>().set_open(true);
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_OPEN opens a screen of the settings first: settings:<section> | provider:<id> |
    // account:<provider>:<account id> | history:<provider>:<account id> | add
    if let Ok(what) = std::env::var("INOCODE_GUI_OPEN")
        .map(|w| {
            if matches!(
                w.as_str(),
                "picker" | "sort" | "refused" | "effort" | "perm" | "full" | "compare" | "project"
            ) {
                String::new()
            } else {
                w
            }
        })
        .and_then(|w| {
            if w.is_empty() {
                Err(std::env::VarError::NotPresent)
            } else {
                Ok(w)
            }
        })
    {
        let weak = app.as_weak();
        let first = slint::Timer::default();
        let w1 = what.clone();
        first.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay),
            move || {
                let Some(app) = weak.upgrade() else { return };
                match w1.split(':').next().unwrap_or("") {
                    // The list of the sections, as the gear opens it
                    "settings" if w1 == "settings:list" => {
                        app.global::<SettingsPageState>().invoke_open_page()
                    }
                    "settings" => {
                        let n = w1
                            .split(':')
                            .nth(1)
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        app.global::<SettingsPageState>().invoke_open_section(n);
                    }
                    _ => crate::settings_page::open_usage(&app),
                }
            },
        );
        let weak = app.as_weak();
        let second = slint::Timer::default();
        second.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 2),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let parts: Vec<&str> = what.split(':').collect();
                match parts.as_slice() {
                    ["provider", p] => crate::accounts_page::show_at(&app, p, ""),
                    ["account", p, a] => crate::accounts_page::show_at(&app, p, a),
                    ["history", p, a] => {
                        crate::accounts_page::show_at(&app, p, a);
                        crate::accounts_page::open_history_modal(&app, a);
                    }
                    ["add"] => app.global::<AccountsState>().invoke_begin("".into()),
                    _ => {}
                }
            },
        );
        extra.extend([first, second]);
    }
    // INOCODE_GUI_ACT=<step>;<step>...: what a hand would do on the open settings page, one step every
    // second from delay+3 (the picture is taken three seconds after the last): text:<row id>=<text> | action:<row id> | toggle:<row id>=on|off |
    // choose:<row id>=<index> | enter:<section> (a tap on the list of sections) | back (the back key) |
    // combo:<name> | begin:<kind of sign-in> | host:<menu, add, edit or folder> |
    // menu:<action of a menu row> | confirm (the button of the confirmation dialog) |
    // schedule:<open, new, prompt, toggle, save, run, remove or what is chosen>=<its value> |
    // github:<file> | operations:<0 all, 1 this chat> | limit:<open, on, off, enter, back or a row>=<its value> |
    // store:<open, category, search, source, skills, ask, install, menu, add, manage or markets>=<its id or text>.
    // The rows are the ones of src/settings_page.rs (row-text, row-action,
    // row-toggle, row-choose): the same callbacks the page's own controls call.
    if let Ok(steps) = std::env::var("INOCODE_GUI_ACT") {
        for (i, step) in steps
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .enumerate()
        {
            let weak = app.as_weak();
            let t = slint::Timer::default();
            t.start(
                slint::TimerMode::SingleShot,
                Duration::from_secs(delay + 3 + i as u64),
                move || {
                    let Some(app) = weak.upgrade() else { return };
                    let st = app.global::<SettingsPageState>();
                    let (kind, rest) = step.split_once(':').unwrap_or((step.as_str(), ""));
                    match kind {
                        "text" => {
                            if let Some((id, v)) = rest.split_once('=') {
                                st.invoke_row_text(id.into(), v.into());
                            }
                        }
                        "action" => st.invoke_row_action(rest.into()),
                        "enter" => st.invoke_enter(rest.parse().unwrap_or(0)),
                        "combo" => crate::combos_page::show_at(&app, rest),
                        "schedule" => {
                            let page = app.global::<ScheduleState>();
                            let (what, arg) = rest.split_once('=').unwrap_or((rest, ""));
                            match what {
                                "open" => page.invoke_open(arg.parse().unwrap_or(0)),
                                "new" => page.invoke_begin(),
                                "prompt" => page.set_prompt(arg.into()),
                                "toggle" => page.invoke_toggle(0, arg == "on"),
                                "save" => page.invoke_save(),
                                "run" => page.invoke_run(),
                                "remove" => page.invoke_remove(),
                                _ => page.invoke_choose(what.into(), arg.parse().unwrap_or(0)),
                            }
                        }
                        // The answer to github/status in a file, shown as the server's.
                        "github" => {
                            let status = std::fs::read_to_string(rest).ok();
                            let status = status.and_then(|text| serde_json::from_str(&text).ok());
                            if let Some(status) = status {
                                crate::settings_github::on_rpc(
                                    &app,
                                    "spage.github.status",
                                    &Ok(status),
                                );
                            }
                        }
                        "operations" => app
                            .global::<OperationsState>()
                            .invoke_choose(rest.parse().unwrap_or(0)),
                        "limit" => {
                            let dialog = app.global::<ModelLimitState>();
                            let (what, arg) = rest.split_once('=').unwrap_or((rest, ""));
                            match what {
                                "open" => {
                                    dialog.set_open(true);
                                    dialog.invoke_opened();
                                }
                                "on" => dialog.invoke_limit(true),
                                "off" => dialog.invoke_limit(false),
                                "enter" => dialog.invoke_enter(arg.parse().unwrap_or(0)),
                                "back" => dialog.invoke_back(),
                                row => dialog.invoke_toggle(row.parse().unwrap_or(0), arg == "on"),
                            }
                        }
                        "begin" => app.global::<AccountsState>().invoke_begin(rest.into()),
                        "host" => crate::hosts::demo(&app, rest),
                        "menu" => app.global::<SidebarState>().invoke_menu_pick(rest.into()),
                        "confirm" => app.global::<SidebarState>().invoke_confirm(),
                        "store" => {
                            let store = app.global::<PluginStoreState>();
                            let (what, arg) = rest.split_once('=').unwrap_or((rest, ""));
                            match what {
                                "open" => store.invoke_open(arg.into()),
                                "category" => store.invoke_open_category(arg.into()),
                                "search" => {
                                    store.set_query(arg.into());
                                    store.invoke_search(arg.into());
                                }
                                "source" => store.invoke_pick_source(arg.parse().unwrap_or(0)),
                                "skills" => store.set_tab(1),
                                "ask" => store.invoke_ask_install(arg.into()),
                                "install" => store.invoke_install(),
                                "menu" => store.invoke_card_menu(arg.into(), 400.0, 200.0),
                                "add" => store.invoke_add_menu(700.0, 80.0),
                                "manage" => store.invoke_manage_open(arg.into()),
                                "markets" => store.set_manage_tab(1),
                                _ => {}
                            }
                        }
                        "back" => {
                            app.invoke_step_back();
                        }
                        "toggle" => {
                            if let Some((id, v)) = rest.split_once('=') {
                                st.invoke_row_toggle(id.into(), v == "on");
                            }
                        }
                        "choose" => {
                            if let Some((id, v)) = rest.split_once('=') {
                                st.invoke_row_choose(id.into(), v.parse().unwrap_or(0));
                            }
                        }
                        _ => {}
                    }
                },
            );
            extra.push(t);
        }
    }
    // INOCODE_GUI_ELICIT=<file>: the params of an mcpServer/elicitation/request, shown the way the
    // server's request is (a form as questions, a tool approval as a card).
    if let Ok(file) = std::env::var("INOCODE_GUI_ELICIT") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let Ok(text) = std::fs::read_to_string(&file) else {
                    return;
                };
                let Ok(params) = serde_json::from_str::<serde_json::Value>(&text) else {
                    return;
                };
                let event = match crate::client::elicitation_questions(&params) {
                    Some(items) => Event::Questions {
                        key: "elicit-demo".into(),
                        items,
                    },
                    None => match crate::client::approval_info(
                        "mcpServer/elicitation/request",
                        &params,
                        None,
                    ) {
                        Some(mut info) => {
                            info.key = "elicit-demo".into();
                            Event::Approval(info)
                        }
                        None => return,
                    },
                };
                STATE.with(|s| crate::events::apply(&app, s, event));
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_COLLAB=<file>: a JSON array of collabAgentToolCall items, as the chat gets them
    // (spawnAgent, wait with agentsStates, sendInput): the team tab draws the sub-agents from them.
    if let Ok(file) = std::env::var("INOCODE_GUI_COLLAB") {
        let weak = app.as_weak();
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(delay + 1),
            move || {
                let Some(app) = weak.upgrade() else { return };
                let Ok(text) = std::fs::read_to_string(&file) else {
                    return;
                };
                // "MAIN" in the file is this thread
                let active = STATE.with(|st| st.borrow().active.clone());
                let Ok(items) =
                    serde_json::from_str::<Vec<serde_json::Value>>(&text.replace("MAIN", &active))
                else {
                    return;
                };
                for item in items {
                    let event = Event::Notify {
                        method: "gui/collabItem".into(),
                        params: item,
                    };
                    TAB_HOST.with(|h| {
                        if let Some(host) = h.borrow().as_ref() {
                            crate::tabs::event(&app, host, &event);
                        }
                    });
                }
            },
        );
        extra.push(t);
    }
    // INOCODE_GUI_PROMPT=<text>: a real turn. Once the app is connected (and INOCODE_GUI_MODEL=<id or
    // name>, when given, is chosen) the text goes the way a typed message goes (the composer's
    // submit: the same turn/start, with summary). INOCODE_GUI_SNAPSHOT_EVERY=<seconds> also writes
    // <file>-1.png, <file>-2.png ... on the way. The last picture is written INOCODE_GUI_SNAPSHOT_DELAY
    // seconds after the start.
    let live = std::env::var("INOCODE_GUI_PROMPT")
        .ok()
        .filter(|p| !p.is_empty());
    // The model the composer will send with is `wanted` (any, when none is asked for).
    fn model_is(wanted: &Option<String>) -> bool {
        STATE.with(|s| {
            let st = s.borrow();
            let v = visible_models(&st);
            selected_model(&st, &v)
                .is_some_and(|m| wanted.as_deref().is_none_or(|w| m.id == w || m.name == w))
                && !st.active.is_empty()
        })
    }
    // INOCODE_GUI_TOOLS_OPEN=1: the rows of tools and thinking open (to read what they hold).
    if std::env::var("INOCODE_GUI_TOOLS_OPEN").is_ok() {
        app.global::<AppState>().set_tools_open(true);
    }
    if let Some(text) = live.clone() {
        // Several steps: INOCODE_GUI_PROMPT="/plan on ;; the request ;; /plan off ;; go on". Each is sent
        // the way a typed message is, the next one when no turn is running.
        let mut steps: std::collections::VecDeque<String> = text
            .split(" ;; ")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut since_send = 0u32;
        let weak = app.as_weak();
        let model = std::env::var("INOCODE_GUI_MODEL")
            .ok()
            .filter(|m| !m.is_empty());
        let started = std::time::Instant::now();
        let mut stage = 0u8;
        let mut waited = 0u32;
        let t = slint::Timer::default();
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(500),
            move || {
                let Some(app) = weak.upgrade() else { return };
                if stage >= 2 {
                    // The next step, once the turn of the last one is over (not at once: the turn
                    // needs a moment to start).
                    since_send += 1;
                    // "@decide:accept|session|always|decline" answers the first approval card (even while
                    // the turn waits for it); "@run-plan" is what the button under a plan does.
                    let decide = steps
                        .front()
                        .map(|s| s.starts_with("@decide:"))
                        .unwrap_or(false);
                    let stop = steps.front().is_some_and(|s| s == "@stop");
                    let ready_for_next = if stop {
                        app.global::<AppState>().get_busy()
                            && app.global::<AppState>().get_messages().row_count() > 1
                    } else if decide {
                        app.global::<AppState>().get_approvals().row_count() > 0
                    } else {
                        !app.global::<AppState>().get_busy()
                    };
                    if since_send >= 6
                        && !steps.is_empty()
                        && ready_for_next
                        && !app.global::<PromptState>().get_question_open()
                    {
                        // The model is checked again right before each message: opening a thread shows
                        // that thread's model, which may be another provider's.
                        if !decide && !stop && !model_is(&model) {
                            if let Some(m) = &model {
                                app.invoke_submit(format!("/model {m}").into());
                            }
                            stage = 1;
                            waited = 0;
                            return;
                        }
                        if let Some(next) = steps.pop_front() {
                            run_step(&app, next);
                            since_send = 0;
                        }
                    }
                    return;
                }
                if started.elapsed() < Duration::from_secs(2) {
                    return;
                }
                // With INOCODE_GUI_MODEL the run waits until that model is on the list (a list of another
                // provider arrives later) and never sends anything under another model.
                let ready = STATE.with(|s| {
                    let st = s.borrow();
                    let v = visible_models(&st);
                    !st.active.is_empty()
                        && !v.is_empty()
                        && model
                            .as_deref()
                            .is_none_or(|m| v.iter().any(|x| x.id == m || x.name == m))
                });
                if !ready {
                    return;
                }
                if stage == 0 {
                    if let Some(m) = &model {
                        app.invoke_submit(format!("/model {m}").into())
                    }
                    stage = 1;
                    waited = 0;
                    return;
                }
                // Stage 1: wait for the model (and a new thread when the provider changed).
                waited += 1;
                let chosen = model_is(&model);
                if chosen && waited >= 4 {
                    // Sent only if the model is still the one asked for at this moment.
                    if model_is(&model) {
                        if let Some(first) = steps.pop_front() {
                            run_step(&app, first);
                        }
                    }
                    stage = 2;
                    since_send = 0;
                } else if waited > 40 {
                    // The model asked for never came: nothing is sent under another one.
                    stage = 2;
                    steps.clear();
                }
            },
        );
        extra.push(t);
    }
    let write = |app: &AppWindow, path: &std::path::Path| {
        if let Ok(buf) = app.window().take_snapshot() {
            if let Ok(file) = std::fs::File::create(path) {
                let mut enc =
                    png::Encoder::new(std::io::BufWriter::new(file), buf.width(), buf.height());
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                if let Ok(mut w) = enc.write_header() {
                    let _ = w.write_image_data(buf.as_bytes());
                }
            }
        }
    };
    if live.is_some() {
        let every = env_num("INOCODE_GUI_SNAPSHOT_EVERY", 0);
        if every > 0 {
            let weak = app.as_weak();
            let base = std::path::PathBuf::from(&path);
            let mut n = 0u32;
            // INOCODE_GUI_SCROLL_ROWS=<k>: once the chat has rows, each picture after the next
            // brings row 0, k, 2k ... to the top (to look at a long chat from its start).
            let rows = env_num("INOCODE_GUI_SCROLL_ROWS", 0);
            let mut at = 0u64;
            let t = slint::Timer::default();
            t.start(
                slint::TimerMode::Repeated,
                Duration::from_secs(every),
                move || {
                    if let Some(app) = weak.upgrade() {
                        n += 1;
                        let stem = base
                            .file_stem()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        write(&app, &base.with_file_name(format!("{stem}-{n}.png")));
                        let count = app.global::<AppState>().get_messages().row_count() as u64;
                        if rows > 0 && count > 0 && at < count {
                            app.invoke_scroll_to(at as i32);
                            at += rows;
                        }
                    }
                },
            );
            extra.push(t);
        }
    }
    let weak = app.as_weak();
    let shot = slint::Timer::default();
    let act_steps = std::env::var("INOCODE_GUI_ACT")
        .map(|s| s.split(';').filter(|x| !x.trim().is_empty()).count() as u64)
        .unwrap_or(0);
    let shot_at = if live.is_some() {
        if std::env::var("INOCODE_GUI_TAB").is_ok() {
            delay + 3
        } else {
            delay
        }
    } else {
        (delay + 6).max(if act_steps > 0 {
            delay + 3 + act_steps + 3
        } else {
            0
        })
    };
    shot.start(
        slint::TimerMode::SingleShot,
        Duration::from_secs(shot_at),
        move || {
            if let Some(app) = weak.upgrade() {
                write(&app, std::path::Path::new(&path));
            }
            let _ = slint::quit_event_loop();
        },
    );
    TIMERS.with(|t| t.borrow_mut().extend([open, shot]));
    TIMERS.with(|t| t.borrow_mut().extend(extra));
}

const DEMO_DIFF: &str = "diff --git a/src/main.rs b/src/main.rs
index 6ea728c..b1a5ac8 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,6 +1,7 @@
 fn main() {
-    println!(\"hello\");
+    let name = std::env::args().nth(1).unwrap_or_default();
+    println!(\"hello {name}\");
     run();
 }
 
 fn run() {}
@@ -20,4 +21,5 @@ fn helper() {
     let a = 1;
-    let b = 2;
+    let b = a + 1;
+    let c = b * 2;
     drop((a, b));
diff --git a/NOTES.md b/NOTES.md
new file mode 100644
index 0000000..e69de29
--- /dev/null
+++ b/NOTES.md
@@ -0,0 +1,3 @@
+# Notes
+
+The first line of a new file.
";
