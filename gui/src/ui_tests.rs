//! The real window, built on Slint's testing backend (no screen): what a screen reader and
//! the language switch see. Finding elements needs Slint's debug info in the build:
//! `SLINT_EMIT_DEBUG_INFO=1 cargo test -p inocode-desktop -- --ignored ui_tests`.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use serde_json::json;
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{AppState, AppWindow, Message, PromptState};

#[test]
fn a_queued_message_is_not_in_the_chat_before_it_is_sent() {
    i_slint_backend_testing::init_no_event_loop();
    let app = AppWindow::new().unwrap();
    app.global::<AppState>()
        .set_messages(ModelRc::from(Rc::new(VecModel::<Message>::default())));
    let queue = json!({"data": [{"id": "4", "input": [{"type": "text", "text": "next"}]}]});
    crate::prompts::on_rpc(&app, "prompt.queue.list", &Ok(queue));

    crate::prompts::on_turn_done("3", false);
    crate::prompts::on_rpc(&app, "prompt.queue.start", &Err("cannot read a.txt".into()));

    assert_eq!(app.global::<AppState>().get_messages().row_count(), 0);
    assert_eq!(app.global::<PromptState>().get_queue().row_count(), 1);

    crate::prompts::on_notify(&app, "thread/queue/sent", &json!({"text": "next"}));
    let row = app.global::<AppState>().get_messages().row_data(0).unwrap();
    assert_eq!((row.role.as_str(), row.text.as_str()), ("user", "next"));
}

#[test]
#[ignore = "needs SLINT_EMIT_DEBUG_INFO=1 when the GUI is built"]
fn the_window_follows_the_chosen_language_and_names_its_buttons() {
    i_slint_backend_testing::init_no_event_loop();
    let app = AppWindow::new().unwrap();
    app.show().unwrap();

    let back: Vec<_> = ElementHandle::find_by_accessible_label(&app, "戻る").collect();
    assert!(
        !back.is_empty(),
        "the back button names itself from its glyph"
    );
    assert_eq!(back[0].accessible_role(), Some(AccessibleRole::Button));

    let english = HashMap::from([("戻る".to_string(), "Back".to_string())]);
    crate::i18n::use_translations(Some(Arc::new(english)));
    let in_english = ElementHandle::find_by_accessible_label(&app, "Back").count();
    let in_japanese = ElementHandle::find_by_accessible_label(&app, "戻る").count();
    crate::i18n::use_translations(None);
    assert_eq!((in_english, in_japanese), (back.len(), 0));

    assert_eq!(
        ElementHandle::find_by_accessible_label(&app, "戻る").count(),
        back.len()
    );
}
