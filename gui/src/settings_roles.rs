//! The roles section: the model each helper role of the server runs on (`roles` of
//! settings.json). The choices are only the models the providers' lists gave; when no list has
//! come, no model can be chosen.

use crate::settings_page::{row, rpc, set_rows};
use crate::state::{visible_models, State, STATE};
use crate::{AppWindow, SRow};
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// The server's roles: (key, label, what it does).
const ROLES: [(&str, &str, &str); 6] = [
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
    ("explore", crate::i18n::mark("調査"), crate::i18n::mark("explore の調査を担当します。")),
    ("check", crate::i18n::mark("目標の達成判定"), crate::i18n::mark("目標を達成したかを確認します。")),
    (
        "colleague",
        crate::i18n::mark("アドバイザー"),
        crate::i18n::mark("作業が停滞しているときに助言します。"),
    ),
    (
        REFUSED,
        crate::i18n::mark("フォールバックモデル"),
        crate::i18n::mark("モデルが安全上の理由で回答を拒否したときに、代わりに回答します。チャットごとにも選択できます。"),
    ),
];
const REFUSED: &str = "refused";
const DEFAULT: &str = crate::i18n::mark("会話のモデルと同じ");
pub(crate) const NOBODY: &str = crate::i18n::mark("使わない");

/// (server provider, model); the provider is empty for the conversation's own.
pub(crate) type Pair = (String, String);

thread_local! {
    /// The `roles` object the server gave last.
    static ROLES_NOW: RefCell<Value> = const { RefCell::new(Value::Null) };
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

/// The models of the providers' lists: the pair of each and its name.
pub(crate) fn listed(st: &State) -> Vec<(Pair, String)> {
    visible_models(st)
        .into_iter()
        .map(|m| {
            let name = if m.name.is_empty() { &m.id } else { &m.name };
            let provider = crate::client::server_provider(&m.provider);
            (
                (provider.clone(), m.id.clone()),
                format!("{name}（{}）", crate::client::gui_provider(&provider)),
            )
        })
        .collect()
}

/// The `{provider, model}` objects of `value` (one, or a list of them).
pub(crate) fn pairs(value: &Value) -> Vec<Pair> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let one = |v: &Value| (text(v, "provider"), text(v, "model"));
    match value {
        Value::Array(list) => list.iter().map(one).collect(),
        Value::Null => Vec::new(),
        v => vec![one(v)],
    }
}

/// The choices of a list to pick a model from, with their labels, and the place of `now` in it.
/// What was set earlier and is no single listed model is shown as it is, at the end.
pub(crate) fn choices(
    models: &[(Pair, String)],
    now: &[Pair],
) -> (Vec<Vec<Pair>>, Vec<String>, Option<usize>) {
    let is = |(p, m): &Pair, (provider, id): &Pair| {
        m == id && (provider.is_empty() || p.is_empty() || p == provider)
    };
    let mut values: Vec<Vec<Pair>> = models.iter().map(|(pair, _)| vec![pair.clone()]).collect();
    let mut labels: Vec<String> = models.iter().map(|(_, label)| label.clone()).collect();
    let mut place = match now {
        [one] => models.iter().position(|(pair, _)| is(pair, one)),
        _ => None,
    };
    if place.is_none() && !now.is_empty() {
        let names: Vec<String> = now
            .iter()
            .map(|one| match models.iter().find(|(pair, _)| is(pair, one)) {
                Some((_, label)) => label.clone(),
                None => crate::i18n::trf("{}（一覧にありません）", &[&one.1]),
            })
            .collect();
        place = Some(values.len());
        values.push(now.to_vec());
        labels.push(names.join(" → "));
    }
    (values, labels, place)
}

