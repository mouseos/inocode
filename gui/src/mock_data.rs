//! Sample data for the screens of the engine's features that the server protocol of this GUI does
//! not reach yet (ui/mock_data.slint): notes, issues, promises, the inbox, the side chat and the
//! members. INOCODE_GUI_DEMO=refused also shows a turn the conversation's model refused.

use crate::{AppState, AppWindow, MockData, MockItem, MockMember, MockMsg};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::rc::Rc;

fn item(title: &str, detail: &str, done: bool) -> MockItem {
    MockItem { title: title.into(), detail: detail.into(), done }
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
        MockMember { name: "設計担当".into(), model: "Claude Opus 5.5".into(), role: "議論・レビュー".into() },
        MockMember { name: "実装担当".into(), model: "Claude Sonnet 5.5".into(), role: "委任".into() },
        MockMember { name: "下調べ".into(), model: "Claude Haiku 5.5".into(), role: "探索".into() },
        MockMember { name: "別の目".into(), model: "GPT luna".into(), role: "レビュー".into() },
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
