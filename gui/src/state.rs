//! UI-side state that is not part of the Slint models, and helpers over it.

use crate::view::refresh_pickers;
use crate::*;

/// UI-side state that is not part of the Slint models.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) threads: Vec<ThreadInfo>,
    pub(crate) active: String,
    pub(crate) active_cwd: String,
    /// Current git branch of `active_cwd` (empty when not a repository).
    pub(crate) branch: String,
    pub(crate) busy: bool,
    pub(crate) models: Vec<ModelInfo>,
    pub(crate) models_loaded: bool,
    pub(crate) settings: Settings,
    /// Approvals that wait, with the thread each belongs to (a thread switch keeps them).
    pub(crate) pending: Vec<(String, Approval)>,
    /// What the server reported for the active thread.
    pub(crate) applied_model: String,
    pub(crate) applied_effort: String,
    pub(crate) applied_perm: Option<Perm>,
    /// configRequirements/read: allowed approval policies / sandbox modes.
    pub(crate) allowed_policies: Option<Vec<String>>,
    pub(crate) allowed_sandboxes: Option<Vec<String>>,
    /// Project folders offered by the project picker, in row order.
    pub(crate) project_cwds: Vec<String>,
    /// Folders of the server's projects (project/list, project/create), offered by the picker too.
    pub(crate) server_projects: Vec<String>,
    /// Models found only by probing newer client versions ("unverified").
    pub(crate) extra: Vec<ModelInfo>,
    pub(crate) prefs: Prefs,
    pub(crate) outcome: Option<Outcome>,
    pub(crate) discovery_running: bool,
    pub(crate) discovery_started: bool,
    /// Text of the model search box.
    pub(crate) model_filter: String,
    /// What the picker's left rail shows: a provider, [`FAVORITES`], or "" for the one it opens on.
    pub(crate) rail: String,
    /// The models found only by probing newer client versions are shown too (「もっと見る」).
    pub(crate) show_more: bool,
    /// The models marked with a star: (provider, id).
    pub(crate) favorites: Vec<(String, String)>,
    /// The models of each provider that has an account (model/list { modelProvider }).
    pub(crate) provider_models: std::collections::HashMap<String, Vec<ModelInfo>>,
    /// The provider the open thread runs with (a thread keeps it): None until known.
    pub(crate) thread_provider: Option<String>,
    /// What the picker knows of the models (benchmarks, prices), the attributions to show with
    /// it, and the use the list is ordered by (None: the catalog's order).
    pub(crate) enrich: std::collections::HashMap<(String, String), crate::models_enrich::Enrich>,
    pub(crate) enrich_credits: Vec<String>,
    pub(crate) use_filter: Option<String>,
    /// How many times plan mode was switched (each switch has its own row in the chat).
    pub(crate) plan_switches: u32,
    /// A thread was just opened: the model it reports is the one to show (and use).
    pub(crate) sync_model: bool,
    /// The open thread is an existing one: what it has recorded is the choice, even none.
    pub(crate) model_locked: bool,
    /// The model the config.toml names (`model`, `model_provider`), once read.
    pub(crate) config_model: Option<(String, Option<String>)>,
}

/// Order of the permission dropdown rows ("Managed" is appended when requirements restrict).
pub(crate) const PERM_ORDER: [Perm; 4] = [Perm::Ask, Perm::Guardian, Perm::Full, Perm::Server];

pub(crate) fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    let v: Vec<SharedString> = items.into_iter().map(SharedString::from).collect();
    ModelRc::from(Rc::new(VecModel::from(v)))
}

pub(crate) fn row(label: &str, desc: &str, selected: bool, disabled: bool) -> MenuRow {
    MenuRow {
        label: label.into(),
        desc: desc.into(),
        selected,
        disabled,
        locked: false,
        heading: false,
        expanded: false,
    }
}

pub(crate) fn rows(items: Vec<MenuRow>) -> ModelRc<MenuRow> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

/// Official reasoning labels (composer.mode.local.reasoning.*), Japanese.
pub(crate) fn effort_label(e: &str) -> String {
    match e {
        "none" => "なし",
        "minimal" => "最小",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "極高",
        "max" => "マックス",
        "ultra" => "ウルトラ",
        "persistent" => "パーシステント",
        other => other,
    }
    .to_string()
}

/// Models offered in the picker: the ones the server lists as visible (not hidden).
pub(crate) fn visible_models(st: &State) -> Vec<&ModelInfo> {
    let extra = st
        .extra
        .iter()
        .filter(|e| !st.models.iter().any(|m| m.id == e.id));
    let mut all: Vec<&ModelInfo> = Vec::new();
    // The lists asked per provider first, then what the server lists on its own (the default
    // provider's); a model is in once.
    let mut keys: Vec<&String> = st.provider_models.keys().collect();
    keys.sort();
    for k in keys {
        all.extend(st.provider_models[k].iter());
    }
    for m in st.models.iter().chain(extra) {
        if !all.iter().any(|x| x.id == m.id && x.provider == m.provider) {
            all.push(m);
        }
    }
    all.retain(|m| !m.hidden);
    all
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Normal,
    Fast,
    Daybreak,
}

/// The reasoning steps of a model: its own, else the standard three (a model that does not say which
/// it has can still be asked for one; nothing is hidden).
pub(crate) fn efforts_of(m: &ModelInfo) -> Vec<String> {
    // The bar is for the models that name their steps (the server says none only of a model that
    // does not reason in steps).
    m.efforts.clone()
}

/// A row of the model list: a model in one mode, or the 「もっと見る」 row (true: open).
pub(crate) enum Item<'a> {
    Model(&'a ModelInfo, Kind),
    More(bool),
}

/// The rail entry of the models marked with a star.
pub(crate) const FAVORITES: &str = "\u{2605}";

