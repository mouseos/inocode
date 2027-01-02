//! Rebuilding what the UI shows (pickers, project list, discovery dialog).

use crate::state::*;
use crate::*;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// The model picker's contents with `sel` as the chosen model.
pub(crate) fn picker_state(st: &State, sel: Option<&ModelInfo>) -> IntelligenceState {
    // Reasoning effort
    let efforts: Vec<String> = sel.map(efforts_of).unwrap_or_default();
    let eff = st
        .settings
        .effort
        .clone()
        .filter(|e| efforts.contains(e))
        .or_else(|| Some(st.applied_effort.clone()).filter(|e| efforts.contains(e)))
        .or_else(|| {
            sel.map(|m| {
                if m.default_effort.is_empty() {
                    "medium".to_string()
                } else {
                    m.default_effort.clone()
                }
            })
        });
    let ei = eff
        .as_ref()
        .and_then(|e| efforts.iter().position(|x| x == e));
    let eff_text = ei.map(|i| effort_label(&efforts[i])).unwrap_or_default();

    // The Fast switch asks for the model's one faster tier.
    let tier_sel: Option<String> = match &st.settings.service_tier {
        Some(t) => t.clone(),
        None => sel.and_then(|m| m.default_service_tier.clone()),
    };
    let fast_tier = sel.and_then(|m| m.fast_tier());
    let searching = !st.model_filter.trim().is_empty();
    let rail = current_rail(st);
    let providers = rail_providers(st);
    let mut selected_row = -1;
    let model_rows: Vec<ModelRow> = shown_models(st)
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let m = match item {
                Item::More(open) => {
                    return ModelRow {
                        label: if *open {
                            crate::i18n::tr("表示を減らす")
                        } else {
                            crate::i18n::tr("もっと見る")
                        }
                        .into(),
                        more: true,
                        expanded: *open,
                        ..Default::default()
                    };
                }
                Item::Model(m) => *m,
            };
            let on = sel
                .map(|s| s.id == m.id && s.provider == m.provider)
                .unwrap_or(false);
            if on {
                selected_row = i as i32;
            }
            let (mark, tint) = provider_mark(&providers, &m.provider);
            let enrich = st.enrich.get(&(m.provider.clone(), m.id.clone()));
            ModelRow {
                label: m.name.clone().into(),
                mark: mark.into(),
                tint,
                logo: provider_logo(&m.provider).into(),
                price: crate::models_enrich::price_label(enrich).into(),
                rank: crate::models_enrich::rank_label(st, m).into(),
                // The list is narrow: the badge's name before its colon ("CVP" of "CVP: Defense Access");
                // a model ChatGPT offers a Daybreak program for is marked so.
                badge: match enrich
                    .and_then(|e| e.badge.split(':').next())
                    .map(str::trim)
                {
                    Some(name) if !name.is_empty() => name,
                    _ if m.daybreak() => "Daybreak",
                    _ => "",
                }
                .into(),
                selected: on,
                favorite: is_favorite(st, m),
                more: false,
                expanded: false,
            }
        })
        .collect();
    let badge_column = model_rows.iter().any(|r| !r.badge.is_empty());
    let rail_items: Vec<RailItem> = std::iter::once(RailItem {
        mark: FAVORITES.into(),
        name: crate::i18n::tr("お気に入り").into(),
        favorites: true,
        selected: rail == FAVORITES,
        ..Default::default()
    })
    .chain(providers.iter().map(|p| {
        let (mark, tint) = provider_mark(&providers, p);
        RailItem {
            mark: mark.into(),
            name: crate::settings_page::provider_name(p).into(),
            tint,
            logo: provider_logo(p).into(),
            favorites: false,
            selected: *p == rail,
        }
    }))
    .collect();
    let rail_index = rail_items.iter().position(|r| r.selected).unwrap_or(0) as i32;
    let default_effort = sel.map(|m| m.default_effort.clone()).unwrap_or_default();
    let effort_rows: Vec<EffortRow> = efforts
        .iter()
        .enumerate()
        .map(|(i, e)| EffortRow {
            label: effort_label(e).into(),
            selected: Some(i) == ei,
            is_default: *e == default_effort,
        })
        .collect();
    let trigger = match sel {
        Some(m) if eff_text.is_empty() => m.name.clone(),
        Some(m) => format!("{} {}", m.name, eff_text),
        None if st.models_loaded => crate::i18n::tr("モデルを選んでください"),
        None => crate::i18n::tr("モデルを選択"),
    };
    IntelligenceState {
        trigger: trigger.into(),
        efforts: ModelRc::from(Rc::new(VecModel::from(effort_rows))),
        effort_index: ei.map(|i| i as i32).unwrap_or(-1),
        effort_enabled: !efforts.is_empty(),
        effort_label: eff_text.clone().into(),
        model_name: sel.map(|m| m.name.clone()).unwrap_or_default().into(),
        models: ModelRc::from(Rc::new(VecModel::from(model_rows))),
        selected_row,
        loading: !st.models_loaded,
        rail: ModelRc::from(Rc::new(VecModel::from(rail_items))),
        rail_index,
        searching,
        sorts: strings(
            crate::models_enrich::SORTS
                .iter()
                .map(|s| crate::i18n::tr(s.1)),
        ),
        sort_index: crate::models_enrich::sort_index(st.use_filter.as_deref()) as i32,
        empty_text: if !searching && rail == FAVORITES {
            crate::i18n::tr("お気に入りはまだありません")
        } else {
            crate::i18n::tr("モデルが見つかりません")
        }
        .into(),
        // The ranks come with the attribution their sources ask for.
        credit: st.enrich_credits.join(" / ").into(),
        ultra_warning: eff.as_deref() == Some("ultra"),
        can_reset: st.settings.effort.is_some() || st.settings.service_tier.is_some(),
        fast_shown: fast_tier.is_some(),
        fast_on: fast_tier.is_some() && tier_sel.as_deref() == fast_tier,
        fast_note: match sel.map(|m| m.provider.as_str()) {
            Some("claude") => {
                crate::i18n::tr("サブスクの枠ではなく、利用クレジットから請求されます")
            }
            _ => crate::i18n::tr("利用枠の消費が増えます"),
        }
        .into(),
        daybreak_shown: sel.is_some_and(|m| m.has_daybreak_variant()),
        daybreak_on: st.settings.daybreak && sel.is_some_and(|m| m.has_daybreak_variant()),
        badge: sel
            .and_then(|m| st.enrich.get(&(m.provider.clone(), m.id.clone())))
            .map(|e| e.badge.clone())
            .unwrap_or_default()
            .into(),
        badge_column,
        missing: st.models_loaded && sel.is_none(),
    }
}

