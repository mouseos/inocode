//! The roles section: the model each helper role of the server runs on (`roles` of
//! settings.json). The choices are only the models the providers' lists gave; when no list has
//! come, no model can be chosen.

use crate::settings_page::{row, rpc, set_rows};
use crate::state::{visible_models, STATE};
use crate::{AppWindow, SRow};
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// The server's roles: (key, label, what it does).
const ROLES: [(&str, &str, &str); 5] = [
    (
        "review",
        crate::i18n::mark("承認の審査"),
        crate::i18n::mark("自動の承認モードで、ツールの呼び出しを審査します。"),
    ),
    (
        "compact",
        crate::i18n::mark("会話の圧縮"),
        crate::i18n::mark("会話を圧縮するときの要約を書きます。"),
    ),
    ("explore", crate::i18n::mark("調査"), crate::i18n::mark("explore の調べものに答えます。")),
    ("check", crate::i18n::mark("目標の達成判定"), crate::i18n::mark("目標を達成したかを確かめます。")),
    (
        "colleague",
        crate::i18n::mark("アドバイザー"),
        crate::i18n::mark("作業が止まって見えるときに助言します。"),
    ),
];
const DEFAULT: &str = crate::i18n::mark("会話のモデルと同じ");

/// A role and its choices: (server provider, model), `None` for the default.
type RoleChoices = (String, Vec<Option<(String, String)>>);

thread_local! {
    /// The `roles` object the server gave last.
    static ROLES_NOW: RefCell<Value> = const { RefCell::new(Value::Null) };
    /// The choices shown per role: (server provider, model), `None` for the default.
    static CHOICES: RefCell<Vec<RoleChoices>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn open() {
    rpc("spage.roles", "inocode/settings/get", json!({}));
}

/// The answer of `settings/get` or `settings/set`. False when `tag` is not this section's.
pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    if tag != "spage.roles" && tag != "spage.roles.write" {
        return false;
    }
    match result {
        Ok(v) => {
            ROLES_NOW.with(|r| *r.borrow_mut() = v.get("roles").cloned().unwrap_or(Value::Null));
            set_rows(app, rows());
        }
        Err(e) => set_rows(
            app,
            vec![row(
                "",
                &crate::i18n::tr("読み込めませんでした"),
                "",
                &crate::errmsg::short(e),
                0,
                false,
            )],
        ),
    }
    true
}

fn rows() -> Vec<SRow> {
    let models: Vec<(String, String, String)> = STATE.with(|s| {
        let st = s.borrow();
        visible_models(&st)
            .into_iter()
            .map(|m| {
                (
                    crate::client::server_provider(&m.provider),
                    m.id.clone(),
                    if m.name.is_empty() {
                        m.id.clone()
                    } else {
                        m.name.clone()
                    },
                )
            })
            .collect()
    });
    let roles = ROLES_NOW.with(|r| r.borrow().clone());
    let mut rows = vec![row("", &crate::i18n::tr("役割ごとのモデル"), "", "", 6, false)];
    if models.is_empty() {
        rows.push(row(
            "",
            &crate::i18n::tr("モデルの一覧を読み込めていません"),
            &crate::i18n::tr("プロバイダーにログインすると、そのモデルから選べます。"),
            "",
            0,
            false,
        ));
    }
    let mut choices = Vec::new();
    for (key, label, desc) in ROLES {
        let now = roles.get(key).filter(|v| !v.is_null());
        let now_pair = now.map(|v| {
            (
                v.get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                v.get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        });
        let mut values: Vec<Option<(String, String)>> = vec![None];
        let mut labels: Vec<SharedString> = vec![crate::i18n::tr(DEFAULT).into()];
        for (provider, id, name) in &models {
            values.push(Some((provider.clone(), id.clone())));
            labels.push(format!("{name}（{}）", crate::client::gui_provider(provider)).into());
        }
        // A model set earlier that no list has now is shown as it is, and cannot be chosen again.
        if let Some((provider, id)) = &now_pair {
            if !values
                .iter()
                .flatten()
                .any(|(p, m)| (p.is_empty() || p == provider) && m == id)
            {
                values.push(Some((provider.clone(), id.clone())));
                labels.push(crate::i18n::trf("{}（一覧にありません）", &[id]).into());
            }
        }
        let cur = match &now_pair {
            None => 0,
            Some((provider, id)) => values
                .iter()
                .position(|v| {
                    v.as_ref()
                        .is_some_and(|(p, m)| m == id && (provider.is_empty() || p == provider))
                })
                .unwrap_or(0),
        };
        let shown = labels.get(cur).map(|l| l.to_string()).unwrap_or_default();
        let mut r = row(&format!("role:{key}"), &crate::i18n::tr(label), &crate::i18n::tr(desc), &shown, 3, false);
        r.cur = cur as i32;
        r.opts = ModelRc::from(Rc::new(VecModel::from(labels)));
        rows.push(r);
        choices.push((key.to_string(), values));
    }
    CHOICES.with(|c| *c.borrow_mut() = choices);
    rows
}

/// A role's model was chosen. False when the row is not one of this section's.
pub(crate) fn choose(id: &str, index: usize) -> bool {
    let Some(key) = id.strip_prefix("role:") else {
        return false;
    };
    let picked = CHOICES.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.get(index).cloned())
    });
    let Some(picked) = picked else { return true };
    let value = match picked {
        None => Value::Null,
        Some((provider, model)) => json!({ "provider": provider, "model": model }),
    };
    rpc(
        "spage.roles.write",
        "inocode/settings/set",
        json!({ "roles": { key: value } }),
    );
    true
}
