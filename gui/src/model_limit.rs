//! The only models that work for the open chat (docs/evidence/thread-model-limit.md), chosen in a
//! dialog that the model picker opens. ui/model_limit.slint.

use crate::client::{gui_provider, server_provider};
use crate::i18n::{tr, trf};
use crate::settings_page::{provider_name, rpc};
use crate::state::{visible_models, STATE};
use crate::{AppWindow, LimitRow, ModelLimitState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// An allowed model of a provider, or all of the provider's without one; as the server names them.
type One = (String, Option<String>);

#[derive(Default)]
struct Data {
    /// `None`: every model works for the chat.
    allowed: Option<Vec<One>>,
    /// The provider and model the chat runs on.
    now: (String, String),
    /// The provider whose models are shown.
    inside: Option<String>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

/// The providers of the models' lists, each with its models (id, name).
type Listed = Vec<(String, Vec<(String, String)>)>;

fn listed() -> Listed {
    let mut all: Listed = Vec::new();
    STATE.with(|s| {
        for m in visible_models(&s.borrow()) {
            // A combo is not sent to: its models are.
            if m.provider == crate::combos_page::PROVIDER {
                continue;
            }
            let provider = server_provider(&m.provider);
            let name = if m.name.is_empty() { &m.id } else { &m.name };
            let model = (m.id.clone(), name.clone());
            match all.iter_mut().find(|(p, _)| *p == provider) {
                Some((_, models)) => models.push(model),
                None => all.push((provider, vec![model])),
            }
        }
    });
    all
}

fn allows(allowed: &[One], provider: &str, model: &str) -> bool {
    allowed
        .iter()
        .any(|(p, m)| p == provider && m.as_deref().is_none_or(|m| m == model))
}

/// `allowed` with all of `provider`'s models in it or none of them.
fn with_provider(allowed: &[One], provider: &str, on: bool) -> Vec<One> {
    let mut next: Vec<One> = allowed
        .iter()
        .filter(|(p, _)| p != provider)
        .cloned()
        .collect();
    if on {
        next.push((provider.into(), None));
    }
    next
}

/// `allowed` with `model` in it or not; `all` are the provider's models.
fn with_model(
    allowed: &[One],
    provider: &str,
    all: &[(String, String)],
    model: &str,
    on: bool,
) -> Vec<One> {
    let chosen: Vec<&(String, String)> = all
        .iter()
        .filter(|(id, _)| match id == model {
            true => on,
            false => allows(allowed, provider, id),
        })
        .collect();
    let mut next = with_provider(allowed, provider, chosen.len() == all.len());
    if chosen.len() < all.len() {
        next.extend(
            chosen
                .iter()
                .map(|(id, _)| (provider.to_string(), Some(id.clone()))),
        );
    }
    next
}

fn open_thread() -> Option<i64> {
    STATE.with(|s| s.borrow().active.parse().ok())
}

/// The settings of a thread, as the server gives them.
pub(crate) fn take(app: &AppWindow, v: &Value) {
    let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().to_string();
    D.with(|d| {
        let mut d = d.borrow_mut();
        d.allowed = v["allowed_models"].as_array().map(|all| {
            all.iter()
                .map(|one| {
                    (
                        text(one, "provider"),
                        one["model"].as_str().map(str::to_string),
                    )
                })
                .collect()
        });
        let now = match v["combo_target"].is_object() {
            true => &v["combo_target"],
            false => v,
        };
        d.now = (text(now, "provider"), text(now, "model"));
    });
    app.global::<ModelLimitState>().set_ready(true);
    render(app);
}

fn render(app: &AppWindow) {
    let g = app.global::<ModelLimitState>();
    let all = listed();
    D.with(|d| {
        let d = d.borrow();
        g.set_limited(d.allowed.is_some());
        let allowed = d.allowed.as_deref().unwrap_or(&[]);
        let (provider, model) = &d.now;
        g.set_note(
            match d.allowed.is_some() && !model.is_empty() && !allows(allowed, provider, model) {
                true => trf(
                    "現在のモデル {} はオフです。別のモデルを選択してください。",
                    &[model],
                ),
                false => String::new(),
            }
            .into(),
        );
        let inside = d
            .inside
            .as_ref()
            .and_then(|p| all.iter().find(|(id, _)| id == p));
        g.set_provider(match inside {
            Some((p, _)) => provider_name(&gui_provider(p)).into(),
            None => "".into(),
        });
        let rows: Vec<LimitRow> = match inside {
            Some((p, models)) => models
                .iter()
                .map(|(id, name)| LimitRow {
                    name: name.as_str().into(),
                    on: allows(allowed, p, id),
                    ..Default::default()
                })
                .collect(),
            None => providers(&all, allowed)
                .iter()
                .map(|p| {
                    let models = all
                        .iter()
                        .find(|(id, _)| id == p)
                        .map(|(_, m)| m.as_slice());
                    let models = models.unwrap_or(&[]);
                    let on = allowed.iter().any(|(id, _)| id == p);
                    let whole = allowed.iter().any(|(id, m)| id == p && m.is_none());
                    let count = models.iter().filter(|m| allows(allowed, p, &m.0)).count();
                    LimitRow {
                        name: provider_name(&gui_provider(p)).into(),
                        sub: match (on, whole) {
                            (false, _) => String::new(),
                            (_, true) => tr("すべてのモデル"),
                            _ => trf("{} / {} モデル", &[&count, &models.len()]),
                        }
                        .into(),
                        on,
                        more: models.len() > 1,
                    }
                })
                .collect(),
        };
        g.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
    });
}

/// The providers shown: those with a list, and those allowed whose list did not come.
fn providers(all: &Listed, allowed: &[One]) -> Vec<String> {
    let mut shown: Vec<String> = all.iter().map(|(p, _)| p.clone()).collect();
    for (p, _) in allowed {
        if !shown.contains(p) {
            shown.push(p.clone());
        }
    }
    shown
}

fn set(app: &AppWindow, allowed: Option<Vec<One>>) {
    let Some(thread) = open_thread() else { return };
    if allowed.as_ref().is_some_and(Vec::is_empty) {
        // The switch goes back.
        render(app);
        app.global::<ModelLimitState>()
            .set_note(tr("1 つ以上のモデルをオンにしてください").into());
        return;
    }
    let value = allowed.map(|all| {
        all.into_iter()
            .map(|(provider, model)| match model {
                Some(model) => json!({ "provider": provider, "model": model }),
                None => json!({ "provider": provider }),
            })
            .collect::<Vec<_>>()
    });
    rpc(
        "limit.models",
        "inocode/thread/settings",
        json!({ "thread_id": thread, "allowed_models": value }),
    );
}

pub(crate) fn install(app: &AppWindow) {
    let g = app.global::<ModelLimitState>();
    let weak = app.as_weak();
    g.on_opened(move || {
        let Some(app) = weak.upgrade() else { return };
        D.with(|d| d.borrow_mut().inside = None);
        render(&app);
    });
    let weak = app.as_weak();
    g.on_limit(move |on| {
        let Some(app) = weak.upgrade() else { return };
        let provider = D.with(|d| d.borrow().now.0.clone());
        let first = Some(provider)
            .filter(|p| !p.is_empty())
            .or_else(|| listed().first().map(|(p, _)| p.clone()));
        let allowed = on.then(|| first.into_iter().map(|p| (p, None)).collect());
        set(&app, allowed);
    });
    let weak = app.as_weak();
    g.on_toggle(move |index, on| {
        let Some(app) = weak.upgrade() else { return };
        let all = listed();
        let index = index.max(0) as usize;
        let next = D.with(|d| {
            let d = d.borrow();
            let allowed = d.allowed.as_deref()?;
            match &d.inside {
                Some(p) => {
                    let (_, models) = all.iter().find(|(id, _)| id == p)?;
                    let (model, _) = models.get(index)?;
                    Some(with_model(allowed, p, models, model, on))
                }
                None => {
                    let shown = providers(&all, allowed);
                    Some(with_provider(allowed, shown.get(index)?, on))
                }
            }
        });
        if next.is_some() {
            set(&app, next);
        }
    });
    let weak = app.as_weak();
    g.on_enter(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let all = listed();
        D.with(|d| {
            let mut d = d.borrow_mut();
            let shown = providers(&all, d.allowed.as_deref().unwrap_or(&[]));
            d.inside = shown.get(index.max(0) as usize).cloned();
        });
        render(&app);
    });
    let weak = app.as_weak();
    g.on_back(move || {
        let Some(app) = weak.upgrade() else { return };
        D.with(|d| d.borrow_mut().inside = None);
        render(&app);
    });
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag != "limit.models" {
        return;
    }
    match result {
        Ok(v) if v["thread_id"].as_i64() == open_thread() => take(app, v),
        Ok(_) => {}
        Err(e) => {
            render(app);
            let text = match e.contains("between its turns") {
                true => tr("回答の生成が終わってから変更してください"),
                false => crate::errmsg::short(e),
            };
            app.global::<ModelLimitState>().set_note(text.into());
        }
    }
}

/// Another chat or machine: what is known is of the one before.
pub(crate) fn forget(app: &AppWindow) {
    app.global::<ModelLimitState>().set_ready(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_model_less_names_the_others_and_all_of_them_are_the_provider() {
        let all: Vec<(String, String)> = ["a", "b", "c"]
            .map(|id| (id.to_string(), id.to_uppercase()))
            .to_vec();
        let one = |m: &str| ("p".to_string(), Some(m.to_string()));
        let whole = ("p".to_string(), None);
        let other = ("q".to_string(), None);
        let start = vec![whole.clone(), other.clone()];
        let less = with_model(&start, "p", &all, "b", false);
        assert_eq!(less, [other.clone(), one("a"), one("c")]);
        assert!(allows(&less, "p", "a") && !allows(&less, "p", "b") && allows(&less, "q", "x"));
        assert_eq!(
            with_model(&less, "p", &all, "b", true),
            [other.clone(), whole]
        );
        assert_eq!(with_provider(&less, "p", false), [other]);
    }
}
