//! The account page of the settings: the accounts of the pool grouped by provider, adding an
//! account (ChatGPT, Claude, API key) and the selection policy.
//!
//! Contract: ref/docs/16-account-pool-contract.md (inocode/accounts/list, use, setEnabled, rename,
//! setPriority, remove, login/start, login/complete, login/cancel, addApiKey, policy/read|write,
//! inocode/providers/list; notifications updated and loginCompleted).
//! Layout and flow follow OpenCodex's account screens (ref/docs/21-opencodex-account-ui.md).
//! There is no re-authentication method in the contract, so there is no such button.
//! Keys, codes and tokens leave their fields at once and are never shown or logged.

use crate::state::*;
use crate::*;
use serde_json::{json, Value};

#[derive(Default)]
struct Data {
    accounts: Vec<Value>,
    /// (id, name, auth kinds) from inocode/providers/list.
    providers: Vec<(String, String, Vec<String>)>,
    policy: Value,
    login_id: Option<String>,
    auth_url: String,
    /// The API key kept while the pool answers (fallback to the plain login).
    pending_key: Option<String>,
    /// The API-key account whose key is being replaced (the key form is open for it).
    replace_id: Option<String>,
    /// The operation id of a credit use that got no answer (resent as it is: never used twice).
    credit_op: Option<String>,
    /// The accounts there were when the sign-in started, and the checks made since (a new one means done).
    ids_at_start: Vec<String>,
    poll_ticks: u32,
    /// modelProvider/list: (id, name, base URL) and the default provider's id.
    endpoints: Vec<(String, String, String)>,
    default_provider: String,
    /// Every model of the open provider and whether it is on.
    models: Vec<(String, bool)>,
    /// The provider whose policy (switching threshold) is loaded: each provider has its own.
    policy_provider: String,
    /// The account being signed in again (re-login), when the dialog is for that.
    reauth_id: Option<String>,
    /// The key typed for the OpenAI-compatible provider being saved, until it is stored.
    endpoint_key: String,
}

thread_local! {
    static POLL: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static HANDLE: RefCell<Option<Rc<client::Handle>>> = const { RefCell::new(None) };
    static DATA: RefCell<Data> = RefCell::new(Data::default());
}

fn rpc(tag: &str, method: &str, params: Value) {
    if let Some(h) = HANDLE.with(|c| c.borrow().clone()) {
        h.send(Command::Rpc {
            tag: tag.to_string(),
            method: method.to_string(),
            params,
        });
    }
}

fn note(app: &AppWindow, text: &str) {
    let st = app.global::<AccountsState>();
    st.set_note(text.into());
    st.set_note_detail("".into());
    st.set_detail_open(false);
}

/// A short line with the whole error behind "show details".
fn detailed(app: &AppWindow, text: &str, full: &str) {
    let st = app.global::<AccountsState>();
    st.set_note(text.into());
    st.set_note_detail(full.into());
    st.set_detail_open(false);
}

fn login_note(app: &AppWindow, text: &str) {
    let st = app.global::<AccountsState>();
    st.set_login_note(text.into());
    st.set_login_detail("".into());
    st.set_login_detail_open(false);
}

/// A sign-in error: one line, the whole text on request.
fn login_error(app: &AppWindow, e: &str) {
    let st = app.global::<AccountsState>();
    st.set_login_note(crate::errmsg::login_short(e).into());
    st.set_login_detail(e.into());
    st.set_login_detail_open(false);
    // Nothing is in progress any more: the buttons (paste the code, ...) are usable again.
    stop_poll();
    DATA.with(|d| d.borrow_mut().login_id = None);
    st.set_waiting(false);
}

/// While a sign-in is open, look at the accounts every few seconds: a new one means it is done,
/// whether or not the notification came.
fn start_poll() {
    stop_poll();
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        d.ids_at_start = d.accounts.iter().map(|a| s(a, "id").to_string()).collect();
        d.poll_ticks = 0;
    });
    let t = slint::Timer::default();
    t.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(3),
        || {
            rpc(
                "acct.poll",
                "inocode/accounts/list",
                json!({ "refresh": false }),
            );
        },
    );
    POLL.with(|p| *p.borrow_mut() = Some(t));
}

fn stop_poll() {
    POLL.with(|p| *p.borrow_mut() = None);
}

/// Cancel a sign-in in progress (closing the dialog, another provider, the button).
fn cancel_login_now(app: &AppWindow) {
    stop_poll();
    if let Some(id) = DATA.with(|d| d.borrow_mut().login_id.take()) {
        rpc(
            "acct.login.cancel",
            "inocode/accounts/login/cancel",
            json!({ "loginId": id }),
        );
    }
    let st = app.global::<AccountsState>();
    st.set_waiting(false);
    st.set_code_open(false);
    st.set_device_code("".into());
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// The page was opened: load the accounts, the providers and the policy.
pub(crate) fn open(app: &AppWindow) {
    cancel_login_now(app);
    {
        let st = app.global::<AccountsState>();
        st.set_provider_id("".into());
        st.set_account_id("".into());
        st.set_reorder(false);
        st.set_loading(true);
    }
    note(app, "");
    refresh(false);
    rpc("acct.providers", "inocode/providers/list", json!({}));
    reload_endpoints();
}

/// The connection settings of the providers (config's model_providers and the default one).
pub(crate) fn reload_endpoints() {
    rpc("acct.mp", "modelProvider/list", json!({}));
}

fn refresh(force: bool) {
    rpc(
        "acct.list",
        "inocode/accounts/list",
        json!({ "refresh": force }),
    );
}

/// The sign-in again of the account `id` of the list's `kind`, over its stored credential.
pub(crate) fn reauth(app: &AppWindow, id: &str, kind: &str) {
    let entry = match kind {
        "claudeOauth" => "claude",
        "deepai" => "deepai",
        "muse-code" => "muse",
        _ => "chatgpt",
    };
    begin(app, entry);
    let st = app.global::<AccountsState>();
    st.set_add_title(crate::i18n::tr("再ログイン").into());
    DATA.with(|d| d.borrow_mut().reauth_id = Some(id.to_string()));
}

/// A sign-in entry (ChatGPT, Claude, API key): the same call from the empty page, the add dialog,
/// the home screen and the sidebar.
pub(crate) fn begin(app: &AppWindow, kind: &str) {
    crate::settings_page::begin_dialog(app);
    let (pid, aid) = {
        let st = app.global::<AccountsState>();
        (
            st.get_provider_id().to_string(),
            st.get_account_id().to_string(),
        )
    };
    crate::settings_page::show_accounts(app);
    // Showing the page starts at the top; an entry used inside a provider stays there.
    if !pid.is_empty() {
        enter_provider(app, &pid, false);
        if !aid.is_empty() {
            enter_account(app, &aid, false);
        }
    }
    let st = app.global::<AccountsState>();
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        d.reauth_id = None;
        d.replace_id = None;
    });
    st.set_add_alias("".into());
    st.set_add_key("".into());
    st.set_code_value("".into());
    st.set_code_open(false);
    st.set_waiting(false);
    st.set_login_note("".into());
    st.set_device_code("".into());
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        d.login_id = None;
        d.auth_url.clear();
    });
    endpoint_form(app, "", "", "");
    // A sign-in entry of a known provider opens that provider's screen.
    let known = match kind {
        "chatgpt" => Some("openai"),
        "claude" => Some("claude"),
        "deepai" => Some("deepai"),
        "muse" => Some("muse"),
        k if k.starts_with("key:") => Some(&k[4..]),
        _ => None,
    };
    if let Some(id) = known {
        if st.get_provider_id().as_str() != id {
            enter_provider(app, id, false);
        }
    }
    match kind {
        "chatgpt" => {
            st.set_add_kind("chatgpt".into());
            st.set_add_title(crate::i18n::tr("ChatGPT でログイン").into());
            st.set_add_step(2);
        }
        "claude" => {
            st.set_add_kind("claude".into());
            st.set_add_title(crate::i18n::tr("Claude でログイン").into());
            st.set_add_step(2);
        }
        "deepai" => {
            st.set_add_kind("deepai".into());
            st.set_add_title(crate::i18n::tr("DeepAI でログイン").into());
            st.set_add_step(2);
        }
        "muse" => {
            st.set_add_kind("muse".into());
            st.set_add_title(crate::i18n::tr("Muse でログイン").into());
            st.set_add_step(2);
        }
        // inocode-server has no OpenAI API of its own: it is one more OpenAI-compatible endpoint.
        "key:openai" if !client::legacy() => {
            endpoint_form(app, "", "OpenAI", "https://api.openai.com/v1");
            st.set_add_title(crate::i18n::tr("OpenAI 互換のプロバイダーを追加").into());
            st.set_add_step(3);
        }
        k if k.starts_with("key:") => {
            st.set_add_kind(k.into());
            st.set_add_title(
                crate::i18n::trf(
                    "{} API キー",
                    &[&crate::settings_page::provider_name(&k[4..])],
                )
                .into(),
            );
            st.set_add_step(2);
        }
        other => {
            st.set_search(if other == "key" {
                crate::i18n::tr("API キー").into()
            } else {
                "".into()
            });
            st.set_add_step(1);
            set_rows(app);
        }
    }
}