fn rows() -> Vec<SRow> {
    let models = STATE.with(|s| listed(&s.borrow()));
    let roles = ROLES_NOW.with(|r| r.borrow().clone());
    let mut rows = vec![row(
        "",
        &crate::i18n::tr("役割ごとのモデル"),
        "",
        "",
        6,
        false,
    )];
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
    for (key, label, desc) in ROLES {
        let default = crate::i18n::tr(if key == REFUSED { NOBODY } else { DEFAULT });
        let (_, labels, place) = choices(&models, &models_of(&roles, key));
        let shown = place.map_or(&default, |i| &labels[i]);
        let mut r = row(
            &format!("role:{key}"),
            &crate::i18n::tr(label),
            &crate::i18n::tr(desc),
            shown,
            10,
            place.is_none(),
        );
        r.opts = ModelRc::from(Rc::new(VecModel::from(vec![SharedString::from(default)])));
        rows.push(r);
    }
    rows
}

/// The models `roles` gives the role `key`; none for its default.
fn models_of(roles: &Value, key: &str) -> Vec<Pair> {
    let now = match key {
        REFUSED => roles.pointer("/refused/models"),
        _ => roles.get(key),
    };
    pairs(now.unwrap_or(&Value::Null))
}

/// The one listed model the role of the row `id` has now.
pub(crate) fn chosen(st: &State, id: &str) -> Option<(String, String)> {
    let key = id.strip_prefix("role:")?;
    let now = ROLES_NOW.with(|r| models_of(&r.borrow(), key));
    let (_, _, place) = choices(&listed(st), &now);
    let model = *visible_models(st).get(place?)?;
    Some((model.provider.clone(), model.id.clone()))
}

/// `pairs` as the server takes them.
pub(crate) fn models_value(pairs: &[Pair]) -> Value {
    pairs
        .iter()
        .map(|(provider, model)| match provider.as_str() {
            "" => json!({ "model": model }),
            _ => json!({ "provider": provider, "model": model }),
        })
        .collect()
}

/// The model of the role of the row `id` was chosen; `None` is its default.
pub(crate) fn choose(id: &str, model: Option<crate::model_field::Chosen>) {
    let Some(key) = id.strip_prefix("role:") else {
        return;
    };
    let picked = model.map(|m| (crate::client::server_provider(&m.provider), m.id));
    let models = models_value(picked.as_slice());
    let value = if key == REFUSED {
        // The number of refused turns after which a thread stays is kept.
        let stay_after = ROLES_NOW.with(|r| r.borrow().pointer("/refused/stay_after").cloned());
        match (&picked, &stay_after) {
            (None, None) => Value::Null,
            _ => json!({ "models": models, "stay_after": stay_after }),
        }
    } else {
        models.get(0).cloned().unwrap_or(Value::Null)
    };
    rpc(
        "spage.roles.write",
        "inocode/settings/set",
        json!({ "roles": { key: value } }),
    );
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    ROLES_NOW.with(|r| *r.borrow_mut() = Value::Null);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(provider: &str, model: &str) -> Pair {
        (provider.into(), model.into())
    }

    #[test]
    fn the_model_set_now_is_found_in_the_list_or_shown_as_it_is() {
        let models = vec![
            (pair("a", "m"), "M（a）".to_string()),
            (pair("b", "m"), "M（b）".to_string()),
        ];
        let place = |now: &[Pair]| {
            let (values, labels, place) = choices(&models, now);
            assert_eq!(values.len(), labels.len());
            place.map(|i| labels[i].clone())
        };
        assert_eq!(place(&[]), None);
        assert_eq!(place(&[pair("b", "m")]), Some("M（b）".into()));
        assert_eq!(place(&[pair("", "m")]), Some("M（a）".into()));
        assert_eq!(
            place(&[pair("a", "gone")]),
            Some("gone（一覧にありません）".into())
        );
        assert_eq!(
            place(&[pair("a", "m"), pair("b", "m")]),
            Some("M（a） → M（b）".into())
        );
    }

    #[test]
    fn models_are_read_and_written_as_the_server_has_them() {
        let list = json!([{ "provider": "a", "model": "m" }, { "model": "n" }]);
        assert_eq!(pairs(&list), [pair("a", "m"), pair("", "n")]);
        assert_eq!(models_value(&pairs(&list)), list);
        assert_eq!(pairs(&list[0]), [pair("a", "m")]);
        assert!(pairs(&Value::Null).is_empty());
    }
}