/// Rebuild what the model, permission and project pickers show.
pub(crate) fn refresh_pickers(app: &AppWindow, st: &State) {
    let visible = visible_models(st);
    let sel = selected_model(st, &visible);

    app.global::<AppState>()
        .set_intelligence(picker_state(st, sel));
    crate::model_field::refresh(app, st);

    // Permissions
    let cur = current_perm(st);
    let managed = st.allowed_policies.is_some() || st.allowed_sandboxes.is_some();
    let disabled_desc = crate::i18n::tr("requirements.toml により無効になっています");
    let limited = |perm: Perm, label: &str, desc: &str| {
        let ok = perm_allowed(st, perm);
        row(
            label,
            if ok { desc } else { disabled_desc.as_str() },
            cur == perm,
            !ok,
        )
    };
    let mut perm_rows = vec![
        limited(
            Perm::Ask,
            &crate::i18n::tr("承認を求める"),
            &crate::i18n::tr(
                "外部ファイルの編集やインターネットの利用について、常に確認を求めます",
            ),
        ),
        limited(
            Perm::Guardian,
            &crate::i18n::tr("代わりに承認"),
            &crate::i18n::tr("安全でない可能性があると検出された操作についてのみ確認を求めます"),
        ),
        limited(
            Perm::Full,
            &crate::i18n::tr("フルアクセス"),
            &crate::i18n::tr(
                "インターネットとコンピューター上のすべてのファイルに無制限でアクセスします",
            ),
        ),
        row(
            &crate::i18n::tr("カスタム（config.toml）"),
            &crate::i18n::tr("config.toml で定義された権限を使用します"),
            cur == Perm::Server,
            false,
        ),
    ];
    if managed {
        perm_rows.push(row(
            &crate::i18n::tr("管理対象"),
            &crate::i18n::tr("Enterprise ポリシーで管理されています"),
            false,
            true,
        ));
    }
    let (trigger, danger) = match cur {
        Perm::Ask => (crate::i18n::tr("承認を依頼"), false),
        Perm::Guardian => (crate::i18n::tr("代わりに承認"), false),
        Perm::Full => (crate::i18n::tr("フルアクセス"), true),
        Perm::Server => (crate::i18n::tr("カスタム"), false),
    };
    app.global::<AppState>().set_perm(PermState {
        trigger: trigger.into(),
        danger,
        rows: rows(perm_rows),
    });

    // Projects: folders of the known threads.
    let cwds = project_folders(st);
    let chosen = st
        .settings
        .cwd
        .clone()
        .unwrap_or_else(|| st.active_cwd.clone());
    let base = |p: &str| {
        Some(crate::hosts::folder_name(p))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| p.to_string())
    };
    let project_rows: Vec<MenuRow> = cwds
        .iter()
        .map(|c| row(&base(c), c, *c == chosen, false))
        .collect();
    app.global::<AppState>().set_project(ProjectState {
        location: crate::hosts::current()
            .map_or_else(|| crate::i18n::tr("ローカルで作業"), |h| h.name)
            .into(),
        project: if chosen.is_empty() {
            crate::i18n::tr("プロジェクトを選択").into()
        } else if st.branch.is_empty() || chosen != st.active_cwd {
            base(&chosen).into()
        } else {
            format!("{} · {}", base(&chosen), st.branch).into()
        },
        projects: rows(project_rows),
    });
    // (kept in State by the caller through project_cwds)
}