/// Open the reset-credit history of an account and ask for it.
/// Fills the form of an OpenAI-compatible provider: a new one, or `editing`.
fn endpoint_form(app: &AppWindow, editing: &str, name: &str, url: &str) {
    let st = app.global::<AccountsState>();
    st.set_edit_id(editing.into());
    st.set_np_name(name.into());
    st.set_np_url(url.into());
    st.set_np_env("".into());
    st.set_np_key("".into());
}

/// The id a provider named `name` gets on the server. The screens' names of the sign-in providers
/// stay theirs.
fn endpoint_id(name: &str) -> String {
    let id = crate::settings_page::slug(name);
    match id.as_str() {
        "openai" | "chatgpt" | "claude" | "anthropic" | "muse" | "deepai" | "gpt-oauth"
        | "claude-oauth" | "muse-code" => format!("{id}-api"),
        _ => id,
    }
}

/// Whether `url` is of a server on this computer, which may ask for no key.
fn on_this_computer(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    host.starts_with("[::1]") || matches!(host.split(':').next(), Some("localhost" | "127.0.0.1"))
}

/// Why a provider cannot be saved so, or `None`. `taken` are the ids there are.
fn endpoint_problem(
    editing: &str,
    name: &str,
    url: &str,
    key: &str,
    taken: &[String],
) -> Option<String> {
    let local = on_this_computer(url);
    if (editing.is_empty() && name.is_empty()) || url.is_empty() {
        return Some(crate::i18n::tr("名前とベース URL を入力してください"));
    }
    if !(url.starts_with("https://") || (local && url.starts_with("http://"))) {
        return Some(crate::i18n::tr(
            "ベース URL は https:// で始めてください(http:// はこのコンピューターだけ)",
        ));
    }
    if editing.is_empty() && taken.contains(&endpoint_id(name)) {
        return Some(crate::i18n::tr("同じ名前のプロバイダーがあります"));
    }
    if editing.is_empty() && key.is_empty() && !local {
        return Some(crate::i18n::tr("API キーを入力してください"));
    }
    None
}

/// Saves the form on inocode-server: the provider, then its key, then its models are listed.
fn save_endpoint(app: &AppWindow) {
    let st = app.global::<AccountsState>();
    let editing = st.get_edit_id().to_string();
    let name = st.get_np_name().trim().to_string();
    let url = st.get_np_url().trim().to_string();
    let key = st.get_np_key().trim().to_string();
    let taken: Vec<String> =
        DATA.with(|d| d.borrow().endpoints.iter().map(|e| e.0.clone()).collect());
    if let Some(problem) = endpoint_problem(&editing, &name, &url, &key, &taken) {
        login_note(app, &problem);
        return;
    }
    DATA.with(|d| d.borrow_mut().endpoint_key = key);
    if editing.is_empty() {
        rpc(
            "acct.endpoint",
            "inocode/providers/add",
            json!({ "id": endpoint_id(&name), "kind": "openai", "base_url": url }),
        );
    } else {
        rpc(
            "acct.endpoint",
            "inocode/providers/update",
            json!({ "id": editing, "base_url": url }),
        );
    }
}

/// The provider `id` and its key are stored: its screen opens and its models are read, which also
/// tells whether the endpoint answers.
fn endpoint_saved(app: &AppWindow, id: &str) {
    endpoint_form(app, "", "", "");
    app.global::<AccountsState>().set_add_step(0);
    refresh(false);
    rpc("acct.providers", "inocode/providers/list", json!({}));
    reload_endpoints();
    crate::model_init::refresh_providers();
    enter_provider(app, id, true);
    app.global::<AccountsState>().invoke_reload_models();
}

pub(crate) fn open_history_modal(app: &AppWindow, id: &str) {
    let st = app.global::<AccountsState>();
    st.set_history(ModelRc::default());
    st.set_history_error("".into());
    st.set_history_loading(true);
    st.set_history_open(true);
    rpc(
        "acct.history",
        "inocode/accounts/resetCredit/history",
        json!({ "id": id }),
    );
}

pub(crate) fn close_history_modal(app: &AppWindow) {
    app.global::<AccountsState>().set_history_open(false);
}

fn visit(app: &AppWindow) {
    let st = app.global::<AccountsState>();
    crate::nav::dialog_visit(
        app,
        crate::nav::Entry::Account(
            st.get_provider_id().to_string(),
            st.get_account_id().to_string(),
        ),
    );
}

/// Open a provider's screen.
fn enter_provider(app: &AppWindow, id: &str, record: bool) {
    if app.global::<AccountsState>().get_provider_id().as_str() != id {
        cancel_login_now(app);
    }
    let st = app.global::<AccountsState>();
    st.set_provider_id(id.into());
    st.set_provider_name(crate::settings_page::provider_name(id).into());
    st.set_account_id("".into());
    st.set_confirm_id("".into());
    st.set_reorder(false);
    st.set_threshold("".into());
    st.set_models_open(false);
    st.set_model_search("".into());
    load_models(app, id);
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        d.policy_provider = id.to_string();
        d.policy = Value::Null;
    });
    rpc(
        "acct.policy",
        "inocode/accounts/policy/read",
        json!({ "provider": id }),
    );
    st.set_settings(ModelRc::from(Rc::new(VecModel::from(
        Vec::<ProvSetting>::new(),
    ))));
    if id == "openai" {
        rpc("acct.cfg", "config/read", json!({ "includeLayers": false }));
    }
    render(app);
    set_rows(app);
    if record {
        visit(app);
    }
}

/// Reads the models of the provider `id`, those turned off too.
fn load_models(app: &AppWindow, id: &str) {
    DATA.with(|d| d.borrow_mut().models.clear());
    show_models(app);
    if client::legacy() {
        return;
    }
    rpc(
        &format!("acct.models:{id}"),
        "inocode/models/list",
        json!({ "provider": client::server_provider(id), "include_hidden": true }),
    );
}

/// The switches of the models whose name has the search text in it, and how many are on.
fn show_models(app: &AppWindow) {
    let st = app.global::<AccountsState>();
    let search = st.get_model_search().trim().to_lowercase();
    DATA.with(|d| {
        let models = &d.borrow().models;
        let on = models.iter().filter(|m| m.1).count();
        st.set_models_count(
            match models.len() {
                0 => String::new(),
                all => crate::i18n::trf("{} / {} 有効", &[&on, &all]),
            }
            .into(),
        );
        st.set_models(ModelRc::from(Rc::new(VecModel::from(
            models
                .iter()
                .filter(|m| m.0.to_lowercase().contains(&search))
                .map(|m| ModelSwitch {
                    id: m.0.as_str().into(),
                    on: m.1,
                })
                .collect::<Vec<_>>(),
        ))));
    });
}

/// The models as `models/list` gives them, on unless they are among the ones turned off.
fn models_of(answer: &Value) -> Vec<(String, bool)> {
    let off: Vec<&str> = answer["disabled_models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut models: Vec<(String, bool)> = answer["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str())
        .map(|id| (id.to_string(), !off.contains(&id)))
        .collect();
    // One that is off and no longer listed can still be turned on.
    for id in off {
        if models.iter().all(|m| m.0 != id) {
            models.push((id.to_string(), false));
        }
    }
    models
}

/// The history stepped to the models of `provider`.
pub(crate) fn show_models_at(app: &AppWindow, provider: &str) {
    show_at(app, provider, "");
    app.global::<AccountsState>().set_models_open(true);
}

fn enter_account(app: &AppWindow, id: &str, record: bool) {
    let st = app.global::<AccountsState>();
    st.set_models_open(false);
    st.set_account_id(id.into());
    st.set_confirm_id("".into());
    render(app);
    st.set_rename_text(st.get_cur().alias);
    if record {
        visit(app);
    }
}

/// The history stepped to a screen of the account section.
pub(crate) fn show_at(app: &AppWindow, provider: &str, account: &str) {
    crate::settings_page::show_accounts(app);
    if provider.is_empty() {
        return;
    }
    enter_provider(app, provider, false);
    if !account.is_empty() {
        enter_account(app, account, false);
    }
}

