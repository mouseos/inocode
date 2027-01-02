//! The fields that choose one model with the chat's model picker: the translation's, the roles',
//! a new member's, a combo's, a schedule's, the one that draws from an imported conversation and the one that
//! answers a message again. One picker is open at a time, so they share its contents. ui/model_field.slint.

use crate::state::{current_rail, shown_models, visible_models, Item, State, FAVORITES, STATE};
use crate::{AppWindow, ModelFieldState};
use slint::ComponentHandle;
use std::cell::RefCell;

/// A model as the lists of the GUI name it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Chosen {
    pub provider: String,
    pub id: String,
    pub name: String,
}

thread_local! {
    /// The field opened last.
    static FIELD: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The provider and id of the model `field` has now.
fn chosen(st: &State, field: &str) -> Option<(String, String)> {
    match field {
        "translate" => crate::about_page::chosen(),
        "import" => crate::import_page::chosen(),
        "member" => crate::mock_data::chosen(),
        "schedule" => crate::schedule_page::chosen(),
        _ => crate::settings_roles::chosen(st, field),
    }
}

pub(crate) fn install(app: &AppWindow) {
    let g = app.global::<ModelFieldState>();
    let weak = app.as_weak();
    g.on_opened(move |field| {
        let Some(app) = weak.upgrade() else { return };
        FIELD.with(|f| *f.borrow_mut() = Some(field.to_string()));
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.show_more = false;
            st.model_filter.clear();
            st.rail.clear();
            // Without starred models the list starts on the chosen model's provider.
            if current_rail(&st) != FAVORITES {
                if let Some((provider, _)) = chosen(&st, &field) {
                    st.rail = provider;
                }
            }
            crate::view::refresh_pickers(&app, &st);
        });
    });
    let weak = app.as_weak();
    g.on_pick(move |field, index| {
        let Some(app) = weak.upgrade() else { return };
        let picked = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if index < 0 {
                return Some(None);
            }
            if let Item::Model(m) = shown_models(&st).get(index as usize)? {
                return Some(Some(Chosen {
                    provider: m.provider.clone(),
                    id: m.id.clone(),
                    name: if m.name.is_empty() { &m.id } else { &m.name }.clone(),
                }));
            }
            st.show_more = !st.show_more;
            refresh(&app, &st);
            None
        });
        let Some(picked) = picked else { return };
        match (field.as_str(), picked) {
            ("translate", Some(model)) => crate::about_page::choose(&app, model),
            ("import", Some(model)) => crate::import_page::choose(&app, model),
            ("member", Some(model)) => crate::mock_data::choose(&app, model),
            ("schedule", model) => crate::schedule_page::choose_model(&app, model),
            ("combo", Some(model)) => crate::combos_page::add(&app, model),
            ("retry", Some(model)) => crate::chat_actions::retry(&app, &model),
            ("translate" | "import" | "member" | "combo" | "retry", None) => {}
            (role, model) => crate::settings_roles::choose(role, model),
        }
    });
}

/// Rebuilds the picker of the field opened last from the same list as the chat's.
pub(crate) fn refresh(app: &AppWindow, st: &State) {
    let Some(field) = FIELD.with(|f| f.borrow().clone()) else {
        return;
    };
    let now = chosen(st, &field);
    let visible = visible_models(st);
    let model = visible.iter().copied().find(|m| {
        now.as_ref()
            .is_some_and(|(p, id)| m.provider == *p && m.id == *id)
    });
    app.global::<ModelFieldState>()
        .set_picker(crate::view::picker_state(st, model));
}
