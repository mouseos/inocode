//! Sample data for the screens of the engine's features that the server protocol of this GUI does
//! not reach yet (ui/mock_data.slint): notes, issues, promises, the inbox, the side chat and the
//! members. INOCODE_GUI_DEMO=refused also shows a turn the conversation's model refused.

use crate::{AppState, AppWindow, Debate, DebateState, DebateTurn, Message, MockData, MockItem, MockMember, MockMsg, MockStep};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

fn item(title: &str, detail: &str, done: bool) -> MockItem {
    MockItem { title: title.into(), detail: detail.into(), done }
}

fn step(verb: &str, target: &str, note: &str, running: bool) -> MockStep {
    MockStep { verb: verb.into(), target: target.into(), note: note.into(), running }
}

fn member(name: &str, model: &str, role: &str, state: &str, label: &str, task: &str, steps: Vec<MockStep>) -> MockMember {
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

fn turn(number: i32, speaker: &str, verdict: i32, said: &str, asked: &str, design: &str) -> DebateTurn {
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

pub(crate) fn install(app: &AppWindow) {
    let d = app.global::<MockData>();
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
        member("設計担当", "Claude Opus 5.5", "議論・レビュー", "debating", "議論中", "認証の設計を 別の目 と議論しています（3/8 回目）",
            vec![step("read", "core/src/auth.rs", "", false), step("find", "token の失効", "考え中…", true)]),
        member("実装担当", "Claude Sonnet 5.5", "委任", "running", "作業中", "ログイン画面の入力欄が隠れるのを直す",
            vec![step("read", "gui/ui/login.slint", "", false), step("edit", "gui/ui/login.slint", "+12 −3", false), step("run", "cargo test -p gui", "実行中…", true)]),
        member("下調べ", "Claude Haiku 5.5", "探索", "waiting", "承認待ち", "依存の版を上げてよいか、あなたの承認を待っています",
            vec![step("run", "cargo update -p slint", "承認待ち", true)]),
        member("別の目", "GPT luna", "レビュー", "debating", "議論中", "認証の設計を 設計担当 と議論しています（3/8 回目）",
            vec![step("read", "core/src/auth.rs", "", false)]),
        member("記録係", "DeepAI（無料）", "メモ", "idle", "待機", "最後: 変更点をメモにまとめた（5 分前）", vec![]),
    ]));
    d.set_side(model(vec![
        MockMsg { user: true, text: "今の変更で壊れそうなところは？".into() },
        MockMsg { user: false, text: "設定の読み込みです。新しい項目が無い古い設定ファイルでも起動できるか、確かめてください。".into() },
    ]));

    d.set_inbox_open(std::env::var("INOCODE_GUI_INBOX").is_ok());
    let weak = app.as_weak();
    d.on_side_send(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let side = app.global::<MockData>().get_side();
        if let Some(v) = side.as_any().downcast_ref::<VecModel<MockMsg>>() {
            v.push(MockMsg { user: true, text: text.clone() });
            v.push(MockMsg { user: false, text: "（見本の答えです。エンジンにつなぐと、モデルの答えがここに出ます。）".into() });
        }
    });
    let weak = app.as_weak();
    d.on_inbox_pick(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let inbox = app.global::<MockData>().get_inbox();
        if let Some(n) = inbox.row_data(i.max(0) as usize) {
            app.global::<AppState>().set_status(format!("「{}」を開きます（見本）", n.title).into());
        }
    });
    let weak = app.as_weak();
    d.on_add_member(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<AppState>().set_status("社員の追加は見本です".into());
        }
    });

    let weak = app.as_weak();
    app.global::<DebateState>().on_send(move |text, reply_to| {
        let Some(app) = weak.upgrade() else { return };
        let state = app.global::<DebateState>();
        let turns = state.get_shown().turns;
        if let Some(v) = turns.as_any().downcast_ref::<VecModel<DebateTurn>>() {
            // Before the speech still being written, as the engine reads it.
            let at = v.row_count().saturating_sub(1);
            let quote = match reply_to {
                0 => String::new(),
                _ => state.get_reply_quote().to_string(),
            };
            let number = v.row_data(at).map_or(1, |t| t.number);
            v.insert(at, mine(number, &text, reply_to, &quote));
            if let Some(mut writing) = v.row_data(at + 1) {
                writing.number = number + 1;
                v.set_row_data(at + 1, writing);
            }
        }
    });
    let demo = std::env::var("INOCODE_GUI_DEMO").unwrap_or_default();
    if demo == "debate" || demo == "debate-open" {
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
                        progress: "3/8 回目".into(),
                        turns: model(vec![
                            turn(1, "Claude Opus 5.5", 0, "まず単純な案。core/src/auth.rs:42 で発行、失効の処理は無い。", "", "アクセストークンを 24 時間で失効。失効したらログインし直し。"),
                            turn(2, "GPT luna", 1, "24 時間ごとにログインし直しは重い。盗まれたトークンも 24 時間使える。今のテストが失効を前提にしているか不明。", "cargo test -p core auth を走らせて結果を見せて", "アクセストークン 15 分、リフレッシュトークン 30 日。リフレッシュトークンはサーバーで取り消せる。"),
                            turn(3, "Claude Opus 5.5（メイン担当）", 4, "cargo test -p core auth: 12 通過、0 失敗。失効を確かめるテストは無い。", "", ""),
                            mine(4, "スマホのアプリは 30 日ログインを保ちたい。", 2, "24 時間ごとにログインし直しは重い。"),
                            turn(5, "Claude Opus 5.5", 1, "テストは失効を前提にしていない。30 日でいい。ただリフレッシュトークンを使い回すと、盗まれても気づけない。", "", "リフレッシュトークンは使うたびに新しいものに替える。古いものが再び使われたら、その系列を全部取り消す。"),
                            turn(6, "GPT luna", 3, "", "", ""),
                        ]),
                        agreed: "".into(),
                    },
                    ..Default::default()
                });
            });
            if std::env::var("INOCODE_GUI_DEMO").as_deref() == Ok("debate-open") {
                let messages = app.global::<AppState>().get_messages();
                if let Some(m) = messages.row_data(messages.row_count().saturating_sub(1)) {
                    app.global::<DebateState>().set_shown(m.debate);
                    app.global::<DebateState>().set_open(true);
                    app.global::<DebateState>().set_replying(5);
                    app.global::<DebateState>().set_reply_quote("テストは失効を前提にしていない。".into());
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
    static DEMO: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}