/// The dialog's list: one row per sign-in method of each provider, filtered by the search text.
fn set_rows(app: &AppWindow) {
    let pid = app.global::<AccountsState>().get_provider_id().to_string();
    let q = if pid.is_empty() {
        app.global::<AccountsState>().get_search().to_lowercase()
    } else {
        String::new()
    };
    let mut providers = DATA.with(|d| d.borrow().providers.clone());
    // The ways to sign in that each known provider always has, whatever the server lists.
    for (id, name, kinds) in [
        ("openai", "OpenAI", ["chatgpt", "apiKey"]),
        ("claude", "Claude", ["claudeOauth", "apiKey"]),
    ] {
        match providers.iter_mut().find(|p| p.0 == id) {
            Some(p) => {
                for k in kinds {
                    if !p.2.iter().any(|x| x == k) {
                        p.2.push(k.to_string());
                    }
                }
            }
            None => providers.push((
                id.to_string(),
                name.to_string(),
                kinds.iter().map(|k| k.to_string()).collect(),
            )),
        }
    }
    let mut rows = Vec::new();
    for (id, name, kinds) in providers.iter().filter(|p| pid.is_empty() || p.0 == pid) {
        for k in kinds {
            let (rid, title, kind) = match k.as_str() {
                "chatgpt" => (
                    "chatgpt".to_string(),
                    "ChatGPT".to_string(),
                    crate::i18n::tr("ログイン"),
                ),
                "claudeOauth" => (
                    "claude".to_string(),
                    crate::i18n::tr("Claude(サブスクリプション)"),
                    crate::i18n::tr("ログイン"),
                ),
                "apiKey" => (
                    format!("key:{id}"),
                    crate::i18n::trf("{} API キー", &[&name]),
                    crate::i18n::tr("API キー"),
                ),
                _ => continue,
            };
            if q.is_empty()
                || title.to_lowercase().contains(&q)
                || kind.to_lowercase().contains(&q)
                || name.to_lowercase().contains(&q)
            {
                rows.push(AddRow {
                    id: rid.into(),
                    title: title.into(),
                    kind: kind.into(),
                    provider: id.as_str().into(),
                });
            }
        }
    }
    // DeepAI signs in through the browser as well as with a pasted key (its authKinds list the key only).
    if let Some((id, name, _)) = providers
        .iter()
        .find(|p| p.0 == "deepai" && (pid.is_empty() || p.0 == pid))
    {
        let title = crate::i18n::trf("{} でログイン", &[&name]);
        if q.is_empty()
            || title.to_lowercase().contains(&q)
            || crate::i18n::tr("ログイン").contains(&q)
            || name.to_lowercase().contains(&q)
        {
            rows.insert(
                0,
                AddRow {
                    id: "deepai".into(),
                    title: title.into(),
                    kind: crate::i18n::tr("ログイン").into(),
                    provider: id.as_str().into(),
                },
            );
        }
    }
    app.global::<AccountsState>()
        .set_add_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
}

/// How a provider writes its usage: OpenAI as what is left (Codex Desktop), Claude as what is used
/// (Claude Desktop).
fn shows_remaining(provider: &str) -> bool {
    provider != "claude"
}

fn bar(label: &str, w: &Value, remaining: bool) -> Option<AcctBar> {
    let pct = w.get("usedPercent").and_then(Value::as_f64)?;
    Some(AcctBar {
        label: label.into(),
        pct: pct as f32,
        remaining,
        reset: reset_text(w.get("resetsAt").and_then(Value::as_i64)).into(),
    })
}

/// "1時間20分", "4日8時間", "5分".
fn span_jp(secs: i64) -> String {
    let secs = secs.max(0);
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        crate::i18n::trf("{}日{}時間", &[&d, &h])
    } else if h > 0 {
        crate::i18n::trf("{}時間{}分", &[&h, &m])
    } else {
        crate::i18n::trf("{}分", &[&m.max(1)])
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// (year, month, day, hour, minute) in this computer's time zone, from seconds since 1970.
fn local_parts(ts: i64) -> (i64, i64, i64, i64, i64) {
    let secs = ts + local_offset_minutes() * 60;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil-from-days (proleptic Gregorian)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d, rem / 3600, (rem % 3600) / 60)
}

/// When it comes back, as Codex Desktop writes it: the time of day within a day ("18:20"), the
/// date and the time after that ("11月16日の3:00"); then how long that is.
fn when_text(at: i64) -> String {
    let (_, m, d, hh, mm) = local_parts(at);
    if at - now_secs() < 86_400 {
        format!("{hh}:{mm:02}")
    } else {
        crate::i18n::trf("{}月{}日の{}:{}", &[&m, &d, &hh, &format!("{mm:02}")])
    }
}

/// "18:20にリセット · あと2時間11分"; empty when the time is past or unknown.
fn reset_text(at: Option<i64>) -> String {
    match at.filter(|t| *t > now_secs()) {
        Some(t) => crate::i18n::trf(
            "{}にリセット · あと{}",
            &[&when_text(t), &span_jp(t - now_secs())],
        ),
        None => String::new(),
    }
}

/// The accounts in the order of use: the highest priority first, the server's order inside a tie.
fn ordered(accounts: &[Value]) -> Vec<Value> {
    let mut v = accounts.to_vec();
    v.sort_by_key(|a| std::cmp::Reverse(a.get("priority").and_then(Value::as_i64).unwrap_or(0)));
    v
}

/// The mean of the used percentages of one window over the accounts that report it.
fn mean(accounts: &[Value], key: &str) -> Option<i64> {
    let vals: Vec<f64> = accounts
        .iter()
        .filter_map(|a| {
            a.get("usage")
                .filter(|u| u.is_object())
                .and_then(|u| u.get(key))
                .and_then(|w| w.get("usedPercent"))
                .and_then(Value::as_f64)
        })
        .collect();
    if vals.is_empty() {
        None
    } else {
        Some((vals.iter().sum::<f64>() / vals.len() as f64).round() as i64)
    }
}

fn provider_of(a: &Value) -> &str {
    if s(a, "provider").is_empty() {
        "openai"
    } else {
        s(a, "provider")
    }
}

/// The mean usage of the accounts as two bars (5 hours, week); none when they report none.
fn mean_bars(accounts: &[Value], provider: &str) -> Vec<RowBar> {
    let mut bars = Vec::new();
    for (key, label) in [
        ("fiveHour", crate::i18n::tr("5時間")),
        ("weekly", crate::i18n::tr("週")),
    ] {
        if let Some(n) = mean(accounts, key) {
            let (fill, text) = if shows_remaining(provider) {
                (
                    (100 - n).clamp(0, 100) as f32,
                    crate::i18n::trf("残り {}%", &[&(100 - n).clamp(0, 100)]),
                )
            } else {
                (n as f32, crate::i18n::trf("{}% 使用", &[&n]))
            };
            bars.push(RowBar {
                label: label.into(),
                pct: fill,
                used: n as f32,
                text: text.into(),
            });
        }
    }
    bars
}

/// Whether the provider `id` is an endpoint with a static key that a person set up.
fn is_custom(id: &str) -> bool {
    !matches!(id, "openai" | "claude")
        && DATA.with(|d| {
            d.borrow()
                .providers
                .iter()
                .any(|p| p.0 == id && p.2.iter().any(|k| k == "apiKey"))
        })
}

/// The rows of the top level: the providers of the server plus any provider an account names.
fn render_providers(app: &AppWindow, all: &[Value]) {
    let mut list: Vec<(String, String)> = DATA.with(|d| {
        d.borrow()
            .providers
            .iter()
            .map(|p| (p.0.clone(), p.1.clone()))
            .collect()
    });
    // OpenAI and Claude are always there, even when the server does not list them.
    for (id, name) in [("openai", "OpenAI"), ("claude", "Claude")] {
        if !list.iter().any(|p| p.0 == id) {
            list.push((id.into(), name.into()));
        }
    }
    for a in all {
        let id = provider_of(a);
        if !list.iter().any(|p| p.0 == id) {
            list.push((id.to_string(), crate::settings_page::provider_name(id)));
        }
    }
    let custom: Vec<String> = list
        .iter()
        .map(|p| p.0.clone())
        .filter(|id| is_custom(id))
        .collect();
    let rows: Vec<ProvRow> = list
        .iter()
        .map(|(id, name)| {
            let mine: Vec<Value> = all
                .iter()
                .filter(|a| provider_of(a) == id)
                .cloned()
                .collect();
            let tone = if mine.is_empty() {
                "off"
            } else if mine
                .iter()
                .any(|a| s(a, "state") == "active" && a["needsReauth"] != true)
            {
                "ok"
            } else {
                "warn"
            };
            // An endpoint is told by where it is; without a key it has no account.
            let url = DATA.with(|d| {
                let d = d.borrow();
                let of = d.endpoints.iter().find(|e| e.0 == *id);
                of.filter(|_| custom.contains(id)).map(|e| e.2.clone())
            });
            let keyless = mine.is_empty() && url.as_deref().is_some_and(on_this_computer);
            ProvRow {
                id: id.as_str().into(),
                name: name.as_str().into(),
                count: if keyless { -1 } else { mine.len() as i32 },
                bars: ModelRc::from(Rc::new(VecModel::from(mean_bars(&mine, id.as_str())))),
                summary: url.unwrap_or_default().into(),
                tone: if keyless { "ok" } else { tone }.into(),
            }
        })
        .collect();
    let mut rows = rows;
    // Providers added through the config (OpenAI-compatible) have no accounts.
    let ends = DATA.with(|d| d.borrow().endpoints.clone());
    for (id, name, url) in ends {
        if !rows.iter().any(|r| r.id.as_str() == id) {
            rows.push(ProvRow {
                id: id.as_str().into(),
                name: name.as_str().into(),
                count: -1,
                bars: ModelRc::default(),
                summary: url.as_str().into(),
                tone: "ok".into(),
            });
        }
    }
    app.global::<AccountsState>()
        .set_provs(ModelRc::from(Rc::new(VecModel::from(rows))));
}

