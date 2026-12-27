//! Sign-ins that ran out: a notice above the composer names the account that needs a new
//! sign-in, and its button (or the error banner's, after a turn failed) opens the sign-in again;
//! once it succeeds, the message of the failed turn is sent again (docs/evidence/sign-in-watch.md).

use crate::*;
use serde_json::{json, Value};
use std::cell::RefCell;

const LIST: &str = "signin.list";
/// How often the account list is read again while the window is open.
const CHECK: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
struct Watch {
    /// The accounts of inocode/accounts/list that need a new sign-in, in its order.
    needing: Vec<Value>,
    /// The ids of the ones the person closed; they come back after a sign-in again.
    closed: Vec<String>,
    /// The account the notice shows.
    shown: Option<Value>,
    /// A turn just failed: the next list tells whether its banner offers the sign-in.
    after_failure: bool,
    /// The failed turn's message is sent again once the sign-in succeeds.
    resend: bool,
}

thread_local! {
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static W: RefCell<Watch> = RefCell::new(Watch::default());
    static TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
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

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The notice for `account` of inocode/accounts/list.
pub(crate) fn notice(account: &Value) -> String {
    let name = [
        text(account, "alias"),
        text(account, "email"),
        text(account, "account"),
    ]
    .into_iter()
    .find(|n| !n.is_empty())
    .unwrap_or_default();
    crate::i18n::trf(
        "{} のアカウント {} のサインインの有効期限が切れました。再サインインするまで使用できません。",
        &[&crate::settings_page::provider_name(&text(account, "provider")), &name],
    )
}

fn show(app: &AppWindow) {
    let next = W.with(|w| {
        let mut w = w.borrow_mut();
        let next = w
            .needing
            .iter()
            .find(|a| !w.closed.contains(&text(a, "id")))
            .cloned();
        w.shown = next.clone();
        next
    });
    app.global::<AppState>()
        .set_signin_notice(next.as_ref().map(notice).unwrap_or_default().into());
}

/// Read the account list again (at connecting, after each turn, every minute, after a sign-in).
pub(crate) fn refresh() {
    rpc(LIST, "inocode/accounts/list", json!({ "refresh": false }));
}

/// A turn failed with `error`: when it is the refusal of a sign-in and an account needs a new
/// one, the error banner offers it.
pub(crate) fn after_failure(error: &str) {
    if is_sign_in_error(error) {
        W.with(|w| w.borrow_mut().after_failure = true);
    }
    refresh();
}

/// The server's words for a sign-in that ran out or was refused.
fn is_sign_in_error(error: &str) -> bool {
    error.contains("needs a new sign-in") || error.contains("HTTP 401")
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag != LIST {
        return;
    }
    let Ok(v) = result else { return };
    let needing: Vec<Value> = v["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["needsReauth"].as_bool().unwrap_or(false))
        .cloned()
        .collect();
    let failed = W.with(|w| {
        let mut w = w.borrow_mut();
        let ids: Vec<String> = needing.iter().map(|a| text(a, "id")).collect();
        w.closed.retain(|c| ids.contains(c));
        w.needing = needing;
        std::mem::take(&mut w.after_failure)
    });
    let any = W.with(|w| !w.borrow().needing.is_empty());
    let prompts = app.global::<PromptState>();
    if !any {
        prompts.set_banner_signin(false);
    } else if failed && prompts.get_banner_level() != 0 {
        prompts.set_banner_signin(true);
    }
    show(app);
}

/// Opens the sign-in again of `account`; with `resend`, the failed turn's message follows it.
fn sign_in(app: &AppWindow, account: &Value, resend: bool) {
    W.with(|w| w.borrow_mut().resend = resend);
    let kind = text(account, "kind");
    match kind.as_str() {
        "claudeOauth" | "chatgpt" | "deepai" | "muse-code" => {
            crate::accounts_page::reauth(app, &text(account, "id"), &kind)
        }
        _ => {
            crate::settings_page::begin_dialog(app);
            crate::settings_page::show_accounts(app);
        }
    }
}

/// inocode/accounts/loginCompleted and inocode/accounts/updated.
pub(crate) fn on_notify(app: &AppWindow, method: &str, params: &Value) {
    match method {
        "inocode/accounts/updated" => refresh(),
        "inocode/accounts/loginCompleted" => {
            let resend = W.with(|w| std::mem::take(&mut w.borrow_mut().resend));
            refresh();
            if resend && params["success"].as_bool().unwrap_or(false) {
                app.global::<PromptState>().set_banner_signin(false);
                crate::prompts::resend_last(app);
            }
        }
        _ => {}
    }
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let st = app.global::<AppState>();
    let weak = app.as_weak();
    st.on_signin_act(move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(account) = W.with(|w| w.borrow().shown.clone()) else {
            return;
        };
        let resend = app.global::<PromptState>().get_banner_signin();
        sign_in(&app, &account, resend);
    });
    let weak = app.as_weak();
    st.on_signin_dismiss(move || {
        let Some(app) = weak.upgrade() else { return };
        W.with(|w| {
            let mut w = w.borrow_mut();
            if let Some(id) = w.shown.as_ref().map(|a| text(a, "id")) {
                w.closed.push(id);
            }
        });
        show(&app);
    });
    let weak = app.as_weak();
    app.global::<PromptState>().on_banner_signin_act(move || {
        let Some(app) = weak.upgrade() else { return };
        let account = W.with(|w| {
            let w = w.borrow();
            w.shown.clone().or_else(|| w.needing.first().cloned())
        });
        if let Some(account) = account {
            sign_in(&app, &account, true);
        }
    });
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, CHECK, refresh);
    TIMER.with(|t| *t.borrow_mut() = Some(timer));
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    W.with(|w| *w.borrow_mut() = Watch::default());
    show(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_sign_in_offers_the_sign_in() {
        assert!(is_sign_in_error(
            "the claude-oauth account a1 was refused and needs a new sign-in: run /login claude-oauth"
        ));
        assert!(is_sign_in_error("provider returned HTTP 401: unauthorized"));
        assert!(!is_sign_in_error(
            "provider returned HTTP 403: You have no Theos"
        ));
    }

    #[test]
    fn the_notice_names_the_provider_and_the_account() {
        let account =
            json!({"id": "a1", "alias": null, "email": "me@example.test", "provider": "claude"});
        let text = notice(&account);
        assert!(text.contains("me@example.test"), "{text}");
        assert!(
            text.contains(&crate::settings_page::provider_name("claude")),
            "{text}"
        );
    }
}
