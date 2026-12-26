//! The plugins whose tools changed since the person approved them: a notice above the composer
//! names the tools, and its button approves them again (`plugins/waiting`, `plugins/approve`).

use crate::*;
use serde_json::{json, Value};
use std::cell::RefCell;

const LIST: &str = "pluginwait.list";
const APPROVE: &str = "pluginwait.approve";

#[derive(Default)]
struct Waiting {
    /// The answer of plugins/waiting, in its order.
    plugins: Vec<Value>,
    /// The ones the person closed, as they were then: they come back when their tools change.
    closed: Vec<Value>,
    /// The plugin the notice shows.
    shown: Option<String>,
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static W: RefCell<Waiting> = RefCell::new(Waiting::default());
}

fn rpc(tag: &str, method: &str, params: Value) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: tag.into(),
            method: method.into(),
            params,
        });
    }
}

/// The notice for `plugin` of plugins/waiting.
pub(crate) fn notice(plugin: &Value) -> String {
    let id = plugin["plugin"].as_str().unwrap_or_default();
    let parts: Vec<String> = [("added", crate::i18n::tr("追加")), ("removed", crate::i18n::tr("削除")), ("changed", crate::i18n::tr("変更"))]
        .iter()
        .filter_map(|(key, label)| {
            let names: Vec<&str> = plugin[*key]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .collect();
            (!names.is_empty()).then(|| format!("{label}: {}", names.join(", ")))
        })
        .collect();
    crate::i18n::trf(
        "{} のツールが変更されました（{}）。承認するまで使用しません。",
        &[&id, &parts.join("、")],
    )
}

fn show(app: &AppWindow) {
    let next = W.with(|w| {
        let mut w = w.borrow_mut();
        let next = w
            .plugins
            .iter()
            .find(|p| !w.closed.contains(p))
            .cloned();
        w.shown = next
            .as_ref()
            .and_then(|p| p["plugin"].as_str())
            .map(str::to_string);
        next
    });
    app.global::<AppState>()
        .set_plugin_notice(next.as_ref().map(notice).unwrap_or_default().into());
}

/// Ask the server again which plugins wait (at connecting and after each turn).
pub(crate) fn refresh() {
    rpc(LIST, "plugins/waiting", json!({}));
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    match tag {
        LIST => {
            let Ok(v) = result else { return };
            let plugins = v["plugins"].as_array().cloned().unwrap_or_default();
            W.with(|w| {
                let mut w = w.borrow_mut();
                w.closed.retain(|c| plugins.contains(c));
                w.plugins = plugins;
            });
            show(app);
        }
        APPROVE => {
            if let Err(why) = result {
                app.global::<AppState>()
                    .set_plugin_notice(crate::i18n::trf("承認できませんでした: {}", &[&why]).into());
                return;
            }
            crate::tabs::plugin_view::reopen_failed(app);
            refresh();
        }
        _ => {}
    }
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let st = app.global::<AppState>();
    st.on_plugin_approve(|| {
        if let Some(plugin) = W.with(|w| w.borrow().shown.clone()) {
            rpc(APPROVE, "plugins/approve", json!({ "plugin": plugin }));
        }
    });
    let weak = app.as_weak();
    st.on_plugin_dismiss(move || {
        let Some(app) = weak.upgrade() else { return };
        W.with(|w| {
            let mut w = w.borrow_mut();
            let shown = w.shown.clone();
            if let Some(p) = w
                .plugins
                .iter()
                .find(|p| p["plugin"].as_str() == shown.as_deref())
                .cloned()
            {
                w.closed.push(p);
            }
        });
        show(&app);
    });
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    W.with(|w| *w.borrow_mut() = Waiting::default());
    show(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_notice_names_the_plugin_and_its_tools() {
        let plugin = json!({"plugin": "web@cat", "added": ["clear"], "removed": ["old"], "changed": []});
        assert_eq!(
            notice(&plugin),
            "web@cat のツールが変更されました（追加: clear、削除: old）。承認するまで使用しません。"
        );
    }
}