/// The reset-credit block of an account (usage.resetCredit): whether to show it, how many credits
/// can be used, a line when there is something to say instead of credits, and the credits.
pub(crate) fn credit_view(a: &Value) -> (bool, i32, String, Vec<GrantRow>) {
    let Some(c) = a
        .get("usage")
        .and_then(|u| u.get("resetCredit"))
        .filter(|c| c.is_object())
    else {
        return (false, 0, String::new(), Vec::new());
    };
    let now = now_secs();
    let left = c.get("resetsLeft").and_then(Value::as_i64);
    match s(c, "status") {
        // Not a thing of this account or plan: nothing to show.
        "none" | "unavailable" => return (false, 0, String::new(), Vec::new()),
        // Not read, and no earlier values to keep showing.
        "error" if left.is_none() => {
            return (
                true,
                0,
                crate::i18n::tr("利用量リセットの情報を取得できていません"),
                Vec::new(),
            )
        }
        _ => {}
    }
    let left = left.unwrap_or(0);
    let usable_all = c.get("usableNow").and_then(Value::as_bool).unwrap_or(false);
    let expires = |at: Option<i64>| -> String {
        match at.filter(|t| *t > now) {
            Some(t) => {
                let (_, m, d, hh, mm) = local_parts(t);
                crate::i18n::trf("有効期限 {}/{} {}:{}", &[&m, &d, &hh, &format!("{mm:02}")])
            }
            None => String::new(),
        }
    };
    let title = |v: &Value| -> String {
        let t = s(v, "label").trim();
        if t.is_empty() {
            crate::i18n::tr("利用量リセット")
        } else {
            t.to_string()
        }
    };
    let mut grants = Vec::new();
    for g in c
        .get("grants")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        if g.get("resetsLeft").and_then(Value::as_i64).unwrap_or(1) <= 0 {
            continue;
        }
        let usable = g
            .get("usableNow")
            .and_then(Value::as_bool)
            .unwrap_or(usable_all)
            && !g.get("paused").and_then(Value::as_bool).unwrap_or(false);
        grants.push(GrantRow {
            id: s(g, "id").into(),
            title: title(g).into(),
            expires: expires(g.get("endsAt").and_then(Value::as_i64)).into(),
            usable,
        });
    }
    // The server told only how many there are: one line for them.
    if grants.is_empty() && left > 0 {
        grants.push(GrantRow {
            id: "".into(),
            title: crate::i18n::tr("利用量リセット").into(),
            expires: expires(c.get("endsAt").and_then(Value::as_i64)).into(),
            usable: usable_all,
        });
    }
    let line = if left <= 0 {
        crate::i18n::tr("利用可能なリセットはありません")
    } else {
        String::new()
    };
    (true, left as i32, line, grants)
}

/// Minutes east of UTC of this computer's time zone (0 where it cannot be read).
fn local_offset_minutes() -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct Tzi {
            bias: i32,
            std_name: [u16; 32],
            std_date: [u16; 8],
            std_bias: i32,
            dst_name: [u16; 32],
            dst_date: [u16; 8],
            dst_bias: i32,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetTimeZoneInformation(info: *mut Tzi) -> u32;
        }
        let mut t = Tzi {
            bias: 0,
            std_name: [0; 32],
            std_date: [0; 8],
            std_bias: 0,
            dst_name: [0; 32],
            dst_date: [0; 8],
            dst_bias: 0,
        };
        // 1 standard time, 2 daylight time
        let r = unsafe { GetTimeZoneInformation(&mut t) };
        if r == 0xFFFF_FFFF {
            return 0;
        }
        let extra = if r == 2 { t.dst_bias } else { t.std_bias };
        -((t.bias + extra) as i64)
    }
    #[cfg(target_os = "android")]
    return crate::platform::utc_offset_minutes();
    #[cfg(not(any(windows, target_os = "android")))]
    {
        0
    }
}

/// "2026/11/11 09:46" in this computer's time zone, from seconds (or milliseconds) since 1970.
fn local_stamp(ts: i64) -> String {
    let (y, m, d, hh, mm) = local_parts(if ts > 100_000_000_000 { ts / 1000 } else { ts });
    format!("{y}/{m:02}/{d:02} {hh:02}:{mm:02}")
}

/// The lines of a reset-credit history reply, newest first.
fn history_rows(v: &Value) -> Vec<HistRow> {
    let list = v
        .get("entries")
        .or_else(|| v.get("history"))
        .or_else(|| v.get("events"))
        .and_then(Value::as_array)
        .or_else(|| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut list: Vec<&Value> = list.iter().collect();
    list.sort_by_key(|e| std::cmp::Reverse(e.get("ts").and_then(Value::as_i64).unwrap_or(0)));
    list.into_iter()
        .map(|e| {
            let kind = match s(e, "kind") {
                "granted" => crate::i18n::tr("付与された"),
                "used" => crate::i18n::tr("使用(このアプリ)"),
                "usedElsewhere" => crate::i18n::tr("使用(その他)"),
                "expired" => crate::i18n::tr("期限切れ"),
                "quotaReset" => crate::i18n::tr("枠がリセットされた"),
                "error" => crate::i18n::tr("取得失敗"),
                other if !other.is_empty() => other.to_string(),
                _ => crate::i18n::tr("不明"),
            };
            // A use whose result was never confirmed says so.
            let unknown = s(e, "kind") == "used"
                && (matches!(s(e, "result"), "unknown" | "pending")
                    || e.get("ok").is_some_and(Value::is_null)
                    || e.get("confirmed").and_then(Value::as_bool) == Some(false));
            let detail = if unknown && s(e, "detail").is_empty() {
                crate::i18n::tr("結果を確認できていません")
            } else {
                s(e, "detail").to_string()
            };
            HistRow {
                when: e
                    .get("ts")
                    .and_then(Value::as_i64)
                    .map(local_stamp)
                    .unwrap_or_default()
                    .into(),
                kind: kind.into(),
                title: s(e, "label").into(),
                detail: detail.into(),
            }
        })
        .collect()
}

/// "2026-11-13T00:00:00Z" as seconds since the epoch (UTC); None when it is not that form.
fn iso_secs(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let n = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d, hh, mm, ss) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    // days from civil (Howard Hinnant)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + hh * 3600 + mm * 60 + ss)
}

/// The cyber program of `provider`'s account in use, as its model lists (read with the account in
/// use) tell it: Claude's CVP badge, else "Daybreak" when ChatGPT offers a model a Daybreak
/// program; "" when none is known.
fn cyber_of(provider: &str) -> String {
    STATE.with(|s| {
        let st = s.borrow();
        let cvp = st
            .enrich
            .iter()
            .filter(|((p, _), _)| p == provider)
            .map(|(_, e)| e.badge.as_str())
            .find(|b| b.starts_with("CVP"));
        match cvp {
            Some(b) => b.to_string(),
            None if crate::state::visible_models(&st)
                .iter()
                .any(|m| m.provider == provider && m.daybreak()) =>
            {
                "Daybreak".to_string()
            }
            None => String::new(),
        }
    })
}

