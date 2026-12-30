//! The model that answers the turns the open thread's model refuses, chosen in the model picker of
//! the chat (docs/evidence/refusal-fallback.md). The default of every chat is in the roles section
//! of the settings.

use crate::settings_page::rpc;
use crate::settings_roles::{choices, listed, models_value, pairs, Pair, NOBODY};
use crate::state::STATE;
use crate::{AppWindow, RefusedState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    /// The choices shown; `None` is the settings' default.
    static CHOICES: RefCell<Vec<Option<Vec<Pair>>>> = const { RefCell::new(Vec::new()) };
}

fn open_thread() -> Option<i64> {
    STATE.with(|s| s.borrow().active.parse().ok())
}

pub(crate) fn install(app: &AppWindow) {
    app.global::<RefusedState>().on_pick(|i| {
        let picked = CHOICES.with(|c| c.borrow().get(i.max(0) as usize).cloned());
        if let (Some(picked), Some(thread)) = (picked, open_thread()) {
            let models = picked.map_or(Value::Null, |models| models_value(&models));
            rpc(
                "refused.model",
                "inocode/thread/settings",
                json!({ "thread_id": thread, "refused": models }),
            );
        }
    });
}

/// Reads what the open thread chose.
pub(crate) fn read(app: &AppWindow) {
    app.global::<RefusedState>().set_ready(false);
    crate::model_limit::forget(app);
    if let Some(thread) = open_thread() {
        rpc(
            "refused.model",
            "inocode/thread/settings",
            json!({ "thread_id": thread }),
        );
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag != "refused.model" {
        return;
    }
    let v = match result {
        Ok(v) => v,
        Err(e) => {
            let text = crate::i18n::trf("モデルの設定を変更できません: {}", &[e]);
            app.global::<crate::AppState>().set_status(text.into());
            return;
        }
    };
    if v.get("thread_id").and_then(Value::as_i64) != open_thread() {
        return;
    }
    crate::model_limit::take(app, v);
    let models = STATE.with(|s| listed(&s.borrow()));
    let (values, labels, index) = shown(&models, v);
    CHOICES.with(|c| *c.borrow_mut() = values);
    let st = app.global::<RefusedState>();
    st.set_label(labels[index].clone().into());
    st.set_index(index as i32);
    st.set_options(ModelRc::from(Rc::new(VecModel::from(
        labels
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))));
    st.set_ready(true);
}

/// The choices of a thread with the settings `v`, their labels, and the place of its own.
fn shown(models: &[(Pair, String)], v: &Value) -> (Vec<Option<Vec<Pair>>>, Vec<String>, usize) {
    let nobody = crate::i18n::tr(NOBODY);
    let chosen = v.get("refused").filter(|r| !r.is_null()).map(pairs);
    let default = pairs(v.get("refused_default").unwrap_or(&Value::Null));
    let (_, names, place) = choices(models, &default);
    let default = place.map_or_else(|| nobody.clone(), |i| names[i].clone());
    let (values, names, place) = choices(models, chosen.as_deref().unwrap_or(&[]));
    let index = match &chosen {
        None => 0,
        Some(_) => place.map_or(1, |i| i + 2),
    };
    let values = [None, Some(Vec::new())]
        .into_iter()
        .chain(values.into_iter().map(Some))
        .collect();
    let labels = [crate::i18n::trf("設定の既定（{}）", &[&default]), nobody]
        .into_iter()
        .chain(names)
        .collect();
    (values, labels, index)
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    CHOICES.with(|c| c.borrow_mut().clear());
    app.global::<RefusedState>().set_ready(false);
    crate::model_limit::forget(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_follows_the_settings_until_it_chooses() {
        let models = vec![(("a".to_string(), "m".to_string()), "M（a）".to_string())];
        let label = |v: Value| {
            let (values, labels, index) = shown(&models, &v);
            assert_eq!(values.len(), labels.len());
            (values[index].clone(), labels[index].clone())
        };
        let m = json!([{ "provider": "a", "model": "m" }]);
        assert_eq!(
            label(json!({ "refused": null, "refused_default": [] })),
            (None, "設定の既定（使わない）".into())
        );
        assert_eq!(
            label(json!({ "refused": null, "refused_default": m })),
            (None, "設定の既定（M（a））".into())
        );
        assert_eq!(
            label(json!({ "refused": [], "refused_default": m })),
            (Some(Vec::new()), "使わない".into())
        );
        assert_eq!(
            label(json!({ "refused": m, "refused_default": [] })),
            (Some(pairs(&m)), "M（a）".into())
        );
    }
}
