//! The combos section of the settings: several providers' models chosen as one, and the models
//! of the same name that can be merged (docs/evidence/model-combos.md). ui/combos_page.slint.

use crate::client::{gui_provider, server_provider};
use crate::model_field::Chosen;
use crate::settings_page::{provider_name, rpc};
use crate::{AppWindow, ComboRow, ComboTarget, CombosState, SameModel};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// The provider under which the server lists combos.
pub(crate) const PROVIDER: &str = "combo";

/// The server's strategies: (key, label, what it does, whether weights count).
const STRATEGIES: [(&str, &str, &str, bool); 5] = [
    (
        "failover",
        crate::i18n::mark("上から順に"),
        crate::i18n::mark("一番上のモデルを使い、応答できないときは次のモデルに切り替えます。"),
        false,
    ),
    (
        "round-robin",
        crate::i18n::mark("順番に"),
        crate::i18n::mark("チャットごとに、重みに応じた割合で順番に使います。"),
        true,
    ),
    (
        "random",
        crate::i18n::mark("ランダム"),
        crate::i18n::mark("チャットごとに、重みに応じた確率で選びます。"),
        true,
    ),
    (
        "least-used",
        crate::i18n::mark("使用回数が少ない順"),
        crate::i18n::mark("直近7日間のリクエスト数が最も少ないモデルを使います。"),
        false,
    ),
    (
        "reset-window",
        crate::i18n::mark("リセットが近い順"),
        crate::i18n::mark("使用量のリセットが最も近いプロバイダーのモデルを使います。"),
        false,
    ),
];

#[derive(Default)]
struct Data {
    /// `combos` of the server's last answer.
    combos: Vec<Value>,
    /// The models of the same name the server found.
    same: Vec<Value>,
    /// The open combo as `combos/set` takes it; its name is "" while it is new.
    open: Option<Value>,
}

thread_local! {
    static DATA: RefCell<Data> = RefCell::new(Data::default());
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

/// What could not be compared, after what the others gave when that is nothing: the
/// providers that were read are not taken for unread ones too.
fn same_note(answer: &Value) -> String {
    let name = |id: &str| provider_name(&gui_provider(id));
    let unread: Vec<String> = list(&answer["errors"])
        .iter()
        .map(|e| name(text(e, "provider")))
        .collect();
    if unread.is_empty() {
        return String::new();
    }
    let checked: Vec<String> = list(&answer["checked"])
        .iter()
        .filter_map(Value::as_str)
        .map(name)
        .collect();
    let mut lines = Vec::new();
    if checked.len() > 1 && list(&answer["suggestions"]).is_empty() {
        lines.push(crate::i18n::trf(
            "新しくまとめられる同じ名前のモデルはありません: {}",
            &[&checked.join("・")],
        ));
    }
    lines.push(crate::i18n::trf(
        "モデルの一覧を取得できないため確認できませんでした: {}",
        &[&unread.join("・")],
    ));
    lines.join("\n")
}

/// Opens the section: the list of the combos.
pub(crate) fn open(app: &AppWindow) {
    DATA.with(|d| *d.borrow_mut() = Data::default());
    let g = app.global::<CombosState>();
    g.set_note("".into());
    g.set_same_note("".into());
    g.set_loading(true);
    g.set_same_loading(true);
    render(app);
    rpc("spage.combos.list", "inocode/combos/list", json!({}));
    rpc("spage.combos.same", "inocode/combos/suggest", json!({}));
}

/// The history stepped to the combo `name`; "" is the one being added.
pub(crate) fn show_at(app: &AppWindow, name: &str) {
    crate::settings_page::show_combos(app);
    enter(app, name);
}

fn enter(app: &AppWindow, name: &str) {
    DATA.with(|d| {
        d.borrow_mut().open = Some(json!({ "name": name, "strategy": "failover", "targets": [] }))
    });
    let g = app.global::<CombosState>();
    g.set_new_name("".into());
    g.set_confirm(false);
    g.set_note("".into());
    take_saved();
    render(app);
    crate::nav::dialog_visit(app, crate::nav::Entry::Combo(name.to_string()));
}

/// Gives the open combo what the server has of it.
fn take_saved() {
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        let Data { combos, open, .. } = &mut *d;
        if let Some(open) = open {
            if let Some(saved) = combos
                .iter()
                .find(|c| text(c, "name") == text(open, "name"))
            {
                *open = saved.clone();
            }
        }
    });
}

