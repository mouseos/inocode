//! The lists of ui/mock_data.slint, filled from inocode-server: notes (`/notes`), issues
//! (`/issues list`), promises (`thread/promises`), members (`members/list`, `team/status`,
//! `members/add`), the inbox (the thread list's states) and the side chat (`thread/btw`).
//! Only the mock mode (INOCODE_GUI_MOCK=1) puts sample data in them; INOCODE_GUI_DEMO shows a
//! sample debate or refused turn there.

use crate::{
    AppState, AppWindow, Debate, DebateDesign, DebateState, DebateTurn, Message, MockData,
    MockItem, MockMember, MockMsg, MockStep,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

fn item(title: &str, detail: &str, done: bool) -> MockItem {
    MockItem {
        title: title.into(),
        detail: detail.into(),
        done,
    }
}

fn step(verb: &str, target: &str, note: &str, running: bool) -> MockStep {
    MockStep {
        verb: verb.into(),
        target: target.into(),
        note: note.into(),
        running,
    }
}

fn member(
    name: &str,
    model: &str,
    role: &str,
    state: &str,
    label: &str,
    task: &str,
    steps: Vec<MockStep>,
) -> MockMember {
    MockMember {
        name: name.into(),
        model: model.into(),
        role: role.into(),
        state: state.into(),
        state_label: label.into(),
        task: task.into(),
        steps: self::model(steps),
    }
}

fn turn(
    number: i32,
    speaker: &str,
    verdict: i32,
    said: &str,
    asked: &str,
    design: &str,
) -> DebateTurn {
    DebateTurn {
        number,
        speaker: speaker.into(),
        verdict,
        said: said.into(),
        asked: asked.into(),
        design: design.into(),
        ..Default::default()
    }
}

/// What the person says to the debate, as line `number`, replying to `reply_to` (0: none),
/// quoting the start of what it answers.
fn mine(number: i32, said: &str, reply_to: i32, quote: &str) -> DebateTurn {
    DebateTurn {
        number,
        speaker: "あなた".into(),
        verdict: 1,
        said: said.into(),
        mine: true,
        reply_to,
        quote: quote.chars().take(30).collect::<String>().into(),
        ..Default::default()
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

/// The speeches of the sample debate. INOCODE_GUI_DEMO=debate-check shows it paused after four
/// turns without agreement and the lead agent's choice; debate-stuck shows it stopped because both
/// said more talk will not bring agreement; debate shows it going on.
fn demo_turns(demo: &str) -> Vec<DebateTurn> {
    let mut turns = vec![
        turn(1, "Claude Opus 5.5", 0, "まず単純な案。core/src/auth.rs:42 で発行、失効の処理は無い。", "", "アクセストークンを 24 時間で失効。失効したらログインし直し。"),
        turn(2, "GPT luna", 1, "24 時間ごとにログインし直しは重い。盗まれたトークンも 24 時間使える。今のテストが失効を前提にしているか不明。", "cargo test -p core auth を走らせて結果を見せて", "アクセストークン 15 分、リフレッシュトークン 30 日。リフレッシュトークンはサーバーで取り消せる。"),
        turn(3, "Claude Opus 5.5（メイン担当）", 4, "cargo test -p core auth: 12 通過、0 失敗。失効を確かめるテストは無い。", "", ""),
        mine(4, "スマホのアプリは 30 日ログインを保ちたい。", 2, "24 時間ごとにログインし直しは重い。"),
        turn(5, "Claude Opus 5.5", 1, "テストは失効を前提にしていない。30 日でいい。ただリフレッシュトークンを使い回すと、盗まれても気づけない。", "", "リフレッシュトークンは使うたびに新しいものに替える。古いものが再び使われたら、その系列を全部取り消す。"),
    ];
    match demo {
        "debate-check" | "debate-check-open" => {
            turns.push(turn(6, "GPT luna", 1, "替えると、電波の悪い所で替えた直後の応答を落としたとき、正しい端末まで締め出される。", "", "リフレッシュトークンは替えず、端末ごとに 1 本。盗まれたら端末の一覧から取り消す。"));
            turns.push(turn(7, "Claude Opus 5.5（メイン担当）", 6, "4 番進んで合意なし。二人とも「替えるか替えないか」を行き来しているので、問いを「替えた直後の応答を落としたときの扱い」だけに絞って、同じ二人でやり直します（絞り直しは 1 回まで）。", "", ""));
        }
        "debate-stuck" | "debate-stuck-open" => {
            turns.push(turn(6, "GPT luna", 5, "替えると、電波の悪い所で正しい端末まで締め出される。これ以上話しても、同じ点を行き来するだけ。", "", "リフレッシュトークンは替えず、端末ごとに 1 本。盗まれたら端末の一覧から取り消す。"));
            turns.push(turn(7, "Claude Opus 5.5", 5, "締め出しは猶予の秒数で防げるが、そこはもう二回言った。私もこれ以上は進まないと思う。", "", "リフレッシュトークンは使うたびに替え、古いものが再び使われたら系列を全部取り消す。"));
        }
        _ => turns.push(turn(6, "GPT luna", 3, "", "", "")),
    }
    turns
}

fn demo_halt(demo: &str) -> i32 {
    match demo {
        "debate-check" | "debate-check-open" => 1,
        "debate-stuck" | "debate-stuck-open" => 2,
        _ => 0,
    }
}

fn demo_halt_note(demo: &str) -> &'static str {
    match demo_halt(demo) {
        1 => "4 番進んでも合意しないので止まりました。メイン担当は、続ける・問いを絞ってやり直す（1 回まで）・止めて自分で選ぶ、の中から「絞ってやり直す」を選びました。",
        2 => "2 人とも続けて「これ以上議論しても合意できない」と判断しました。メイン担当が 2 人の設計から選ぶか、あなたに確認します。",
        _ => "",
    }
}

/// Only the mock mode (INOCODE_GUI_MOCK=1, answered from fixtures) shows sample data; with a server
/// the panels hold what it answers (`on_notify`).
fn samples() -> bool {
    std::env::var("INOCODE_GUI_MOCK").is_ok_and(|v| v == "1")
}

/// `members/list` and `thread/promises` of inocode-server, as the client passes them on.
pub(crate) fn on_notify(app: &AppWindow, method: &str, params: &serde_json::Value) {
    let d = app.global::<MockData>();
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    match method {
        "rpc/delta" if params.get("tag").and_then(|t| t.as_str()) == Some(TAG_SIDE) => {
            let piece = text(params, "text");
            side_answer(app, |shown| {
                if shown == "…" {
                    piece
                } else {
                    format!("{shown}{piece}")
                }
            });
        }
        "members/list" => {
            let list = params
                .get("members")
                .and_then(|m| m.as_array())
                .cloned()
                .unwrap_or_default();
            d.set_members(model(
                list.iter()
                    .map(|m| {
                        member(
                            &text(m, "name"),
                            &text(m, "model"),
                            &text(m, "role"),
                            "idle",
                            &crate::i18n::tr("待機"),
                            "",
                            vec![],
                        )
                    })
                    .collect(),
            ));
            show_work(&d);
        }
        "thread/promises" => {
            let items = params
                .get("promises")
                .map(|p| p.get("items").unwrap_or(p))
                .and_then(|p| p.as_array())
                .cloned()
                .unwrap_or_default();
            d.set_promises(model(
                items
                    .iter()
                    .map(|p| {
                        let t = p
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| text(p, "quote"));
                        item(&t, "", false)
                    })
                    .collect(),
            ));
        }
        "notes" => {
            let notes = params
                .get("notes")
                .and_then(|n| n.as_array())
                .cloned()
                .unwrap_or_default();
            d.set_notes(model(
                notes
                    .iter()
                    .filter(|n| text(n, "status") != "retired")
                    .map(|n| {
                        let kind = match text(n, "kind").as_str() {
                            "lesson" => crate::i18n::tr("教訓"),
                            "procedure" => crate::i18n::tr("手順"),
                            _ => String::new(),
                        };
                        item(&text(n, "title"), &kind, false)
                    })
                    .collect(),
            ));
        }
        "issues" => {
            let issues = params
                .get("issues")
                .and_then(|n| n.as_array())
                .cloned()
                .unwrap_or_default();
            d.set_issues(model(
                issues
                    .iter()
                    .map(|i| {
                        let state = text(i, "state");
                        let (label, done) = match state.as_str() {
                            "open" => (crate::i18n::tr("未対応"), false),
                            "in_progress" => (crate::i18n::tr("対応中"), false),
                            "blocked" => (crate::i18n::tr("ほかの issue 待ち"), false),
                            "done" => (crate::i18n::tr("対応済み"), true),
                            "wontfix" => (crate::i18n::tr("対応しない"), true),
                            other => (other.to_string(), false),
                        };
                        let number = i.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                        item(&format!("#{number} {}", text(i, "title")), &label, done)
                    })
                    .collect(),
            ));
        }
        "team/status" => {
            let agents = params
                .get("agents")
                .and_then(|a| a.as_array())
                .cloned()
                .unwrap_or_default();
            AGENTS.with(|a| *a.borrow_mut() = agents);
            show_work(&d);
        }
        _ => {}
    }
}

const TAG_SIDE: &str = "side.ask";

/// The inbox: the threads that wait for the person (an approval or an answer), stopped on an
/// error, or ended a turn not read yet, newest first as the list has them.
pub(crate) fn fill_inbox(app: &AppWindow, threads: &[crate::client::ThreadInfo]) {
    let mut ids = Vec::new();
    let mut items = Vec::new();
    for t in threads.iter().filter(|t| t.parent.is_empty()) {
        let (detail, done) = match (t.status, t.unread) {
            (4, _) => (crate::i18n::tr("承認または回答を待っています"), false),
            (3, _) => (crate::i18n::tr("エラーで停止しました"), false),
            (0, true) => (crate::i18n::tr("ターンが終わりました（未読）"), true),
            _ => continue,
        };
        let title = if t.title.trim().is_empty() {
            crate::i18n::tr("（名前のない会話）")
        } else {
            t.title.to_string()
        };
        ids.push(t.id.clone());
        items.push(item(&title, &detail, done));
    }
    INBOX.with(|i| *i.borrow_mut() = ids);
    app.global::<MockData>().set_inbox(model(items));
}
const TAG_MEMBER: &str = "member.add";
const TAG_MEMBERS: &str = "member.list";

/// The provider and id of the model chosen for the new member.
pub(crate) fn chosen() -> Option<(String, String)> {
    MEMBER_MODEL.with(|m| m.borrow().clone())
}

pub(crate) fn choose(app: &AppWindow, model: crate::model_field::Chosen) {
    MEMBER_MODEL.with(|m| *m.borrow_mut() = Some((model.provider, model.id)));
    let d = app.global::<MockData>();
    d.set_add_model(model.name.into());
    d.set_add_error("".into());
}

/// Sets the side chat's last answer, the one still being written.
fn side_answer(app: &AppWindow, f: impl FnOnce(&str) -> String) {
    let side = app.global::<MockData>().get_side();
    let Some(v) = side.as_any().downcast_ref::<VecModel<MockMsg>>() else {
        return;
    };
    let last = v.row_count().saturating_sub(1);
    if let Some(mut m) = v.row_data(last).filter(|m| !m.user) {
        m.text = f(m.text.as_str()).into();
        v.set_row_data(last, m);
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<serde_json::Value, String>) {
    match tag {
        TAG_SIDE => side_answer(app, |_| match result {
            Ok(r) => r
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            Err(e) => crate::i18n::trf("回答できませんでした: {}", &[&e]),
        }),
        TAG_MEMBER => match result {
            Ok(_) => {
                crate::settings_page::rpc(TAG_MEMBERS, "members/list", serde_json::json!({}));
                app.global::<MockData>().set_adding(false);
                app.global::<AppState>()
                    .set_status(crate::i18n::tr("メンバーを追加しました").into());
            }
            Err(e) => app
                .global::<MockData>()
                .set_add_error(crate::i18n::trf("追加できませんでした: {}", &[&e]).into()),
        },
        TAG_MEMBERS => {
            if let Ok(r) = result {
                on_notify(app, "members/list", r);
            }
        }
        _ => {}
    }
}

/// Marks each member with what the open thread's delegations to it are doing (`team/status`),
/// whichever of the two answers came first.
fn show_work(d: &MockData) {
    let text = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    AGENTS.with(|agents| {
        let agents = agents.borrow();
        let members = d.get_members();
        for i in 0..members.row_count() {
            let Some(mut m) = members.row_data(i) else {
                continue;
            };
            let mine: Vec<&serde_json::Value> = agents
                .iter()
                .filter(|a| text(a, "nickname") == m.name.as_str())
                .collect();
            let running = mine.iter().find(|a| text(a, "state") == "running");
            (m.state, m.state_label, m.task) = match (running, mine.last()) {
                (Some(a), _) => (
                    "running".into(),
                    crate::i18n::tr("作業中").into(),
                    text(a, "name").into(),
                ),
                (None, Some(a)) => (
                    "idle".into(),
                    crate::i18n::tr("待機").into(),
                    crate::i18n::trf("最後: {}", &[&text(a, "name")]).into(),
                ),
                (None, None) => ("idle".into(), crate::i18n::tr("待機").into(), "".into()),
            };
            members.set_row_data(i, m);
        }
    });
}

pub(crate) fn install(app: &AppWindow) {
    let d = app.global::<MockData>();
    if samples() {
        d.set_notes(model(vec![
            item("ビルドは -j 1 で回す", "", false),
            item("GUI の書体は Segoe UI", "", false),
        ]));
        d.set_issues(model(vec![
            item("巻き戻しでファイルが戻らないことがある", "未対応", false),
            item("長い出力で入力欄が隠れる", "対応済み", true),
        ]));
        d.set_promises(model(vec![
            item("テストを弱めない", "", true),
            item("main に直接コミットしない", "", true),
            item("変更のたびに clippy を通す", "", false),
        ]));
        d.set_inbox(model(vec![
            item("GUI のモックを作る", "承認を待っています", false),
            item("README の手直し", "質問に答えてください", false),
            item("ベンチマークの集計", "ターンが終わりました", true),
        ]));
        d.set_members(model(vec![
            member(
                "設計担当",
                "Claude Opus 5.5",
                "議論・レビュー",
                "debating",
                "議論中",
                "認証の設計を 別の目 と議論しています（3 番目）",
                vec![
                    step("read", "core/src/auth.rs", "", false),
                    step("find", "token の失効", "考え中…", true),
                ],
            ),
            member(
                "実装担当",
                "Claude Sonnet 5.5",
                "委任",
                "running",
                "作業中",
                "ログイン画面の入力欄が隠れるのを直す",
                vec![
                    step("read", "gui/ui/login.slint", "", false),
                    step("edit", "gui/ui/login.slint", "+12 −3", false),
                    step("run", "cargo test -p gui", "実行中…", true),
                ],
            ),
            member(
                "下調べ",
                "Claude Haiku 5.5",
                "探索",
                "waiting",
                "承認待ち",
                "依存の版を上げてよいか、あなたの承認を待っています",
                vec![step("run", "cargo update -p slint", "承認待ち", true)],
            ),
            member(
                "別の目",
                "GPT luna",
                "レビュー",
                "debating",
                "議論中",
                "認証の設計を 設計担当 と議論しています（3 番目）",
                vec![step("read", "core/src/auth.rs", "", false)],
            ),
            member(
                "記録係",
                "DeepAI（無料）",
                "メモ",
                "idle",
                "待機",
                "最後: 変更点をメモにまとめた（5 分前）",
                vec![],
            ),
        ]));
        d.set_side(model(vec![
        MockMsg { user: true, text: "今の変更で壊れそうなところは？".into() },
        MockMsg { user: false, text: "設定の読み込みです。新しい項目が無い古い設定ファイルでも起動できるか、確かめてください。".into() },
    ]));
    }

    if !samples() {
        // The side chat is written to as questions are asked.
        d.set_side(model(Vec::new()));
    }
    d.set_inbox_open(std::env::var("INOCODE_GUI_INBOX").is_ok());
    let weak = app.as_weak();
    d.on_side_send(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let side = app.global::<MockData>().get_side();
        let Some(v) = side.as_any().downcast_ref::<VecModel<MockMsg>>() else { return };
        v.push(MockMsg { user: true, text: text.clone() });
        let thread = crate::state::STATE.with(|s| s.borrow().active.clone());
        if thread.is_empty() {
            v.push(MockMsg { user: false, text: crate::i18n::tr("会話を開いてから質問してください。サイド質問には、開いている会話の内容をもとに回答します。").into() });
            return;
        }
        v.push(MockMsg { user: false, text: "…".into() });
        crate::settings_page::rpc(TAG_SIDE, "thread/btw", serde_json::json!({ "threadId": thread, "question": text.as_str() }));
    });
    d.on_inbox_pick(move |i| {
        let Some(id) = INBOX.with(|ids| ids.borrow().get(i.max(0) as usize).cloned()) else {
            return;
        };
        crate::settings_page::send(crate::Command::OpenThread(id));
    });
    let weak = app.as_weak();
    d.on_add_member(move || {
        let Some(app) = weak.upgrade() else { return };
        let d = app.global::<MockData>();
        if !d.get_adding() {
            MEMBER_MODEL.with(|m| *m.borrow_mut() = None);
            d.set_add_model("".into());
        }
        d.set_add_error("".into());
        d.set_adding(true);
    });
    let weak = app.as_weak();
    d.on_add_member_confirm(move |name, role| {
        let Some(app) = weak.upgrade() else { return };
        let d = app.global::<MockData>();
        let name = name.trim().to_string();
        match (name.is_empty(), chosen()) {
            (true, _) => d.set_add_error(crate::i18n::tr("名前を入力してください").into()),
            (_, None) => d.set_add_error(crate::i18n::tr("モデルを選んでください").into()),
            (false, Some((provider, model))) => {
                d.set_add_error("".into());
                crate::settings_page::rpc(
                    TAG_MEMBER,
                    "members/add",
                    serde_json::json!({ "name": name, "provider": provider, "model": model, "role": role.trim() }),
                );
            }
        }
    });

    let weak = app.as_weak();
    app.global::<DebateState>().on_send(move |text, reply_to| {
        if let Some(app) = weak.upgrade() {
            crate::debate_live::on_send(&app, &text, reply_to);
        }
    });
    let demo = std::env::var("INOCODE_GUI_DEMO").unwrap_or_default();
    if demo.starts_with("debate") {
        let weak = app.as_weak();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(6), move || {
            let Some(app) = weak.upgrade() else { return };
            crate::view::messages_with(&app, |m| {
                crate::view::push(m, "demo-u", "user", "/debate with 別の目 ログインのトークンの失効をどう設計する？");
                m.push(Message {
                    id: "demo-debate".into(),
                    role: "debate".into(),
                    debate: Debate {
                        title: "トークンの失効".into(),
                        pair: "Claude Opus 5.5 ⇄ GPT luna".into(),
                        progress: match demo_halt(&demo) {
                            1 => "4 番で一時停止",
                            2 => "4 番で終了",
                            _ => "3 番目",
                        }
                        .into(),
                        turns: model(demo_turns(&demo)),
                        agreed: "".into(),
                        halt: demo_halt(&demo),
                        halt_note: demo_halt_note(&demo).into(),
                        designs: model(match demo_halt(&demo) {
                            0 => vec![],
                            _ => vec![
                                DebateDesign { by: "Claude Opus 5.5".into(), design: "リフレッシュトークンは使うたびに替え、古いものが再び使われたら系列を全部取り消す。".into() },
                                DebateDesign { by: "GPT luna".into(), design: "リフレッシュトークンは替えず、端末ごとに 1 本。盗まれたら端末の一覧から取り消す。".into() },
                            ],
                        }),
                    },
                    ..Default::default()
                });
            });
            if demo.ends_with("-open") {
                let messages = app.global::<AppState>().get_messages();
                if let Some(m) = messages.row_data(messages.row_count().saturating_sub(1)) {
                    app.global::<DebateState>().set_shown(m.debate);
                    app.global::<DebateState>().set_open(true);
                    if demo == "debate-open" {
                        app.global::<DebateState>().set_replying(5);
                        app.global::<DebateState>().set_reply_quote("テストは失効を前提にしていない。".into());
                    }
                }
            }
        });
        DEMO.with(|t| *t.borrow_mut() = Some(timer));
    }
    if std::env::var("INOCODE_GUI_DEMO").as_deref() == Ok("refused") {
        let weak = app.as_weak();
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::SingleShot, std::time::Duration::from_secs(6), move || {
            let Some(app) = weak.upgrade() else { return };
            crate::view::messages_with(&app, |m| {
                crate::view::push(m, "demo-u", "user", "この脆弱性の再現コードを書いて");
            });
            crate::cards::show_refused(&app, "demo-refused", "Claude Opus 5.5", "GPT luna");
            crate::view::messages_with(&app, |m| {
                crate::view::push(m, "demo-a", "assistant", "テスト環境で動く再現手順を示します。まず、影響を受ける版を入れた隔離した環境を用意してください。");
            });
        });
        DEMO.with(|t| *t.borrow_mut() = Some(timer));
    }
}

thread_local! {
    /// The thread of each inbox row.
    static INBOX: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The delegations of the open thread, from its last `team/status`.
    static AGENTS: std::cell::RefCell<Vec<serde_json::Value>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The provider and id of the model chosen for the new member.
    static MEMBER_MODEL: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
    static DEMO: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}
