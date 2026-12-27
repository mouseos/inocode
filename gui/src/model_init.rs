//! The model a new chat starts with: what was chosen last (gui.json), else the config.toml's
//! `model`; never the server's own default. When neither is on the model list nothing is
//! chosen, and nothing is sent until the user picks one.

use crate::state::*;
use crate::view::refresh_pickers;
use crate::*;
use serde_json::{json, Value};

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
}

thread_local! {
    /// The providers of config.toml that are not of the account pool (a custom OpenAI-compatible
    /// one): they have no account, yet their models are listed.
    static CUSTOM: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn register(handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
}

/// The model list arrived: choose, and read the config.toml's model for what is still open.
pub(crate) fn on_models(app: &AppWindow) {
    apply(app);
    refresh_providers();
    crate::models_enrich::request();
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: "model.config".into(),
            method: "config/read".into(),
            params: json!({ "includeLayers": false }),
        });
    }
}

/// Ask the lists of the providers that have an account (the models of one provider are only on
/// its own list): the accounts first, then model/list for each.
pub(crate) fn refresh_providers() {
    // INOCODE_GUI_NO_ACCOUNTS=1 (the snapshot runs against the real home): no accounts calls.
    if std::env::var("INOCODE_GUI_NO_ACCOUNTS").is_ok() {
        return;
    }
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: "model.accounts".into(),
            method: "inocode/accounts/list".into(),
            params: json!({ "refresh": false }),
        });
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    // The chat went on in a fork on the other provider's model: open it (its history is shown); when
    // the server cannot fork, start a new thread as before.
    if tag == "model.fork" {
        if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
            match result
                .as_ref()
                .ok()
                .and_then(|v| v.pointer("/thread/id"))
                .and_then(Value::as_str)
            {
                Some(id) => {
                    // The fork carries the name of the thread it was made from.
                    let name = app.global::<AppState>().get_session_title().to_string();
                    if !name.is_empty()
                        && name != crate::i18n::tr("新しいセッション")
                        && name != crate::i18n::tr("(無題)")
                    {
                        h.send(Command::Rpc {
                            tag: "model.fork.name".into(),
                            method: "thread/name/set".into(),
                            params: json!({ "threadId": id, "name": name }),
                        });
                    }
                    h.send(Command::OpenThread(id.to_string()));
                    crate::sidebar::refresh();
                }
                None => h.send(Command::NewThread),
            }
        }
        return;
    }
    if tag == "model.accounts" {
        let Ok(v) = result else { return };
        let mut providers: Vec<String> = Vec::new();
        for a in v
            .get("accounts")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            let p = a
                .get("provider")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .unwrap_or("openai");
            if !providers.iter().any(|x| x == p) {
                providers.push(p.to_string());
            }
        }
        // A provider without an account has no section, unless it is one of the config.
        let custom = CUSTOM.with(|c| c.borrow().clone());
        STATE.with(|s| {
            s.borrow_mut()
                .provider_models
                .retain(|k, _| providers.contains(k) || custom.contains(k))
        });
        // The combos are listed as the models of one more provider.
        providers.push(crate::combos_page::PROVIDER.to_string());
        if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
            h.send(Command::Rpc {
                tag: "model.mp".into(),
                method: "modelProvider/list".into(),
                params: json!({}),
            });
            for p in &providers {
                h.send(Command::Rpc {
                    tag: format!("model.list:{p}"),
                    method: "model/list".into(),
                    params: json!({ "modelProvider": p, "includeHidden": true, "cursor": null, "limit": 100 }),
                });
            }
        }
        STATE.with(|s| refresh_pickers(app, &s.borrow()));
        return;
    }
    if tag == "model.mp" {
        let Ok(v) = result else { return };
        // The providers of the config that the pool does not know (the built-in ones have their own lists).
        let ids: Vec<String> = v
            .get("data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| p.get("id").and_then(Value::as_str))
            .filter(|id| {
                !id.is_empty() && !matches!(*id, "openai" | "claude" | "anthropic" | "deepai")
            })
            .map(str::to_string)
            .collect();
        CUSTOM.with(|c| *c.borrow_mut() = ids.clone());
        if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
            for p in &ids {
                h.send(Command::Rpc {
                    tag: format!("model.list:{p}"),
                    method: "model/list".into(),
                    params: json!({ "modelProvider": p, "includeHidden": true, "cursor": null, "limit": 100 }),
                });
            }
        }
        return;
    }
    if let Some(p) = tag.strip_prefix("model.list:") {
        let Ok(v) = result else { return };
        let mut list = client::parse_models(v);
        // The list of a provider holds that provider's models, whatever each entry says.
        for m in &mut list {
            m.provider = p.to_string();
        }
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.provider_models.insert(p.to_string(), list);
            refresh_pickers(app, &st);
        });
        apply(app);
        crate::models_enrich::request();
        return;
    }
    if tag != "model.config" {
        return;
    }
    let Ok(v) = result else { return };
    let cfg = v.get("config").unwrap_or(v);
    let id = cfg
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty());
    let provider = cfg
        .get("model_provider")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    STATE.with(|s| s.borrow_mut().config_model = id.map(|m| (m.to_string(), provider)));
    apply(app);
}

/// Tell the client what is chosen now.
pub(crate) fn push(st: &State) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::SetSettings(Box::new(st.settings.clone())));
    }
}

/// Choose the first model of a thread that has none yet.
fn apply(app: &AppWindow) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if st.settings.model.is_some() || st.model_locked {
            return;
        }
        if let Some((id, provider)) = initial_model(&st) {
            let switch = provider_changed(&st, &provider);
            st.settings.model = Some(id);
            st.settings.model_provider = Some(provider);
            if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
                h.send(Command::SetSettings(Box::new(st.settings.clone())));
                if switch {
                    h.send(Command::NewThread);
                }
            }
            refresh_pickers(app, &st);
        }
    });
}

/// The provider a model of the picker runs with, and whether the open thread has to be left for it:
/// a thread keeps its provider, so another provider's model starts a new thread.
pub(crate) fn provider_changed(st: &State, provider: &str) -> bool {
    st.thread_provider.as_deref().unwrap_or("openai") != provider
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    CUSTOM.with(|c| c.borrow_mut().clear());
}
