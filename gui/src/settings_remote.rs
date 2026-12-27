//! The settings page of remote access: whether the server lets the person's other devices in, on
//! which port and with which password (docs/evidence/remote-access.md).

use crate::settings_page::{row, rpc, set_rows};
use crate::*;
use serde_json::{json, Value};

const REMOTE: &str = "remote:on";
const PORT: &str = "remote:port";
const PASSWORD: &str = "remote:password";
const RESTART: &str = "remote:restart";

#[derive(Default)]
struct Data {
    /// `settings/get`; Null until it answered.
    settings: Value,
    /// Turned on without a password: it is saved with the password.
    waiting: bool,
    error: String,
    /// This PC's name and address in its tailnet.
    own: Option<(String, String)>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
    static OWN_SERVER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this window started the server it works with.
pub(crate) fn own_server(own: bool) {
    OWN_SERVER.with(|o| o.set(own));
}

pub(crate) fn machine_changed() {
    D.with(|d| *d.borrow_mut() = Data::default());
    OWN_SERVER.with(|o| o.set(false));
}

/// Opens the page: asks the server, and on its own machine Tailscale too.
pub(crate) fn open(app: &AppWindow) {
    D.with(|d| *d.borrow_mut() = Data::default());
    read();
    #[cfg(target_os = "android")]
    if crate::hosts::on_this_phone() {
        let found = crate::platform::address().unwrap_or_default();
        if !found.is_empty() {
            D.with(|d| d.borrow_mut().own = Some((String::new(), found)));
        }
    }
    if crate::hosts::remote() {
        return;
    }
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let Some(own) = crate::hosts::tailscale().and_then(|s| crate::hosts::own_address(&s))
        else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = weak.upgrade() else { return };
            D.with(|d| d.borrow_mut().own = Some(own));
            if !D.with(|d| d.borrow().settings.is_null()) {
                show(&app);
            }
        });
    });
}

/// Reads the settings again: the server that answers may be a new one.
pub(crate) fn read() {
    rpc("spage.remote", "settings/get", json!({}));
}

fn show(app: &AppWindow) {
    if crate::settings_page::remote_shown(app) {
        set_rows(
            app,
            D.with(|d| rows(&d.borrow(), OWN_SERVER.with(|o| o.get()))),
        );
    }
}

fn rows(d: &Data, own_server: bool) -> Vec<SRow> {
    let server = &d.settings["server"];
    let on = server["remote"].as_bool() == Some(true);
    let port = server["remote_port"]
        .as_u64()
        .unwrap_or(u64::from(crate::hosts::DEFAULT_PORT));
    let set = server["remote_password_set"].as_bool() == Some(true);
    let mut rows = vec![
        row(
            REMOTE,
            &crate::i18n::tr("ほかのデバイスからの接続を許可"),
            &crate::i18n::tr("パスワードを知っている人は、このサーバーのすべての操作ができます。通信は暗号化されないため、Tailscale か自宅のネットワークで使用してください。"),
            "",
            1,
            on || d.waiting,
        ),
        row(PORT, &crate::i18n::tr("ポート"), "", &port.to_string(), 5, false),
        row(
            PASSWORD,
            &crate::i18n::tr("パスワード"),
            &if d.waiting {
                crate::i18n::tr("接続を許可するには、パスワードを設定してください。")
            } else {
                String::new()
            },
            &if set { crate::i18n::tr("保存済み") } else { crate::i18n::tr("未設定") },
            9,
            false,
        ),
    ];
    if let Some((name, address)) = &d.own {
        let title = match crate::hosts::on_this_phone() {
            true => crate::i18n::tr("このスマホの Tailscale アドレス"),
            false => crate::i18n::tr("この PC の Tailscale アドレス"),
        };
        rows.push(row(
            "",
            &title,
            name,
            &format!("{address}:{port}"),
            0,
            false,
        ));
    }
    let waits = d.settings["restart_for"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|name| name.starts_with("remote"));
    if waits {
        let title = crate::i18n::tr("変更はサーバーの再起動後に反映されます");
        rows.push(match own_server {
            true => row(RESTART, &title, "", &crate::i18n::tr("再起動"), 2, false),
            false => row("", &title, "", "", 0, false),
        });
    }
    if !d.error.is_empty() {
        rows.push(row(
            "",
            &crate::i18n::tr("保存できませんでした"),
            &d.error,
            "",
            0,
            false,
        ));
    }
    rows
}

fn save(server: Value) {
    rpc(
        "spage.remote.set",
        "settings/set",
        json!({ "server": server }),
    );
}

pub(crate) fn toggle(app: &AppWindow, id: &str, on: bool) -> bool {
    if id != REMOTE {
        return false;
    }
    let ask = D.with(|d| {
        let mut d = d.borrow_mut();
        d.waiting = on && d.settings["server"]["remote_password_set"].as_bool() != Some(true);
        d.waiting
    });
    match ask {
        true => show(app),
        false => save(json!({ "remote": on })),
    }
    true
}

pub(crate) fn text(app: &AppWindow, id: &str, text: &str) -> bool {
    match id {
        PORT => match text.trim() {
            "" => save(json!({ "remote_port": null })),
            t => match t.parse::<u16>() {
                Ok(port) if port > 0 => save(json!({ "remote_port": port })),
                _ => {
                    let e = crate::i18n::tr("ポートは 1〜65535 の数字で入力してください");
                    D.with(|d| d.borrow_mut().error = e);
                    show(app);
                }
            },
        },
        // An empty one is not a password: it would leave remote access on and closed.
        PASSWORD if text.is_empty() => {}
        PASSWORD => {
            let mut server = json!({ "remote_password": text });
            if D.with(|d| d.borrow().waiting) {
                server["remote"] = json!(true);
            }
            save(server);
        }
        _ => return false,
    }
    true
}

pub(crate) fn action(app: &AppWindow, id: &str) -> bool {
    if id != RESTART {
        return false;
    }
    crate::sidebar::ask_restart(app);
    true
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    match (tag, result) {
        ("spage.remote", Ok(v)) => {
            D.with(|d| d.borrow_mut().settings = v.clone());
            show(app);
        }
        ("spage.remote.set", Ok(_)) => {
            D.with(|d| {
                let mut d = d.borrow_mut();
                d.waiting = false;
                d.error.clear();
            });
            read();
        }
        ("spage.remote.set", Err(e)) => {
            D.with(|d| d.borrow_mut().error = crate::errmsg::short(e));
            show(app);
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_asks_for_a_password_first_and_offers_only_the_restart_it_can_do() {
        let ids = |d: &Data, own| -> Vec<(String, i32, bool)> {
            rows(d, own)
                .iter()
                .map(|r| (r.id.to_string(), r.kind, r.on))
                .collect()
        };
        let mut d = Data {
            settings: json!({ "server": { "remote_password_set": false }, "restart_for": ["sandbox"] }),
            ..Data::default()
        };
        assert_eq!(ids(&d, true)[0], (REMOTE.into(), 1, false));
        assert_eq!(rows(&d, true)[1].value, "8788");
        assert_eq!(ids(&d, true).len(), 3);
        d.waiting = true;
        assert_eq!(ids(&d, true)[0], (REMOTE.into(), 1, true));
        assert!(!rows(&d, true)[2].desc.is_empty());
        d.settings["restart_for"] = json!(["remote"]);
        assert_eq!(ids(&d, true)[3], (RESTART.into(), 2, false));
        assert_eq!(ids(&d, false)[3], (String::new(), 0, false));
    }
}