/// The line under a target: its provider, and why it is not used now.
fn target_sub(target: &Value) -> String {
    let provider = provider_name(&gui_provider(text(target, "provider")));
    let state = if target["error"]["code"] == "model_disabled" {
        crate::i18n::tr("無効")
    } else if let Some(message) = target["error"]["message"].as_str() {
        crate::errmsg::short(message)
    } else if target["rests_until_ms"].is_u64() {
        crate::i18n::tr("応答できなかったため休止中")
    } else {
        return provider;
    };
    format!("{provider} · {state}")
}

fn render(app: &AppWindow) {
    let g = app.global::<CombosState>();
    DATA.with(|d| {
        let d = d.borrow();
        g.set_combos(model(
            d.combos
                .iter()
                .map(|c| ComboRow {
                    name: text(c, "name").into(),
                    count: list(&c["targets"]).len() as i32,
                })
                .collect(),
        ));
        g.set_same(model(
            d.same
                .iter()
                .map(|s| SameModel {
                    name: text(s, "name").into(),
                    providers: list(&s["targets"])
                        .iter()
                        .map(|t| provider_name(&gui_provider(text(t, "provider"))))
                        .collect::<Vec<_>>()
                        .join("・")
                        .into(),
                })
                .collect(),
        ));
        g.set_detail(d.open.is_some());
        let Some(open) = &d.open else { return };
        let (_, label, note, weighted) = STRATEGIES
            .into_iter()
            .find(|s| s.0 == text(open, "strategy"))
            .unwrap_or(STRATEGIES[0]);
        g.set_is_new(text(open, "name").is_empty());
        g.set_name(text(open, "name").into());
        g.set_strategies(model(
            STRATEGIES
                .iter()
                .map(|s| SharedString::from(crate::i18n::tr(s.1)))
                .collect(),
        ));
        g.set_strategy(crate::i18n::tr(label).into());
        g.set_strategy_note(crate::i18n::tr(note).into());
        g.set_weighted(weighted);
        g.set_targets(model(
            list(&open["targets"])
                .iter()
                .map(|t| ComboTarget {
                    model: text(t, "model").into(),
                    sub: target_sub(t).into(),
                    weight: t["weight"].as_u64().unwrap_or(1).to_string().into(),
                })
                .collect(),
        ));
    });
}

/// `combo` as `combos/set` takes it, under `name`.
fn params(combo: &Value, name: &str) -> Value {
    let targets: Vec<Value> = list(&combo["targets"])
        .iter()
        .map(|t| {
            json!({
                "provider": t["provider"],
                "model": t["model"],
                "weight": t["weight"].as_u64().unwrap_or(1),
            })
        })
        .collect();
    json!({
        "name": name,
        "strategy": combo["strategy"].as_str().unwrap_or("failover"),
        "targets": targets,
    })
}

/// Changes the open combo; one the server has is saved at once.
fn change(app: &AppWindow, change: impl FnOnce(&mut Value)) {
    let saved = DATA.with(|d| {
        let mut d = d.borrow_mut();
        let open = d.open.as_mut()?;
        change(open);
        let name = text(open, "name").to_string();
        (!name.is_empty()).then(|| params(open, &name))
    });
    app.global::<CombosState>().set_note("".into());
    render(app);
    if let Some(params) = saved {
        rpc("spage.combos.set", "inocode/combos/set", params);
    }
}

fn change_targets(app: &AppWindow, edit: impl FnOnce(&mut Vec<Value>)) {
    change(app, |combo| {
        if let Some(targets) = combo["targets"].as_array_mut() {
            edit(targets);
        }
    });
}

