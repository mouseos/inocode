//! Registration of the chat window's callbacks.

use crate::state::*;
use crate::view::*;
use crate::*;

pub(crate) fn register(app: &AppWindow, handle: &Rc<client::Handle>) {
    crate::sidebar::register(app, handle);
    crate::model_init::register(handle);
    crate::models_enrich::register(handle);
    let weak = app.as_weak();
    let h = handle.clone();
    app.on_submit(move |text| {
        let Some(app) = weak.upgrade() else { return };
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        // "/compact" and the like run a command instead of sending text.
        if crate::attach::try_slash(&app, &h, &text) {
            app.set_prompt("".into());
            crate::attach::clear_suggestions(&app);
            return;
        }
        if !app.global::<AppState>().get_busy() {
            crate::thread_stats::note_send();
        }
        // A message is never sent without a chosen model: the server's own default would be used.
        let missing = STATE.with(|s| {
            let st = s.borrow();
            let visible = visible_models(&st);
            selected_model(&st, &visible).is_none()
        });
        if missing {
            // Not silent: the text stays in the composer, and the chat says why nothing was sent.
            crate::view::messages_with(&app, |m| {
                crate::view::upsert_tool(
                    m,
                    "no-model",
                    &crate::i18n::tr("モデルを選んでください"),
                    None,
                )
            });
            app.invoke_scroll_bottom(true);
            return;
        }
        crate::attach::clear_suggestions(&app);
        // The replies that are ready go in front of the text, one line each.
        let text = crate::reply::compose(&app, text);
        // A message queued behind a running turn shows in the chat when it starts.
        if !app.global::<AppState>().get_busy() {
            let images = crate::attach::peek_images();
            let files = crate::attach::peek_files();
            messages_with(&app, |m| {
                push(m, "", "user", &text);
                // The files (references) too.
                if !files.is_empty() {
                    let n = m.row_count() - 1;
                    if let Some(mut row) = m.row_data(n) {
                        row.files = ModelRc::from(Rc::new(VecModel::from(
                            files
                                .into_iter()
                                .map(SharedString::from)
                                .collect::<Vec<_>>(),
                        )));
                        m.set_row_data(n, row);
                    }
                }
                // The pictures sent with it are shown in the message too.
                if !images.is_empty() {
                    let n = m.row_count() - 1;
                    if let Some(mut row) = m.row_data(n) {
                        row.images = ModelRc::from(Rc::new(VecModel::from(images)));
                        m.set_row_data(n, row);
                    }
                }
            });
        }
        // While a turn runs the message goes to the queue; otherwise it starts a turn.
        crate::prompts::submit(&app, &h, text);
        app.set_prompt("".into());
        app.invoke_scroll_bottom(true);
    });
    let h = handle.clone();
    app.global::<AppState>()
        .on_new_chat(move || h.send(Command::NewThread));
    let h = handle.clone();
    app.global::<AppState>()
        .on_open_thread(move |id| h.send(Command::OpenThread(id.to_string())));
    let h = handle.clone();
    app.global::<AppState>()
        .on_interrupt(move || h.send(Command::Interrupt));
    let h = handle.clone();
    app.global::<AppState>().on_decide(move |key, decision| {
        h.send(Command::Approve {
            key: key.to_string(),
            decision: Decision::parse(&decision),
        })
    });

    // ---- composer pickers (model, effort, speed, Daybreak, permissions, project)
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_pick_model(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let before = STATE.with(|s| s.borrow().settings.daybreak);
        // 「もっと見る」 shows or hides the models after it; nothing is chosen.
        let more = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let toggled = match shown_models(&st).get(i as usize) {
                Some(Item::More(open)) => Some(*open),
                _ => None,
            };
            if let Some(open) = toggled {
                st.show_more = !open;
                refresh_pickers(&app, &st);
            }
            toggled.is_some()
        });
        if more {
            return;
        }
        let mut switch_thread = false;
        change(&app, &h, |st| {
            let Some(m) = shown_models(st).get(i as usize).and_then(|it| match it {
                Item::Model(m) => Some((*m).clone()),
                Item::More(_) => None,
            }) else {
                return;
            };
            // A thread keeps its provider: the model of another one is for a new thread.
            if crate::model_init::provider_changed(st, &m.provider) {
                switch_thread = true;
            }
            st.settings.model = Some(m.id.clone());
            st.settings.model_provider = Some(m.provider.clone());
            crate::gui_prefs::save_last_model(&m.id, &m.provider);
            // The Fast and Daybreak switches stay on only for a model that offers them.
            st.settings.daybreak &= m.has_daybreak_variant();
            if m.fast_tier().is_none() && matches!(st.settings.service_tier, Some(Some(_))) {
                st.settings.service_tier = Some(None);
            }
            if !st
                .settings
                .effort
                .as_ref()
                .map(|e| m.efforts.contains(e))
                .unwrap_or(false)
            {
                st.settings.effort = Some(m.default_effort.clone()).filter(|e| !e.is_empty());
            }
        });
        let after = STATE.with(|s| s.borrow().settings.daybreak);
        if after != before {
            h.send(Command::SetDaybreak(after));
        }
        if switch_thread {
            // A thread keeps its provider; the conversation goes on in a fork of it that runs on the
            // chosen model (the history is the fork's own). An empty chat just starts a new thread.
            let (active, model, provider) = STATE.with(|s| {
                let st = s.borrow();
                (
                    st.active.clone(),
                    st.settings.model.clone(),
                    st.settings.model_provider.clone(),
                )
            });
            let has_chat = crate::view::messages_with(&app, |m| m.row_count()).unwrap_or(0) > 0;
            if has_chat && !active.is_empty() {
                let mut p = serde_json::json!({ "threadId": active });
                if let Some(m) = model {
                    p["model"] = serde_json::json!(m);
                }
                if let Some(pr) = provider {
                    p["modelProvider"] = serde_json::json!(pr);
                }
                h.send(Command::Rpc {
                    tag: "model.fork".into(),
                    method: "thread/fork".into(),
                    params: p,
                });
            } else {
                h.send(Command::NewThread);
            }
        }
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_pick_sort(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let Some(sort) = crate::models_enrich::SORTS.get(i.max(0) as usize) else {
            return;
        };
        crate::gui_prefs::save_model_sort(sort.0);
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.use_filter = sort.0.map(str::to_string);
            refresh_pickers(&app, &st);
        });
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_picker_opened(move || {
        let Some(app) = weak.upgrade() else { return };
        crate::refused_model::read(&app);
        // Each opening starts on the rail's own choice, with an empty search box.
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.rail.clear();
            st.show_more = false;
            st.model_filter.clear();
            refresh_pickers(&app, &st);
        });
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_pick_rail(move |i| {
        let Some(app) = weak.upgrade() else { return };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            let providers = rail_providers(&st);
            let rail = match i {
                0 => Some(FAVORITES.to_string()),
                n => providers.get(n as usize - 1).cloned(),
            };
            if let Some(r) = rail {
                st.rail = r;
                st.show_more = false;
                refresh_pickers(&app, &st);
            }
        });
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_toggle_favorite(move |i| {
        let Some(app) = weak.upgrade() else { return };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            // The rail stays where it is, even when the last starred model loses its star.
            let rail = current_rail(&st);
            let key = match shown_models(&st).get(i as usize) {
                Some(Item::Model(m)) => (m.provider.clone(), m.id.clone()),
                _ => return,
            };
            match st.favorites.iter().position(|f| *f == key) {
                Some(n) => {
                    st.favorites.remove(n);
                }
                None => st.favorites.push(key),
            }
            st.rail = rail;
            crate::gui_prefs::save_favorites(&st.favorites);
            refresh_pickers(&app, &st);
        });
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_search_model(move |q| {
        let Some(app) = weak.upgrade() else { return };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.model_filter = q.to_string();
            refresh_pickers(&app, &st);
        });
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_reset_model(move || {
        let Some(app) = weak.upgrade() else { return };
        // The model stays: only the effort and the speed go back to the model's own.
        change(&app, &h, |st| {
            st.settings.effort = None;
            st.settings.service_tier = None;
        });
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_pick_effort(move |i| {
        let Some(app) = weak.upgrade() else { return };
        change(&app, &h, |st| {
            let visible = visible_models(st);
            let efforts = selected_model(st, &visible)
                .map(efforts_of)
                .unwrap_or_default();
            if let Some(e) = efforts.get(i as usize) {
                st.settings.effort = Some(e.clone());
            }
        });
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_toggle_fast(move |on| {
        let Some(app) = weak.upgrade() else { return };
        change(&app, &h, |st| {
            let visible = visible_models(st);
            let tier = selected_model(st, &visible)
                .and_then(|m| m.fast_tier())
                .map(str::to_string);
            st.settings.service_tier = Some(tier.filter(|_| on));
        });
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_toggle_daybreak(move |on| {
        let Some(app) = weak.upgrade() else { return };
        change(&app, &h, |st| st.settings.daybreak = on);
        h.send(Command::SetDaybreak(on));
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_pick_perm(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let Some(perm) = PERM_ORDER.get(i as usize).copied() else {
            return;
        };
        if perm == Perm::Full {
            // Full access asks for confirmation first.
            app.global::<AppState>().set_full_confirm_open(true);
            return;
        }
        change(&app, &h, |st| st.settings.perm = Some(perm));
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_confirm_full(move || {
        let Some(app) = weak.upgrade() else { return };
        app.global::<AppState>().set_full_confirm_open(false);
        change(&app, &h, |st| st.settings.perm = Some(Perm::Full));
    });
    let weak = app.as_weak();
    app.global::<AppState>().on_cancel_full(move || {
        if let Some(app) = weak.upgrade() {
            app.global::<AppState>().set_full_confirm_open(false);
        }
    });
    let weak = app.as_weak();
    let h = handle.clone();
    app.global::<AppState>().on_pick_project(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let cwd = STATE.with(|s| s.borrow().project_cwds.get(i as usize).cloned());
        if let Some(cwd) = cwd {
            change(&app, &h, |st| st.settings.cwd = Some(cwd.clone()));
            h.send(Command::NewThreadIn(cwd));
        }
    });

    let weak = app.as_weak();
    app.global::<AppState>().on_toggle_discovery(move || {
        let Some(app) = weak.upgrade() else { return };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.prefs.enabled = !st.prefs.enabled;
            let _ = discovery::save_prefs(&st.prefs);
        });
        start_discovery(&app, false);
    });
    for up in [true, false] {
        let weak = app.as_weak();
        let handler = move || {
            let Some(app) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                let h = st.prefs.headroom;
                st.prefs.headroom = if up {
                    (h + 1).min(discovery::MAX_HEADROOM)
                } else {
                    h.saturating_sub(1)
                };
                let _ = discovery::save_prefs(&st.prefs);
            });
            start_discovery(&app, false);
        };
        if up {
            app.global::<AppState>().on_headroom_up(handler);
        } else {
            app.global::<AppState>().on_headroom_down(handler);
        }
    }
    let weak = app.as_weak();
    app.global::<AppState>().on_run_discovery(move || {
        if let Some(app) = weak.upgrade() {
            start_discovery(&app, true);
        }
    });

    let h = handle.clone();
    app.global::<AppState>()
        .on_login(move || h.send(Command::Login));
    let h = handle.clone();
    app.global::<AppState>()
        .on_new_chat_in(move |cwd| h.send(Command::NewThreadIn(cwd.to_string())));
    let h = handle.clone();
    app.global::<AppState>()
        .on_switch_transport(move || h.send(Command::SwitchTransport));
    crate::projects::register(handle);
    crate::compare::register(app);
    crate::cards::register(app, handle);
    crate::coding::register(app, handle);
    crate::plugin_waiting::register(app, handle);
    crate::signin_watch::register(app, handle);
    crate::chat_md::register(app);
    crate::git_panel::register(app, handle);
    crate::reply::register(app, handle);
}