/// The logo of a provider (gui/assets/providers, from T3 Code's ProviderInstanceIcon): Claude's for
/// the Claude sign-in, Anthropic's for the Anthropic API, OpenAI's for OpenAI and the gpt providers;
/// "" for the others, which show their mark.
fn provider_logo(id: &str) -> &'static str {
    match id {
        "claude" => "claude",
        "anthropic" => "anthropic",
        _ if id == "openai" || id.starts_with("gpt") => "openai",
        _ => "",
    }
}

/// The mark of a provider without a logo: the first letter of its name on a colour of its own by
/// its place on the rail.
fn provider_mark(providers: &[String], id: &str) -> (String, slint::Color) {
    const TINTS: [(u8, u8, u8); 6] = [
        (0x4d, 0x8f, 0xf5),
        (0xd9, 0x77, 0x57),
        (0x3f, 0xa7, 0x6b),
        (0x9b, 0x6b, 0xd6),
        (0xc9, 0x8a, 0x1b),
        (0x2a, 0xa3, 0xb3),
    ];
    let name = crate::settings_page::provider_name(id);
    let mark = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default();
    let n = providers.iter().position(|p| p == id).unwrap_or(0) % TINTS.len();
    let (r, g, b) = TINTS[n];
    (mark, slint::Color::from_rgb_u8(r, g, b))
}

/// The folders the project picker offers: those of the known threads, then the server's projects.
fn project_folders(st: &State) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    st.threads
        .iter()
        .map(|t| &t.cwd)
        .chain(st.server_projects.iter())
        .filter(|c| !c.is_empty() && seen.insert(c.as_str()))
        .cloned()
        .collect()
}

pub(crate) fn sync_project_cwds(st: &mut State) {
    st.project_cwds = project_folders(st);
}

pub(crate) fn messages_with<R>(
    app: &AppWindow,
    f: impl FnOnce(&VecModel<Message>) -> R,
) -> Option<R> {
    let model = app.global::<AppState>().get_messages();
    let vec = model.as_any().downcast_ref::<VecModel<Message>>()?;
    Some(f(vec))
}

pub(crate) fn push(model: &VecModel<Message>, id: &str, role: &str, text: &str) {
    let mut m = Message {
        id: id.into(),
        role: role.into(),
        text: text.into(),
        detail: "".into(),
        ..Default::default()
    };
    crate::reply::decorate(&mut m);
    model.push(m);
}