/// A model was picked to be added to the open combo.
pub(crate) fn add(app: &AppWindow, picked: Chosen) {
    let g = app.global::<CombosState>();
    if picked.provider == PROVIDER {
        g.set_note(crate::i18n::tr("コンボの中に別のコンボは追加できません").into());
        return;
    }
    let provider = server_provider(&picked.provider);
    let there = DATA.with(|d| {
        d.borrow().open.as_ref().is_some_and(|open| {
            list(&open["targets"])
                .iter()
                .any(|t| text(t, "provider") == provider && text(t, "model") == picked.id)
        })
    });
    if there {
        g.set_note(crate::i18n::tr("このモデルは追加済みです").into());
        return;
    }
    change_targets(app, |targets| {
        targets.push(json!({ "provider": provider, "model": picked.id, "weight": 1 }))
    });
}

pub(crate) fn install(app: &AppWindow) {
    let g = app.global::<CombosState>();
    let weak = app.as_weak();
    g.on_open(move |name| {
        if let Some(app) = weak.upgrade() {
            enter(&app, &name);
        }
    });
    let weak = app.as_weak();
    g.on_begin(move || {
        if let Some(app) = weak.upgrade() {
            enter(&app, "");
        }
    });
    let weak = app.as_weak();
    g.on_merge(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let same = DATA.with(|d| d.borrow().same.get(index as usize).cloned());
        if let Some(same) = same {
            app.global::<CombosState>().set_note("".into());
            rpc(
                "spage.combos.merge",
                "inocode/combos/set",
                params(&same, text(&same, "name")),
            );
        }
    });
    let weak = app.as_weak();
    g.on_choose_strategy(move |index| {
        let (Some(app), Some(strategy)) = (weak.upgrade(), STRATEGIES.get(index as usize)) else {
            return;
        };
        change(&app, |combo| combo["strategy"] = json!(strategy.0));
    });
    let weak = app.as_weak();
    g.on_move(move |index, by| {
        let Some(app) = weak.upgrade() else { return };
        change_targets(&app, |targets| {
            let (from, to) = (index as usize, (index + by) as usize);
            if from < targets.len() && to < targets.len() {
                targets.swap(from, to);
            }
        });
    });
    let weak = app.as_weak();
    g.on_drop(move |index| {
        let Some(app) = weak.upgrade() else { return };
        change_targets(&app, |targets| {
            if (index as usize) < targets.len() {
                targets.remove(index as usize);
            }
        });
    });
    let weak = app.as_weak();
    g.on_set_weight(move |index, weight| {
        let Some(app) = weak.upgrade() else { return };
        match weight.trim().parse::<u32>() {
            Ok(weight) if (1..=100).contains(&weight) => change_targets(&app, |targets| {
                if let Some(target) = targets.get_mut(index as usize) {
                    target["weight"] = json!(weight);
                }
            }),
            _ => app
                .global::<CombosState>()
                .set_note(crate::i18n::tr("重みは1から100までの数字で入力してください").into()),
        }
    });
    let weak = app.as_weak();
    g.on_create(move || {
        let Some(app) = weak.upgrade() else { return };
        let g = app.global::<CombosState>();
        let name = g.get_new_name().trim().to_string();
        let taken = DATA.with(|d| d.borrow().combos.iter().any(|c| text(c, "name") == name));
        if taken {
            g.set_note(crate::i18n::tr("同じ名前のコンボがあります").into());
            return;
        }
        if let Some(open) = DATA.with(|d| d.borrow().open.clone()) {
            rpc(
                "spage.combos.create",
                "inocode/combos/set",
                params(&open, &name),
            );
        }
    });
    let weak = app.as_weak();
    g.on_remove(move || {
        let Some(app) = weak.upgrade() else { return };
        let name = app.global::<CombosState>().get_name().to_string();
        rpc(
            "spage.combos.remove",
            "inocode/combos/remove",
            json!({ "name": name }),
        );
    });
}

