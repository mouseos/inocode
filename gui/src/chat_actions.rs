//! Hover actions under a message: copy, edit, rewind, fork.
//!
//! Official: thread/fork (lastTurnId), thread/revert (beforeTurnId), turn/start for the edited
//! message (codex.userMessage.editAriaLabel, assistantMessageContent.copyResponseTooltip,
//! forkAriaLabel). Claude Desktop: Copy message, Rewind to here, Fork from here (c96d752d0).
//!
//! The message list does not carry turn ids: the n-th user message is the n-th turn, so the
//! turn is found by counting user messages and reading the turn list from the server.

use crate::state::*;
use crate::*;
use serde_json::{json, Value};

#[derive(Clone)]
struct Pending {
    kind: String,
    ordinal: usize,
    text: String,
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

fn status(app: &AppWindow, text: &str, level: i32) {
    app.global::<AppState>().set_status(text.into());
    app.global::<AppState>().set_status_level(level);
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<MessageActions>().on_act(move |kind, index| {
        let Some(app) = weak.upgrade() else { return };
        let model = app.global::<AppState>().get_messages();
        let Some(msg) = model.row_data(index as usize) else {
            return;
        };
        if crate::reply::act(&app, &kind, index as usize) {
            return;
        }
        if kind == "copy" || kind == "copy-detail" {
            let text = if kind == "copy" {
                msg.text.to_string()
            } else {
                msg.detail.to_string()
            };
            match crate::platform::copy_text(text) {
                Ok(()) => {}
                Err(e) => status(
                    &app,
                    &crate::i18n::trf("コピーできませんでした: {}", &[&e]),
                    2,
                ),
            }
            return;
        }
        if app.global::<AppState>().get_busy() {
            status(&app, &crate::i18n::tr("実行中は使えません"), 2);
            return;
        }
        if kind == "regenerate" {
            again(&app, "/retry".into());
            return;
        }
        // Turns before this message: user messages above it (for a user message, it counts itself).
        let mut users = 0usize;
        for i in 0..=(index as usize) {
            if model.row_data(i).map(|m| m.role == "user").unwrap_or(false) {
                users += 1;
            }
        }
        if users == 0 {
            return;
        }
        let Some(thread) =
            STATE.with(|s| Some(s.borrow().active.clone()).filter(|a| !a.is_empty()))
        else {
            return;
        };
        PENDING.with(|p| {
            *p.borrow_mut() = Some(Pending {
                kind: kind.to_string(),
                ordinal: users - 1,
                text: msg.text.to_string(),
            })
        });
        h.send(Command::Rpc {
            tag: "chat.turns".into(),
            method: "thread/read".into(),
            params: json!({ "threadId": thread, "includeTurns": true }),
        });
    });
}

/// Has `model` answer the last message again, for this turn alone.
pub(crate) fn retry(app: &AppWindow, model: &crate::model_field::Chosen) {
    if app.global::<AppState>().get_busy() {
        status(app, &crate::i18n::tr("実行中は使えません"), 2);
        return;
    }
    let provider = crate::client::server_provider(&model.provider);
    again(app, format!("/retry {provider}/{}", model.id));
}

/// Has the last message answered again; the server sends it with the files and the quote it had.
fn again(app: &AppWindow, text: String) {
    crate::prompts::clear_banner(app);
    crate::thread_stats::note_send();
    HANDLE.with(|c| {
        if let Some(h) = c.borrow().as_ref() {
            crate::prompts::note_prompt(&text);
            h.send(Command::Prompt(text));
        }
    });
}

/// Takes what follows the last message of the person off the screen, and a /retry typed after it.
pub(crate) fn answer_taken_back(app: &AppWindow) {
    crate::view::messages_with(app, |model| {
        while let Some(last) = model.iter().last() {
            if last.role == "user" && last.text.split(' ').next() != Some("/retry") {
                break;
            }
            model.remove(model.row_count() - 1);
        }
    });
}

/// The n-th turn id out of a thread/read result.
fn turn_id(result: &Value, ordinal: usize) -> Option<String> {
    result
        .pointer("/thread/turns")?
        .as_array()?
        .get(ordinal)?
        .get("id")?
        .as_str()
        .map(str::to_string)
}

/// The files of the row `id` were put back or their backup was deleted: the row says so, and
/// keeps its buttons while some were not.
fn gone_settled(app: &AppWindow, id: &str, action: &str, result: &Result<Value, String>) {
    let value = match result {
        Ok(v) => v,
        Err(e) => {
            status(app, &crate::i18n::trf("操作に失敗しました: {}", &[&e]), 2);
            return;
        }
    };
    let failed: Vec<&str> = value["failed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let done = value[action].as_u64().unwrap_or(0);
    let text = if !failed.is_empty() {
        crate::i18n::trf("{} 件のファイルを処理できませんでした", &[&failed.len()])
    } else if action == "put_back" {
        crate::i18n::trf("{} 件のファイルを元に戻しました", &[&done])
    } else {
        crate::i18n::trf("{} 件のファイルのバックアップを削除しました", &[&done])
    };
    crate::view::messages_with(app, |model| {
        for i in 0..model.row_count() {
            if let Some(mut row) = model.row_data(i).filter(|row| row.id == id) {
                row.text = text.as_str().into();
                row.gone = !failed.is_empty();
                if row.gone {
                    row.detail = failed.join("\n").into();
                }
                model.set_row_data(i, row);
            }
        }
    });
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if let Some((id, action)) = tag
        .strip_prefix("gone|")
        .and_then(|rest| rest.split_once('|'))
    {
        gone_settled(app, id, action, result);
        return;
    }
    if !matches!(tag, "chat.turns" | "chat.fork" | "chat.revert") {
        return;
    }
    let Some(h) = HANDLE.with(|c| c.borrow().clone()) else {
        return;
    };
    let value = match result {
        Ok(v) => v,
        Err(e) => {
            PENDING.with(|p| *p.borrow_mut() = None);
            status(app, &crate::i18n::trf("操作に失敗しました: {}", &[&e]), 2);
            return;
        }
    };
    let active = STATE.with(|s| s.borrow().active.clone());
    match tag {
        "chat.turns" => {
            let Some(p) = PENDING.with(|p| p.borrow().clone()) else {
                return;
            };
            let Some(turn) = turn_id(value, p.ordinal) else {
                status(app, &crate::i18n::tr("対象のターンが見つかりません"), 2);
                return;
            };
            if p.kind == "fork" {
                // The fork keeps this turn whole: everything before the next turn, if there is one.
                let next = turn_id(value, p.ordinal + 1);
                h.send(Command::Rpc {
                    tag: "chat.fork".into(),
                    method: "thread/fork".into(),
                    params: json!({ "threadId": active, "lastTurnId": turn, "nextTurnId": next }),
                });
            } else {
                // Rewind and edit both take this message and everything after it out.
                h.send(Command::Rpc {
                    tag: "chat.revert".into(),
                    method: "thread/revert".into(),
                    params: json!({ "threadId": active, "beforeTurnId": turn }),
                });
            }
        }
        "chat.fork" => {
            PENDING.with(|p| *p.borrow_mut() = None);
            if let Some(id) = value.pointer("/thread/id").and_then(Value::as_str) {
                h.send(Command::OpenThread(id.to_string()));
                crate::sidebar::refresh();
            }
        }
        _ => {
            // chat.revert: reload the shortened history; an edit puts the text back in the composer.
            let p = PENDING.with(|p| p.borrow_mut().take());
            h.send(Command::OpenThread(active));
            if let Some(p) = p.filter(|p| p.kind == "edit") {
                // As the server had it: with the text of the files that went with it.
                app.set_prompt(value["text"].as_str().unwrap_or(&p.text).into());
                let images = value["images"].as_array().into_iter().flatten();
                let images = images.map(|path| json!({ "type": "localImage", "path": path }));
                crate::attach::put_back(app, images.collect());
            }
        }
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    PENDING.with(|p| *p.borrow_mut() = None);
}