pub(crate) fn rebuild_projects(app: &AppWindow, state: &State) {
    let (flat, filter) = crate::sidebar::mode();
    // A new session is not on the server's list until its first message: it is shown at once anyway
    // (under its folder), so that it can be found, renamed, archived or deleted.
    let new_session = (!state.active.is_empty()
        && !state.threads.iter().any(|t| t.id == state.active)
        && filter == 0)
        .then(|| ThreadInfo {
            id: state.active.clone(),
            title: app.global::<AppState>().get_session_title().to_string(),
            cwd: state.active_cwd.clone(),
            pinned: false,
            unread: false,
            revision: String::new(),
            status: 0,
            parent: String::new(),
        });
    let threads = || state.threads.iter().chain(&new_session);
    let chat = |t: &ThreadInfo, depth: i32| {
        let selected = t.id == state.active;
        // Needs you, then working, then error, then unread.
        let status = if selected && state.busy {
            1
        } else if t.status != 0 {
            t.status
        } else if t.unread && !selected {
            2
        } else {
            0
        };
        ChatItem {
            id: t.id.as_str().into(),
            title: t.title.as_str().into(),
            status,
            selected,
            depth,
        }
    };
    let shown: Vec<&ThreadInfo> = threads()
        .filter(|t| match filter {
            1 => t.unread,
            2 => t.status == 4,
            _ => true,
        })
        .collect();
    // A child session follows its parent (indented) when the parent is in the same list.
    let ordered = |items: &[&ThreadInfo]| -> Vec<ChatItem> {
        let ids: HashSet<&str> = items.iter().map(|t| t.id.as_str()).collect();
        let mut children: HashMap<&str, Vec<&ThreadInfo>> = HashMap::new();
        for c in items {
            children.entry(c.parent.as_str()).or_default().push(c);
        }
        let mut out = Vec::new();
        for t in items
            .iter()
            .filter(|t| t.parent.is_empty() || !ids.contains(t.parent.as_str()))
        {
            out.push(chat(t, 0));
            for c in children.get(t.id.as_str()).into_iter().flatten() {
                out.push(chat(c, 1));
            }
        }
        out
    };
    let model = |chats: Vec<ChatItem>| ModelRc::from(Rc::new(VecModel::from(chats)));
    let mut projects: Vec<ProjectItem> = Vec::new();
    // Pinned sessions first, in their own group (not while viewing the archive).
    let pinned: Vec<&ThreadInfo> = shown
        .iter()
        .copied()
        .filter(|t| t.pinned && filter != 3)
        .collect();
    if !pinned.is_empty() {
        projects.push(ProjectItem {
            name: crate::i18n::tr("ピン留め").into(),
            cwd: "".into(),
            chats: model(ordered(&pinned)),
            pinned: true,
            current: false,
        });
    }
    let rest: Vec<&ThreadInfo> = shown
        .iter()
        .copied()
        .filter(|t| !(t.pinned && filter != 3))
        .collect();
    if flat {
        if !rest.is_empty() {
            projects.push(ProjectItem {
                name: crate::i18n::tr("セッション").into(),
                cwd: "".into(),
                chats: model(ordered(&rest)),
                pinned: true,
                current: false,
            });
        }
    } else {
        // One group per folder; a folder is keyed by its full path (two folders can share a name).
        let mut groups: Vec<(&str, Vec<&ThreadInfo>)> = Vec::new();
        let mut group_of: HashMap<&str, usize> = HashMap::new();
        for t in rest {
            match group_of.entry(t.cwd.as_str()) {
                Entry::Occupied(g) => groups[*g.get()].1.push(t),
                Entry::Vacant(g) => {
                    g.insert(groups.len());
                    groups.push((t.cwd.as_str(), vec![t]));
                }
            }
        }
        for (cwd, items) in groups {
            let base = Some(crate::hosts::folder_name(cwd))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| crate::i18n::tr("(フォルダーなし)"));
            // Same name, different folder: show the parent folder too.
            let dup = projects.iter().any(|p| p.name.as_str() == base)
                || threads().any(|o| {
                    o.cwd != cwd
                        && crate::hosts::folder_name(&o.cwd) == crate::hosts::folder_name(cwd)
                });
            let name = if dup && !cwd.is_empty() {
                let parent = crate::hosts::parent_of(cwd)
                    .map(|p| crate::hosts::folder_name(&p))
                    .unwrap_or_default();
                if parent.is_empty() {
                    base
                } else {
                    format!("{base} — {parent}")
                }
            } else {
                base
            };
            // The folder of the session that is open is marked.
            let current = !cwd.is_empty() && cwd == state.active_cwd;
            projects.push(ProjectItem {
                name: name.into(),
                cwd: cwd.into(),
                chats: model(ordered(&items)),
                pinned: false,
                current,
            });
        }
    }
    app.global::<AppState>()
        .set_projects(ModelRc::from(Rc::new(VecModel::from(projects))));
}

/// Settings dialog contents for the model discovery.
pub(crate) fn refresh_discovery(app: &AppWindow, st: &State) {
    // The discovery asks the official Codex's app-server; inocode-server does not need it.
    let base = if client::legacy() {
        client::base_client_version().unwrap_or_default()
    } else {
        String::new()
    };
    let limit = discovery::limit_version(&base, st.prefs.headroom);
    let (last, summary) = match &st.outcome {
        Some(o) => (discovery::format_time(o.at), o.summary()),
        None => (String::new(), String::new()),
    };
    app.global::<AppState>().set_discovery(DiscoveryState {
        base: base.into(),
        limit: limit.into(),
        headroom: st.prefs.headroom as i32,
        last: last.into(),
        summary: summary.into(),
        enabled: st.prefs.enabled,
        running: st.discovery_running,
    });
}