/// The answers of this section. False when `tag` is not one of its.
pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(what) = tag.strip_prefix("spage.combos.") else {
        return false;
    };
    let g = app.global::<CombosState>();
    match what {
        "list" => g.set_loading(false),
        "same" => g.set_same_loading(false),
        _ => {}
    }
    let answer = match result {
        Ok(answer) => answer,
        Err(error) => {
            g.set_note(crate::errmsg::short(error).into());
            if what == "set" {
                // The screen goes back to what the server has.
                take_saved();
                render(app);
            }
            return true;
        }
    };
    DATA.with(|d| {
        let mut d = d.borrow_mut();
        match what {
            "same" => {
                d.same = list(&answer["suggestions"]).to_vec();
                g.set_same_note(same_note(answer).into());
            }
            _ => d.combos = list(&answer["combos"]).to_vec(),
        }
    });
    match what {
        "create" => {
            let name = g.get_new_name().trim().to_string();
            enter(app, &name);
        }
        "remove" => {
            crate::settings_page::show_combos(app);
        }
        "merge" => rpc("spage.combos.same", "inocode/combos/suggest", json!({})),
        _ => {}
    }
    take_saved();
    render(app);
    if !matches!(what, "list" | "same") {
        crate::model_init::refresh_providers();
    }
    true
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    DATA.with(|d| *d.borrow_mut() = Data::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_that_cannot_be_read_does_not_hide_the_others() {
        let failed = json!([{"provider": "deepai", "error": {"code": "account_needs_reauth"}}]);
        let note = same_note(
            &json!({"suggestions": [], "checked": ["claude-oauth", "gpt-oauth"], "errors": failed}),
        );
        let lines: Vec<&str> = note.lines().collect();
        assert_eq!(lines.len(), 2, "{note}");
        assert!(
            lines[0].contains('・') && lines[1].contains("DeepAI"),
            "{note}"
        );

        // One provider alone has nothing to be compared with.
        let note =
            same_note(&json!({"suggestions": [], "checked": ["gpt-oauth"], "errors": failed}));
        assert_eq!(note.lines().count(), 1, "{note}");

        let found = json!({"name": "m", "targets": []});
        let note =
            same_note(&json!({"suggestions": [found], "checked": ["a", "b"], "errors": failed}));
        assert_eq!(note.lines().count(), 1, "{note}");
        assert_eq!(
            same_note(&json!({"suggestions": [], "checked": ["a"], "errors": []})),
            ""
        );
    }

    #[test]
    fn a_combo_is_sent_back_without_what_the_server_only_reports() {
        let listed = json!({"name": "a", "strategy": "random", "targets": [
            {"provider": "one", "model": "m", "weight": 3, "error": null, "rests_until_ms": 5},
        ]});
        assert_eq!(
            params(&listed, "b"),
            json!({"name": "b", "strategy": "random", "targets": [
                {"provider": "one", "model": "m", "weight": 3},
            ]})
        );
        let suggested = json!({"name": "m", "targets": [{"provider": "one", "model": "m"}]});
        assert_eq!(
            params(&suggested, "m"),
            json!({"name": "m", "strategy": "failover", "targets": [
                {"provider": "one", "model": "m", "weight": 1},
            ]})
        );
    }

    #[test]
    fn a_target_tells_why_it_is_not_used() {
        let sub = |extra: Value| {
            let mut target = json!({"provider": "deepai", "model": "m"});
            for (key, value) in extra.as_object().unwrap() {
                target[key] = value.clone();
            }
            target_sub(&target)
        };
        assert_eq!(
            sub(json!({"error": null, "rests_until_ms": null})),
            "DeepAI"
        );
        assert_eq!(
            sub(json!({"error": {"code": "model_disabled", "message": "x"}})),
            "DeepAI · 無効"
        );
        assert_eq!(
            sub(json!({"rests_until_ms": 5})),
            "DeepAI · 応答できなかったため休止中"
        );
    }
}