fn card(a: &Value, now: i64, cyber: &str) -> AcctCard {
    let credit = credit_view(a);
    let kind = s(a, "kind");
    let provider = provider_of(a);
    let mut bars = Vec::new();
    if let Some(u) = a.get("usage").filter(|u| u.is_object()) {
        for (key, name) in [
            ("fiveHour", crate::i18n::tr("5時間")),
            ("weekly", crate::i18n::tr("週")),
        ] {
            if let Some(b) = u
                .get(key)
                .filter(|w| !w.is_null())
                .and_then(|w| bar(&name, w, shows_remaining(provider)))
            {
                bars.push(b);
            }
        }
    }
    // DeepAI: the Theos balance as a bar (what is left of what was granted), or why it is not read.
    let mut balance_error = String::new();
    if let Some(d) = a.get("deepai").filter(|d| d.is_object()) {
        match s(d, "balanceStatus") {
            "ok" => {
                let bal = s(d, "balance");
                let granted = s(d, "granted");
                let (b, g) = (bal.parse::<f64>().ok(), granted.parse::<f64>().ok());
                if let Some(b) = b {
                    let used = match g {
                        Some(g) if g > 0.0 => ((g - b) / g * 100.0).clamp(0.0, 100.0) as f32,
                        _ => 0.0,
                    };
                    let label = if granted.is_empty() {
                        crate::i18n::trf("Theos 残高 {}", &[&bal])
                    } else {
                        crate::i18n::trf("Theos 残高 {} / {}", &[&bal, &granted])
                    };
                    bars.push(AcctBar {
                        label: label.into(),
                        pct: used,
                        remaining: true,
                        reset: reset_text(iso_secs(s(d, "refreshAt"))).into(),
                    });
                }
            }
            "error" => {
                balance_error = if s(d, "error").is_empty() {
                    crate::i18n::tr("残高を取得できませんでした")
                } else {
                    crate::errmsg::short(s(d, "error"))
                }
            }
            _ => {}
        }
    }
    let full = bars.iter().any(|b| b.pct >= 99.5);
    let recover = a
        .get("cooldownUntil")
        .and_then(Value::as_i64)
        .filter(|t| *t > now)
        .map(|t| crate::i18n::trf("{}に回復 · あと{}", &[&when_text(t), &span_jp(t - now)]))
        .unwrap_or(balance_error);
    let in_use = a.get("inUse").and_then(Value::as_bool).unwrap_or(false);
    let (badge, tone) = match s(a, "state") {
        state if state != "disabled" && a["needsReauth"] == true => {
            (crate::i18n::tr("再サインインが必要です"), "warn")
        }
        "cooldown" if full => (crate::i18n::tr("上限に達しています"), "warn"),
        "cooldown" => (crate::i18n::tr("今は使えません"), "warn"),
        "disabled" => (crate::i18n::tr("停止中"), "off"),
        "active" | "" if in_use => (crate::i18n::tr("使用中"), "ok"),
        "active" | "" => (crate::i18n::tr("使用できます"), "ok"),
        // A state this version does not know: not shown as it is.
        _ => (crate::i18n::tr("状態を取得できません"), "off"),
    };
    AcctCard {
        id: s(a, "id").into(),
        alias: s(a, "alias").into(),
        email: s(a, "email").into(),
        owner: s(a, "name").into(),
        provider: crate::settings_page::provider_name(provider).into(),
        kind_label: match kind {
            "apiKey" => crate::i18n::tr("API キー"),
            "claudeOauth" => crate::i18n::tr("サブスクリプション"),
            "deepai" | "muse-code" => crate::settings_page::provider_name(provider),
            _ => "ChatGPT".to_string(),
        }
        .into(),
        plan: s(a, "plan").into(),
        badge: badge.into(),
        recover: recover.into(),
        tone: tone.into(),
        cyber: if in_use {
            cyber.into()
        } else {
            Default::default()
        },
        in_use,
        enabled: s(a, "state") != "disabled",
        can_reauth: kind != "apiKey"
            && !a.get("isDefault").and_then(Value::as_bool).unwrap_or(false),
        bars: ModelRc::from(Rc::new(VecModel::from(bars))),
        credit_usable: a
            .get("usage")
            .and_then(|u| u.get("resetCredit"))
            .and_then(|c| c.get("usableNow"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        credit_left: a
            .get("usage")
            .and_then(|u| u.get("resetCredit"))
            .and_then(|c| c.get("resetsLeft"))
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32,
        credit_shown: credit.0,
        credit_count: credit.1,
        credit_line: credit.2.into(),
        grants: ModelRc::from(Rc::new(VecModel::from(credit.3))),
    }
}

fn render(app: &AppWindow) {
    let everything = DATA.with(|d| d.borrow().accounts.clone());
    render_providers(app, &everything);
    let st = app.global::<AccountsState>();
    let pid = st.get_provider_id().to_string();
    {
        let (url, found, def) = DATA.with(|d| {
            let d = d.borrow();
            match d.endpoints.iter().find(|e| e.0 == pid) {
                Some(e) => (e.2.clone(), true, d.default_provider == pid),
                None => (String::new(), false, false),
            }
        });
        st.set_endpoint_url(url.into());
        st.set_has_endpoint(found);
        st.set_is_default(def);
        st.set_custom(is_custom(&pid));
        st.set_pooled(
            pid.is_empty()
                || matches!(pid.as_str(), "openai" | "claude")
                || DATA.with(|d| d.borrow().providers.iter().any(|p| p.0 == pid)),
        );
    }
    let mine: Vec<Value> = everything
        .into_iter()
        .filter(|a| pid.is_empty() || provider_of(a) == pid)
        .collect();
    let now = now_secs();
    let cards: Vec<AcctCard> = ordered(&mine)
        .iter()
        .map(|a| card(a, now, &cyber_of(provider_of(a))))
        .collect();
    let aid = st.get_account_id().to_string();
    if !aid.is_empty() {
        match cards.iter().find(|c| c.id.as_str() == aid) {
            Some(c) => st.set_cur(c.clone()),
            // Deleted or gone: back to the provider's screen.
            None => st.set_account_id("".into()),
        }
    }
    st.set_cards(ModelRc::from(Rc::new(VecModel::from(cards))));
    st.set_loading(false);
    st.set_total(ModelRc::from(Rc::new(VecModel::from(mean_bars(
        &mine, &pid,
    )))));
}

fn show_policy(app: &AppWindow) {
    let p = DATA.with(|d| d.borrow().policy.clone());
    app.global::<AccountsState>().set_threshold(
        p.get("thresholdPercent")
            .and_then(Value::as_f64)
            .map(|n| (n.round() as i64).to_string())
            .unwrap_or_default()
            .into(),
    );
}

fn write_policy(change: impl FnOnce(&mut Value)) {
    let mut p = DATA.with(|d| d.borrow().policy.clone());
    if !p.is_object() {
        p = json!({});
    }
    change(&mut p);
    let provider = DATA.with(|d| d.borrow().policy_provider.clone());
    rpc(
        "acct.policy.write",
        "inocode/accounts/policy/write",
        json!({ "provider": provider, "policy": p }),
    );
}

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    app.global::<AccountsState>().set_legacy(client::legacy());
    HANDLE.with(|c| *c.borrow_mut() = Some(handle.clone()));
    let st = app.global::<AccountsState>();
    let weak = app.as_weak();
    st.on_refresh(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<AccountsState>().set_loading(true);
            refresh(true);
        }
    });
    let weak = app.as_weak();
    st.on_begin(move |kind| {
        if let Some(app) = weak.upgrade() {
            begin(&app, &kind);
        }
    });
    let weak = app.as_weak();
    st.on_close_add(move || {
        let Some(app) = weak.upgrade() else { return };
        cancel_login_now(&app);
        let st = app.global::<AccountsState>();
        st.set_add_step(0);
    });
    let weak = app.as_weak();
    st.on_search_changed(move |_| {
        if let Some(app) = weak.upgrade() {
            set_rows(&app);
        }
    });
    let weak = app.as_weak();
    st.on_pick_row(move |id| {
        if let Some(app) = weak.upgrade() {
            begin(&app, &id);
        }
    });
    let weak = app.as_weak();
    st.on_start_login(move |method| {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        let kind = st.get_add_kind().to_string();
        let provider = match kind.as_str() {
            "claude" => "claude",
            "deepai" => "deepai",
            "muse" => "muse",
            _ => "openai",
        };
        let alias = st.get_add_alias().trim().to_string();
        let alias = if alias.is_empty() {
            crate::settings_page::provider_name(provider)
        } else {
            alias
        };
        if let Some(id) = DATA.with(|d| d.borrow().reauth_id.clone()) {
            rpc(
                "acct.login.start",
                "inocode/accounts/reauth",
                json!({ "id": id, "method": method.as_str() }),
            );
        } else {
            rpc(
                "acct.login.start",
                "inocode/accounts/login/start",
                json!({ "alias": alias, "provider": provider, "method": method.as_str() }),
            );
        }
        login_note(&app, &crate::i18n::tr("ログインを開始しています…"));
    });
    let weak = app.as_weak();
    st.on_cancel_login(move || {
        let Some(app) = weak.upgrade() else { return };
        cancel_login_now(&app);
        login_note(&app, "");
    });
    let weak = app.as_weak();
    st.on_copy_link(move || {
        let Some(app) = weak.upgrade() else { return };
        let url = DATA.with(|d| d.borrow().auth_url.clone());
        match crate::platform::copy_text(url) {
            Ok(()) => login_note(&app, &crate::i18n::tr("リンクをコピーしました")),
            Err(_) => login_note(&app, &crate::i18n::tr("コピーできませんでした")),
        }
    });
    let weak = app.as_weak();
    st.on_submit_code(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        let code = st.get_code_value().trim().to_string();
        let Some(login_id) = DATA.with(|d| d.borrow().login_id.clone()) else {
            return;
        };
        if code.is_empty() {
            return;
        }
        st.set_code_value("".into());
        rpc(
            "acct.login.complete",
            "inocode/accounts/login/complete",
            json!({ "loginId": login_id, "code": code }),
        );
        login_note(&app, &crate::i18n::tr("確認しています…"));
    });
    let weak = app.as_weak();
    st.on_add_key_now(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        let key = st.get_add_key().trim().to_string();
        if key.is_empty() {
            login_note(&app, &crate::i18n::tr("API キーを入力してください"));
            return;
        }
        let kind = st.get_add_kind().to_string();
        let provider = kind.strip_prefix("key:").unwrap_or("openai").to_string();
        let alias = st.get_add_alias().trim().to_string();
        let alias = if alias.is_empty() {
            crate::settings_page::provider_name(&provider)
        } else {
            alias
        };
        // The key leaves the field at once.
        st.set_add_key("".into());
        // A key that replaces the one of an account: the account is updated, not added.
        if let Some(id) = DATA.with(|d| d.borrow().replace_id.clone()) {
            rpc(
                "acct.update",
                "inocode/accounts/update",
                json!({ "id": id, "apiKey": key }),
            );
            login_note(&app, &crate::i18n::tr("変更しています…"));
            return;
        }
        let mut params = json!({ "alias": alias, "apiKey": key });
        if provider != "openai" {
            params["provider"] = json!(provider);
        }
        if provider == "openai" {
            DATA.with(|d| d.borrow_mut().pending_key = Some(key));
        }
        rpc("acct.addkey", "inocode/accounts/addApiKey", params);
        login_note(&app, &crate::i18n::tr("追加しています…"));
    });
    st.on_use_next(|id| {
        let thread = STATE.with(|s| s.borrow().active.clone());
        let mut p = json!({ "id": id.to_string() });
        if !thread.is_empty() {
            p["threadId"] = json!(thread);
        }
        rpc("acct.act", "inocode/accounts/use", p);
    });
    st.on_toggle(|id, enabled| {
        rpc(
            "acct.act",
            "inocode/accounts/setEnabled",
            json!({ "id": id.to_string(), "enabled": enabled }),
        )
    });
    st.on_rename(|id, alias| {
        let alias = alias.trim().to_string();
        if !alias.is_empty() {
            rpc(
                "acct.act",
                "inocode/accounts/rename",
                json!({ "id": id.to_string(), "alias": alias }),
            );
        }
    });
    let weak = app.as_weak();
    let weak_pid = move || {
        weak.upgrade()
            .map(|a| a.global::<AccountsState>().get_provider_id().to_string())
            .unwrap_or_default()
    };
    st.on_move_account(move |id, delta| {
        let pid = weak_pid();
        let list = DATA.with(|d| {
            ordered(
                &d.borrow()
                    .accounts
                    .iter()
                    .filter(|a| pid.is_empty() || provider_of(a) == pid)
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        });
        let ids: Vec<String> = list.iter().map(|a| s(a, "id").to_string()).collect();
        let Some(i) = ids.iter().position(|x| x == id.as_str()) else {
            return;
        };
        let j = i as i64 + delta as i64;
        if j < 0 || j as usize >= ids.len() {
            return;
        }
        let mut ids = ids;
        ids.swap(i, j as usize);
        // The list order becomes the priority: the first has the highest.
        let n = ids.len() as i64;
        for (k, aid) in ids.iter().enumerate() {
            let prio = (n - k as i64) * 10;
            let old = list
                .iter()
                .find(|a| s(a, "id") == aid)
                .and_then(|a| a.get("priority").and_then(Value::as_i64))
                .unwrap_or(0);
            if old != prio {
                rpc(
                    "acct.act",
                    "inocode/accounts/setPriority",
                    json!({ "id": aid, "priority": prio }),
                );
            }
        }
    });
    let weak = app.as_weak();
    st.on_reauth(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let kind = DATA
            .with(|d| {
                d.borrow()
                    .accounts
                    .iter()
                    .find(|a| s(a, "id") == id.as_str())
                    .map(|a| s(a, "kind").to_string())
            })
            .unwrap_or_default();
        reauth(&app, &id, &kind);
    });
    let weak = app.as_weak();
    st.on_remove(move |id| {
        if let Some(app) = weak.upgrade() {
            let st = app.global::<AccountsState>();
            st.set_confirm_id("".into());
            st.set_account_id("".into());
        }
        rpc(
            "acct.act",
            "inocode/accounts/remove",
            json!({ "id": id.to_string() }),
        );
    });
    let weak = app.as_weak();
    st.on_commit_threshold(move |t| match t.trim().parse::<i64>() {
        Ok(n) if (1..=100).contains(&n) => write_policy(|p| p["thresholdPercent"] = json!(n)),
        _ => {
            if let Some(app) = weak.upgrade() {
                note(
                    &app,
                    &crate::i18n::tr("しきい値は 1 から 100 の数で入力してください"),
                );
            }
        }
    });
    let weak = app.as_weak();
    st.on_choose_setting(move |key, index| {
        let Some(app) = weak.upgrade() else { return };
        let Some((_, label, opts)) = crate::settings_page::OPENAI_SETTINGS
            .iter()
            .find(|(k, _, _)| *k == key.as_str())
        else {
            return;
        };
        let Some((shown, wire)) = opts.get(index as usize) else {
            return;
        };
        crate::settings_page::write_config(&key, json!(wire));
        let st = app.global::<AccountsState>();
        let rows: Vec<ProvSetting> = st
            .get_settings()
            .iter()
            .map(|mut r| {
                if r.key == key {
                    r.value = crate::i18n::tr(shown).into();
                }
                r
            })
            .collect();
        let _ = label;
        st.set_settings(ModelRc::from(Rc::new(VecModel::from(rows))));
    });
    let weak = app.as_weak();
    st.on_open_provider(move |id| {
        if let Some(app) = weak.upgrade() {
            enter_provider(&app, &id, true);
        }
    });
    let weak = app.as_weak();
    st.on_open_account(move |id| {
        if let Some(app) = weak.upgrade() {
            enter_account(&app, &id, true);
        }
    });
    let weak = app.as_weak();
    st.on_open_models(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        st.set_models_open(true);
        crate::nav::dialog_visit(
            &app,
            crate::nav::Entry::Models(st.get_provider_id().to_string()),
        );
    });
    let weak = app.as_weak();
    st.on_search_models(move || {
        if let Some(app) = weak.upgrade() {
            show_models(&app);
        }
    });
    let weak = app.as_weak();
    st.on_switch_model(move |id, on| {
        let Some(app) = weak.upgrade() else { return };
        let provider = app.global::<AccountsState>().get_provider_id().to_string();
        DATA.with(|d| {
            for m in &mut d.borrow_mut().models {
                if m.0 == id.as_str() {
                    m.1 = on;
                }
            }
        });
        show_models(&app);
        rpc(
            &format!("acct.modelon:{provider}"),
            "inocode/models/enabled",
            json!({
                "provider": client::server_provider(&provider), "model": id.as_str(), "enabled": on,
            }),
        );
    });
    let weak = app.as_weak();
    st.on_back(move || {
        let Some(app) = weak.upgrade() else { return };
        cancel_login_now(&app);
        let st = app.global::<AccountsState>();
        if !st.get_account_id().is_empty() {
            st.set_account_id("".into());
            st.set_confirm_id("".into());
        } else {
            st.set_provider_id("".into());
            st.set_reorder(false);
        }
        render(&app);
        visit(&app);
    });
    let weak = app.as_weak();
    st.on_use_credit(move |id, grant| {
        if let Some(app) = weak.upgrade() {
            app.global::<AccountsState>().set_credit_result("".into());
        }
        let mut p = json!({ "id": id.to_string() });
        if !grant.is_empty() {
            p["grantId"] = json!(grant.to_string());
        }
        if let Some(op) = DATA.with(|d| d.borrow_mut().credit_op.take()) {
            p["operationId"] = json!(op);
        }
        rpc("acct.credit", "inocode/accounts/resetCredit/consume", p);
    });
    let weak = app.as_weak();
    st.on_open_history(move |id| {
        if let Some(app) = weak.upgrade() {
            open_history_modal(&app, &id);
            let st = app.global::<AccountsState>();
            crate::nav::dialog_visit(
                &app,
                crate::nav::Entry::Modal(
                    st.get_provider_id().to_string(),
                    st.get_account_id().to_string(),
                ),
            );
        }
    });
    let weak = app.as_weak();
    st.on_close_history(move || {
        let Some(app) = weak.upgrade() else { return };
        // The modal is a step of the dialog's history: closing it steps back.
        if crate::nav::dialog_at_modal() {
            crate::nav::dialog_go(&app, true);
        } else {
            close_history_modal(&app);
        }
    });
    let weak = app.as_weak();
    st.on_make_default(move || {
        if let Some(app) = weak.upgrade() {
            let pid = app.global::<AccountsState>().get_provider_id().to_string();
            if !pid.is_empty() {
                crate::settings_page::write_config("model_provider", json!(pid));
            }
        }
    });
    let weak = app.as_weak();
    st.on_reload_models(move || {
        let Some(app) = weak.upgrade() else { return };
        // The server reads the list again, without its cache; then the lists of the picker follow.
        let pid = app.global::<AccountsState>().get_provider_id().to_string();
        let params = if pid.is_empty() {
            json!({})
        } else {
            json!({ "modelProvider": pid })
        };
        rpc("acct.mrefresh", "inocode/models/refresh", params);
        note(&app, &crate::i18n::tr("モデルを再読み込みしています…"));
    });
    let weak = app.as_weak();
    st.on_replace_key(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let provider = DATA
            .with(|d| {
                d.borrow()
                    .accounts
                    .iter()
                    .find(|a| s(a, "id") == id.as_str())
                    .map(|a| provider_of(a).to_string())
            })
            .unwrap_or_else(|| "openai".into());
        begin(&app, &format!("key:{provider}"));
        let st = app.global::<AccountsState>();
        DATA.with(|d| d.borrow_mut().replace_id = Some(id.to_string()));
        st.set_add_title(crate::i18n::tr("API キーを変更").into());
    });
    let weak = app.as_weak();
    st.on_edit_provider(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        let pid = st.get_provider_id().to_string();
        let (name, url) = DATA.with(|d| {
            d.borrow()
                .endpoints
                .iter()
                .find(|e| e.0 == pid)
                .map(|e| (e.1.clone(), e.2.clone()))
                .unwrap_or_default()
        });
        endpoint_form(&app, &pid, &name, &url);
        st.set_login_note("".into());
        st.set_add_title(crate::i18n::tr("プロバイダーを編集").into());
        st.set_add_step(3);
    });
    let weak = app.as_weak();
    st.on_remove_provider(move |id| {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<AccountsState>();
        st.set_confirm_id("".into());
        if !client::legacy() {
            rpc(
                "acct.endpoint.remove",
                "inocode/providers/remove",
                json!({ "id": id.to_string() }),
            );
            return;
        }
        // null removes the key from config.toml
        crate::settings_page::write_config(&format!("model_providers.{id}"), Value::Null);
        st.set_provider_id("".into());
        st.set_account_id("".into());
        note(&app, &crate::i18n::tr("プロバイダーを削除しました"));
        reload_endpoints();
        crate::model_init::refresh_providers();
    });
    let weak = app.as_weak();
    st.on_add_compatible(move || {
        let Some(app) = weak.upgrade() else { return };
        if !client::legacy() {
            save_endpoint(&app);
            return;
        }
        let st = app.global::<AccountsState>();
        let (name, url) = (st.get_np_name().trim().to_string(), st.get_np_url().trim().to_string());
        let (env, key) = (st.get_np_env().trim().to_string(), st.get_np_key().trim().to_string());
        let editing = st.get_edit_id().to_string();
        // Editing: an empty key field keeps the key the provider has.
        if name.is_empty() || url.is_empty() || (editing.is_empty() && env.is_empty() && key.is_empty()) {
            login_note(&app, &crate::i18n::tr("名前、ベース URL、API キー(環境変数名か値)を入力してください"));
            return;
        }
        let mut cfg = json!({ "name": name, "base_url": url, "wire_api": "responses", "requires_openai_auth": false });
        if !editing.is_empty() {
            // only what is corrected: the wire format and the rest stay as they are
            cfg = json!({ "name": name, "base_url": url });
        }
        if !env.is_empty() {
            cfg["env_key"] = json!(env);
        }
        if !key.is_empty() {
            cfg["experimental_bearer_token"] = json!(key);
        }
        // The key leaves the field at once.
        st.set_np_key("".into());
        let key_path = if editing.is_empty() { format!("model_providers.{}", crate::settings_page::slug(&name)) } else { format!("model_providers.{editing}") };
        crate::settings_page::upsert_config(&key_path, cfg);
        st.set_edit_id("".into());
        st.set_np_name("".into());
        st.set_np_url("".into());
        st.set_np_env("".into());
        st.set_add_step(0);
        note(&app, &if editing.is_empty() { crate::i18n::tr("プロバイダーを追加しました") } else { crate::i18n::tr("プロバイダーを保存しました") });
        if !editing.is_empty() {
            reload_endpoints();
            crate::model_init::refresh_providers();
        }
    });
}