/// The model the picker shows as chosen. Only what was chosen, or what the thread recorded;
/// never a default of the server and never another model when that one is gone.
pub(crate) fn selected_model<'a>(
    st: &'a State,
    visible: &[&'a ModelInfo],
) -> Option<&'a ModelInfo> {
    let find = |id: &str, provider: Option<&str>| {
        visible
            .iter()
            .copied()
            .find(|m| m.id == id && provider.map(|p| m.provider == p).unwrap_or(true))
    };
    if let Some(id) = st.settings.model.as_deref() {
        return find(id, st.settings.model_provider.as_deref());
    }
    None
}

/// The providers of the rail, in the order of the list.
pub(crate) fn rail_providers(st: &State) -> Vec<String> {
    let mut providers: Vec<String> = Vec::new();
    for m in visible_models(st) {
        if !providers.contains(&m.provider) {
            providers.push(m.provider.clone());
        }
    }
    providers
}

pub(crate) fn is_favorite(st: &State, m: &ModelInfo) -> bool {
    st.favorites
        .iter()
        .any(|(p, id)| *p == m.provider && *id == m.id)
}

/// What the rail shows: the one chosen on it; else the starred models when one of them is on the
/// list, else the provider of the chosen model, else the first provider.
pub(crate) fn current_rail(st: &State) -> String {
    let providers = rail_providers(st);
    if st.rail == FAVORITES || providers.contains(&st.rail) {
        return st.rail.clone();
    }
    let visible = visible_models(st);
    if visible.iter().any(|m| is_favorite(st, m)) {
        return FAVORITES.to_string();
    }
    selected_model(st, &visible)
        .map(|m| m.provider.clone())
        .or_else(|| providers.first().cloned())
        .unwrap_or_default()
}

/// The picker's rows: the models of the provider (or the starred ones) the rail shows, or every
/// provider's that match the search. A model that offers Fast and/or Daybreak gets "{name} Fast" and
/// "{name} Daybreak" rows right under its own; each row picks one mode. The models found only by
/// probing newer client versions come after a 「もっと見る」 row. A chosen order sorts the rows, the
/// unknown last.
pub(crate) fn shown_models(st: &State) -> Vec<Item<'_>> {
    let q = st.model_filter.trim().to_lowercase();
    let searching = !q.is_empty();
    let rail = current_rail(st);
    let mut hits: Vec<&ModelInfo> = visible_models(st)
        .into_iter()
        .filter(|m| {
            if searching {
                m.name.to_lowercase().contains(&q) || m.id.to_lowercase().contains(&q)
            } else if rail == FAVORITES {
                is_favorite(st, m)
            } else {
                m.provider == rail
            }
        })
        .collect();
    if st.use_filter.is_some() {
        hits.sort_by(|a, b| {
            crate::models_enrich::order_key(st, a)
                .partial_cmp(&crate::models_enrich::order_key(st, b))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    let (main, more): (Vec<&ModelInfo>, Vec<&ModelInfo>) = if searching || rail == FAVORITES {
        (hits, Vec::new())
    } else {
        hits.into_iter().partition(|m| m.min_version.is_none())
    };
    fn push<'a>(rows: &mut Vec<Item<'a>>, m: &'a ModelInfo) {
        rows.push(Item::Model(m, Kind::Normal));
        if m.fast_tier().is_some() {
            rows.push(Item::Model(m, Kind::Fast));
        }
        if m.has_daybreak_variant() {
            rows.push(Item::Model(m, Kind::Daybreak));
        }
    }
    let mut rows = Vec::new();
    for m in main {
        push(&mut rows, m);
    }
    if !more.is_empty() {
        rows.push(Item::More(st.show_more));
        if st.show_more {
            for m in more {
                push(&mut rows, m);
            }
        }
    }
    rows
}

/// The model the next thread starts with when the user has not picked one in this run: what was
/// chosen last, then the config.toml's `model`; none when neither is on the list.
pub(crate) fn initial_model(st: &State) -> Option<(String, String)> {
    let visible = visible_models(st);
    let has = |id: &str, p: Option<&str>| {
        visible
            .iter()
            .find(|m| m.id == id && p.map(|p| m.provider == p).unwrap_or(true))
            .map(|m| (m.id.clone(), m.provider.clone()))
    };
    if let Some((id, p)) = crate::gui_prefs::load_last_model() {
        if let Some(found) = has(&id, Some(&p)) {
            return Some(found);
        }
    }
    let (id, p) = st.config_model.clone()?;
    has(&id, p.as_deref())
}

pub(crate) fn current_perm(st: &State) -> Perm {
    st.settings.perm.or(st.applied_perm).unwrap_or(Perm::Ask)
}

pub(crate) fn perm_allowed(st: &State, perm: Perm) -> bool {
    let ok = |list: &Option<Vec<String>>, v: &str| {
        list.as_ref()
            .map(|l| l.iter().any(|x| x == v))
            .unwrap_or(true)
    };
    match perm {
        Perm::Ask | Perm::Guardian => {
            ok(&st.allowed_policies, "on-request") && ok(&st.allowed_sandboxes, "workspace-write")
        }
        Perm::Full => {
            ok(&st.allowed_policies, "never") && ok(&st.allowed_sandboxes, "danger-full-access")
        }
        Perm::Server => true,
    }
}

thread_local! {
    pub(crate) static TAB_HOST: RefCell<Option<tabs::Host>> = const { RefCell::new(None) };
    pub(crate) static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Run `f` on the shared state, push the changed settings to the client, and redraw the pickers.
pub(crate) fn change(app: &AppWindow, h: &client::Handle, f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        f(&mut st);
        h.send(Command::SetSettings(Box::new(st.settings.clone())));
        refresh_pickers(app, &st);
    });
}