/// Run (or reuse the 24-hour cache of) the version discovery.
pub(crate) fn start_discovery(app: &AppWindow, force: bool) {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if st.discovery_running || !client::legacy() {
            return;
        }
        if !st.prefs.enabled {
            st.extra.clear();
            refresh_pickers(app, &st);
            refresh_discovery(app, &st);
            return;
        }
        let Some(base) = client::base_client_version() else {
            refresh_discovery(app, &st);
            return;
        };
        let Ok(program) = client::find_inocode(&std::env::var("INOCODE_BIN").unwrap_or_default())
        else {
            refresh_discovery(app, &st);
            return;
        };
        if !force {
            let cached = st.outcome.clone().or_else(discovery::load_cache);
            if let Some(o) = cached.filter(|o| discovery::is_fresh(o, &base, st.prefs.headroom)) {
                st.extra = o.extra_models();
                st.outcome = Some(o);
                refresh_pickers(app, &st);
                refresh_discovery(app, &st);
                return;
            }
        }
        st.discovery_running = true;
        refresh_discovery(app, &st);
        let weak = app.as_weak();
        discovery::start(
            program.to_string_lossy().to_string(),
            base,
            st.prefs.headroom,
            move |res| {
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = weak.upgrade() else { return };
                    STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        st.discovery_running = false;
                        if let Ok(o) = res {
                            st.extra = o.extra_models();
                            st.outcome = Some(o);
                        }
                        refresh_pickers(&app, &st);
                        refresh_discovery(&app, &st);
                    });
                });
            },
        );
    });
}

/// At most this many trailing characters of a tool body are shown.
const DETAIL_MAX: usize = 12000;

pub(crate) fn clip_detail(text: &str) -> String {
    let n = text.chars().count();
    if n <= DETAIL_MAX {
        return text.to_string();
    }
    let tail: String = text.chars().skip(n - DETAIL_MAX).collect();
    crate::i18n::trf("…（先頭 {} 文字を省略）\n{}", &[&(n - DETAIL_MAX), &tail])
}

/// Insert or update a tool row by id (keeps its place when it already exists).
pub(crate) fn upsert_tool(model: &VecModel<Message>, id: &str, text: &str, detail: Option<&str>) {
    if crate::cards::absorbed(id) {
        return;
    }
    // The row is one line high: a text of several lines is put on one.
    let one = client::one_line(text);
    let text = one.as_str();
    for i in 0..model.row_count() {
        if let Some(mut row) = model.row_data(i) {
            if row.role == "tool" && row.id == id {
                row.text = text.into();
                row.running = client::is_running(text);
                if let Some(d) = detail {
                    row.detail = clip_detail(d).into();
                    row.diff = diff_model(d);
                    // The text of a plan is Markdown.
                    if text == "プラン" {
                        row.blocks = crate::chat_md::blocks_of(d);
                    }
                }
                model.set_row_data(i, row);
                return;
            }
        }
    }
    model.push(Message {
        id: id.into(),
        role: "tool".into(),
        gone: id.starts_with(client::GONE),
        text: text.into(),
        running: client::is_running(text),
        detail: detail.map(clip_detail).unwrap_or_default().into(),
        diff: detail.map(diff_model).unwrap_or_default(),
        blocks: if text == "プラン" {
            detail.map(crate::chat_md::blocks_of).unwrap_or_default()
        } else {
            Default::default()
        },
        ..Default::default()
    });
}

/// The rows of a body that is a diff (none for any other body).
fn diff_model(detail: &str) -> ModelRc<DiffRow> {
    if crate::diff_rows::is_diff(detail) {
        ModelRc::from(Rc::new(VecModel::from(crate::diff_rows::rows(detail))))
    } else {
        ModelRc::default()
    }
}

/// Whether the chat has a tool row with this id.
pub(crate) fn has_tool(model: &VecModel<Message>, id: &str) -> bool {
    (0..model.row_count()).any(|i| {
        model
            .row_data(i)
            .map(|r| r.role == "tool" && r.id == id)
            .unwrap_or(false)
    })
}

/// Current git branch of a folder, or "" when it is not a repository (or git is missing).
pub(crate) fn git_branch(cwd: &str) -> String {
    // A folder of another machine: git_panel.rs asks that machine.
    if cwd.is_empty() || crate::hosts::remote() {
        return String::new();
    }
    let mut cmd = std::process::Command::new("git");
    cmd.args(["-C", cwd, "rev-parse", "--abbrev-ref", "HEAD"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    match cmd.output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}