/// The model catalog changed: the cyber program of the account in use is drawn again.
pub(crate) fn on_enrich(app: &AppWindow) {
    if DATA.with(|d| !d.borrow().accounts.is_empty()) {
        render(app);
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if !tag.starts_with("acct.") {
        return;
    }
    let st = app.global::<AccountsState>();
    if let Some(provider) = tag.strip_prefix("acct.models:") {
        // The list may come after another provider was opened.
        if st.get_provider_id().as_str() == provider {
            if let Ok(v) = result {
                DATA.with(|d| d.borrow_mut().models = models_of(v));
                show_models(app);
            }
        }
        return;
    }
    if let Some(provider) = tag.strip_prefix("acct.modelon:") {
        if let Err(e) = result {
            note(
                app,
                &crate::i18n::trf("変更できませんでした: {}", &[&crate::errmsg::short(e)]),
            );
            if st.get_provider_id().as_str() == provider {
                load_models(app, provider);
            }
        }
        crate::model_init::refresh_providers();
        return;
    }
    let v = match result {
        Ok(v) => v,
        Err(e) => {
            match tag {
                "acct.list" => {
                    st.set_loading(false);
                    if crate::errmsg::unsupported(e) {
                        // An older server: one line, not an error per call.
                        st.set_unsupported(true);
                        st.set_cards(ModelRc::default());
                    } else {
                        detailed(
                            app,
                            &crate::i18n::trf(
                                "アカウントを読み込めませんでした: {}",
                                &[&crate::errmsg::short(e)],
                            ),
                            e,
                        );
                    }
                }
                "acct.addkey" => {
                    // The pool is not available: the plain API-key login of the main account.
                    if let Some(key) = DATA.with(|d| d.borrow_mut().pending_key.take()) {
                        rpc(
                            "acct.login.key",
                            "account/login/start",
                            json!({ "type": "apiKey", "apiKey": key }),
                        );
                    } else {
                        login_note(
                            app,
                            &crate::i18n::trf(
                                "追加できませんでした: {}",
                                &[&crate::errmsg::short(e)],
                            ),
                        );
                    }
                }
                "acct.login.start" | "acct.login.complete" => login_error(app, e),
                "acct.login.key" => login_note(
                    app,
                    &crate::i18n::trf("できませんでした: {}", &[&crate::errmsg::short(e)]),
                ),
                // The key was refused (or the account is gone): nothing changed.
                "acct.update" => login_note(
                    app,
                    &crate::i18n::trf("変更できませんでした: {}", &[&crate::errmsg::short(e)]),
                ),
                "acct.mrefresh" => note(
                    app,
                    &crate::i18n::trf(
                        "モデルを再読み込みできませんでした: {}",
                        &[&crate::errmsg::short(e)],
                    ),
                ),
                "acct.poll" => {}
                "acct.history" => {
                    st.set_history_loading(false);
                    st.set_history_error(
                        crate::i18n::trf(
                            "履歴を取得できませんでした: {}",
                            &[&crate::errmsg::short(e)],
                        )
                        .into(),
                    );
                }
                "acct.credit" => {
                    st.set_credit_result(
                        crate::i18n::trf(
                            "使用量をリセットできませんでした: {}",
                            &[&crate::errmsg::short(e)],
                        )
                        .into(),
                    );
                }
                "acct.endpoint" => login_note(
                    app,
                    &crate::i18n::trf("保存できませんでした: {}", &[&crate::errmsg::short(e)]),
                ),
                t if t.starts_with("acct.endpoint.key:") => {
                    // The provider is there without its key: saving again only changes it.
                    st.set_edit_id(t["acct.endpoint.key:".len()..].into());
                    login_note(
                        app,
                        &crate::i18n::trf(
                            "API キーを保存できませんでした: {}",
                            &[&crate::errmsg::short(e)],
                        ),
                    );
                }
                "acct.providers" | "acct.policy" => {}
                _ => detailed(
                    app,
                    &crate::i18n::trf("できませんでした: {}", &[&crate::errmsg::short(e)]),
                    e,
                ),
            }
            return;
        }
    };
    match tag {
        "acct.list" => {
            st.set_unsupported(false);
            DATA.with(|d| {
                d.borrow_mut().accounts = v
                    .get("accounts")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            });
            render(app);
        }
        "acct.providers" => {
            let list = v
                .get("providers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|p| {
                    (
                        s(p, "id").to_string(),
                        s(p, "name").to_string(),
                        p.get("authKinds")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect(),
                    )
                })
                .collect();
            DATA.with(|d| d.borrow_mut().providers = list);
            render(app);
            if st.get_add_step() == 1 || !st.get_provider_id().is_empty() {
                set_rows(app);
            }
        }
        "acct.policy" | "acct.policy.write" => {
            let p = v.get("policy").cloned().unwrap_or(Value::Null);
            if !p.is_null() {
                DATA.with(|d| d.borrow_mut().policy = p);
                show_policy(app);
            }
        }
        "acct.cfg" => {
            let config = v.get("config").cloned().unwrap_or(Value::Null);
            let rows: Vec<ProvSetting> = crate::settings_page::OPENAI_SETTINGS
                .iter()
                .map(|(key, label, opts)| {
                    let wire = crate::settings_page::lookup(&config, key)
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let cur = opts.iter().position(|(_, w)| *w == wire);
                    let desc = match *key {
                        "model_verbosity" => {
                            crate::i18n::tr("応答の長さの目安(Responses API の text.verbosity)。")
                        }
                        _ => crate::i18n::tr(
                            "推論の要約の詳細度(Responses API の reasoning.summary)。",
                        ),
                    };
                    ProvSetting {
                        key: (*key).into(),
                        title: crate::i18n::tr(label).into(),
                        desc: desc.into(),
                        value: cur
                            .map(|i| crate::i18n::tr(opts[i].0))
                            .unwrap_or_default()
                            .into(),
                        opts: ModelRc::from(Rc::new(VecModel::from(
                            opts.iter()
                                .map(|o| SharedString::from(crate::i18n::tr(o.0)))
                                .collect::<Vec<_>>(),
                        ))),
                    }
                })
                .collect();
            if st.get_provider_id().as_str() == "openai" {
                st.set_settings(ModelRc::from(Rc::new(VecModel::from(rows))));
            }
        }
        "acct.mp" => {
            let default = v
                .get("defaultProviderId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let list: Vec<(String, String, String)> = v
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|p| {
                    let id = s(p, "id");
                    (
                        id.to_string(),
                        if s(p, "name").is_empty() {
                            id.to_string()
                        } else {
                            s(p, "name").to_string()
                        },
                        s(p, "baseUrl").to_string(),
                    )
                })
                .collect();
            DATA.with(|d| {
                let mut d = d.borrow_mut();
                d.endpoints = list;
                d.default_provider = default;
            });
            render(app);
        }
        "acct.act" => {
            refresh(false);
            crate::model_init::refresh_providers();
        }
        "acct.history" => {
            st.set_history_loading(false);
            st.set_history(ModelRc::from(Rc::new(VecModel::from(history_rows(v)))));
        }
        "acct.credit" => {
            if v.get("ok").and_then(Value::as_bool).unwrap_or(true) {
                DATA.with(|d| d.borrow_mut().credit_op = None);
                st.set_credit_result(crate::i18n::tr("使用量をリセットしました").into());
                refresh(true);
            } else {
                let f = v.get("failure").cloned().unwrap_or(Value::Null);
                let retry = f.get("retryable").and_then(Value::as_bool).unwrap_or(false);
                DATA.with(|d| {
                    d.borrow_mut().credit_op = if retry {
                        v.get("operationId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    } else {
                        None
                    }
                });
                let why = match s(&f, "reason") {
                    "notUsable" => crate::i18n::tr("いまは使えません"),
                    "expired" => crate::i18n::tr("期限が切れています"),
                    "cooldown" => crate::i18n::tr("しばらく使えません"),
                    "alreadyUsed" => crate::i18n::tr("このリセットはすでに使用済みです"),
                    "networkError" => crate::i18n::tr("通信できませんでした。もう一度お試しください"),
                    "authFailed" => crate::i18n::tr("ログインが必要です。再ログインしてください"),
                    "rateLimited" => crate::i18n::tr("しばらくしてから、もう一度お試しください"),
                    "inProgress" => crate::i18n::tr("処理中です"),
                    "unsupported" => crate::i18n::tr("このアカウントでは使えません"),
                    "journalError" => crate::i18n::tr("記録できなかったので、使われていない可能性があります。使用量を確認してください"),
                    _ if !s(&f, "detail").is_empty() => crate::errmsg::short(s(&f, "detail")),
                    _ => crate::i18n::tr("使用できませんでした"),
                };
                st.set_credit_result(
                    crate::i18n::trf("使用量をリセットできませんでした: {}", &[&why]).into(),
                );
            }
        }
        "acct.poll" => {
            let list = v
                .get("accounts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let (new_one, ticks) = DATA.with(|d| {
                let mut d = d.borrow_mut();
                d.poll_ticks += 1;
                let new_one = list
                    .iter()
                    .any(|a| !d.ids_at_start.iter().any(|i| i == s(a, "id")));
                (new_one, d.poll_ticks)
            });
            if st.get_waiting() && new_one {
                stop_poll();
                DATA.with(|d| {
                    let mut d = d.borrow_mut();
                    d.accounts = list;
                    d.login_id = None;
                });
                st.set_waiting(false);
                st.set_code_open(false);
                st.set_add_step(0);
                note(app, &crate::i18n::tr("ログインしました"));
                render(app);
            } else if ticks > 100 {
                // Five minutes: stop waiting.
                cancel_login_now(app);
                login_note(
                    app,
                    &crate::i18n::tr("時間切れです。もう一度ログインしてください"),
                );
            }
        }
        "acct.login.start" => {
            start_poll();
            DATA.with(|d| {
                let mut d = d.borrow_mut();
                d.login_id = v.get("loginId").and_then(Value::as_str).map(str::to_string);
                d.auth_url = s(v, "authUrl").to_string();
            });
            let url = if s(v, "authUrl").is_empty() {
                s(v, "verificationUrl")
            } else {
                s(v, "authUrl")
            };
            if !st.get_no_browser() && !url.is_empty() {
                crate::settings_page::open_url(url);
            }
            if s(v, "authUrl").is_empty() {
                DATA.with(|d| d.borrow_mut().auth_url = url.to_string());
            }
            st.set_device_code(s(v, "userCode").into());
            st.set_waiting(true);
            let entry = v.get("codeEntry").and_then(Value::as_bool).unwrap_or(false);
            st.set_code_open(entry);
            login_note(
                app,
                &if entry {
                    crate::i18n::tr("ブラウザーでログインし、表示されたコードを貼り付けてください")
                } else {
                    String::new()
                },
            );
        }
        "acct.login.complete" => {
            login_note(app, &crate::i18n::tr("確認しました。完了を待っています…"))
        }
        "acct.update" => {
            DATA.with(|d| d.borrow_mut().replace_id = None);
            st.set_add_step(0);
            // The id follows the key: the account has a new one, so back to the provider's screen.
            st.set_account_id("".into());
            let unverified = v
                .get("verification")
                .and_then(|x| x.get("status"))
                .and_then(Value::as_str)
                == Some("unverified");
            note(
                app,
                &if unverified {
                    crate::i18n::tr("API キーを変更しました(検証できませんでした)")
                } else {
                    crate::i18n::tr("API キーを変更しました")
                },
            );
            refresh(false);
            crate::model_init::refresh_providers();
        }
        "acct.endpoint" => {
            let id = v
                .pointer("/provider/id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let key = DATA.with(|d| std::mem::take(&mut d.borrow_mut().endpoint_key));
            if key.is_empty() {
                endpoint_saved(app, &id);
            } else {
                rpc(
                    &format!("acct.endpoint.key:{id}"),
                    "inocode/accounts/addApiKey",
                    json!({ "provider": id, "apiKey": key }),
                );
            }
        }
        t if t.starts_with("acct.endpoint.key:") => {
            endpoint_saved(app, &t["acct.endpoint.key:".len()..]);
        }
        "acct.endpoint.remove" => {
            st.set_provider_id("".into());
            st.set_account_id("".into());
            note(app, &crate::i18n::tr("プロバイダーを削除しました"));
            refresh(false);
            rpc("acct.providers", "inocode/providers/list", json!({}));
            reload_endpoints();
            crate::model_init::refresh_providers();
        }
        "acct.mrefresh" => {
            let n = v
                .get("models")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            note(
                app,
                &crate::i18n::trf("モデルを再読み込みしました({} 件)", &[&n]),
            );
            load_models(app, &st.get_provider_id());
            crate::model_init::refresh_providers();
        }
        "acct.login.key" | "acct.addkey" => {
            DATA.with(|d| d.borrow_mut().pending_key = None);
            st.set_add_step(0);
            // The server could not check the key (no connection): it is kept, and says so.
            let unverified = v
                .get("verification")
                .and_then(|x| x.get("status"))
                .and_then(Value::as_str)
                == Some("unverified");
            note(
                app,
                &if unverified {
                    crate::i18n::tr("API キーを追加しました(検証できませんでした)")
                } else {
                    crate::i18n::tr("API キーを追加しました")
                },
            );
            refresh(false);
            crate::model_init::refresh_providers();
        }
        _ => {}
    }
}

/// `inocode/accounts/updated` and `loginCompleted`.
pub(crate) fn on_notify(app: &AppWindow, method: &str, params: &Value) {
    if method == "inocode/accounts/updated" || method == "inocode/accounts/loginCompleted" {
        crate::model_init::refresh_providers();
    }
    match method {
        "inocode/accounts/updated" => {
            if let Some(list) = params.get("accounts").and_then(Value::as_array) {
                DATA.with(|d| d.borrow_mut().accounts = list.clone());
                render(app);
            }
        }
        // The person cancelled it: the form is already back, or shows the next sign-in.
        "inocode/accounts/loginCompleted" if params["cancelled"] == true => {}
        "inocode/accounts/loginCompleted" => {
            let st = app.global::<AccountsState>();
            DATA.with(|d| d.borrow_mut().login_id = None);
            stop_poll();
            st.set_waiting(false);
            st.set_code_open(false);
            st.set_device_code("".into());
            if params
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                st.set_add_step(0);
                note(app, &crate::i18n::tr("ログインしました"));
                refresh(false);
            } else {
                let e = s(params, "error");
                if e.is_empty() {
                    login_note(app, &crate::i18n::tr("ログインできませんでした"));
                } else {
                    login_error(app, e);
                }
            }
        }
        _ => {}
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    POLL.with(|p| *p.borrow_mut() = None);
    DATA.with(|d| *d.borrow_mut() = Data::default());
    render(app);
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    #[test]
    fn an_endpoint_keeps_clear_of_the_sign_in_providers_names() {
        assert_eq!(endpoint_id("OpenAI"), "openai-api");
        assert_eq!(endpoint_id("Open Code X"), "open-code-x");
    }

    #[test]
    fn only_a_server_on_this_computer_goes_without_tls_and_key() {
        let taken = vec!["mine".to_string()];
        let ok = |name: &str, url: &str, key: &str| {
            endpoint_problem("", name, url, key, &taken).is_none()
        };
        assert!(ok("x", "http://localhost:10100/v1", ""));
        assert!(ok("x", "http://127.0.0.1:10100/v1", ""));
        assert!(ok("x", "http://[::1]:10100/v1", ""));
        assert!(ok("x", "https://api.example.com/v1", "k"));
        assert!(!ok("x", "https://api.example.com/v1", ""));
        assert!(!ok("x", "http://api.example.com/v1", "k"));
        assert!(!ok("x", "http://localhost.example.com/v1", "k"));
        assert!(!ok("Mine", "http://localhost:1/v1", ""));
        assert!(!ok("", "http://localhost:1/v1", ""));
        assert!(endpoint_problem("mine", "", "https://a.example/v1", "", &taken).is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_whose_sign_in_ran_out_is_not_shown_as_usable() {
        let shown = |state: &str, needs: bool| {
            let a = json!({"id": "deepai/default", "provider": "deepai", "kind": "deepai",
                           "state": state, "inUse": true, "needsReauth": needs});
            let card = card(&a, 0, "");
            (card.badge.to_string(), card.tone.to_string())
        };
        assert_eq!(
            shown("active", true),
            ("再サインインが必要です".into(), "warn".into())
        );
        assert_eq!(shown("active", false), ("使用中".into(), "ok".into()));
        assert_eq!(shown("disabled", true), ("停止中".into(), "off".into()));
    }
}
