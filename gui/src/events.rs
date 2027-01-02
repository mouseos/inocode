//! Client events -> UI.

use crate::state::*;
use crate::view::*;
use crate::*;

/// The window works with another machine now: nothing of the one before stays on the screen or is
/// used, except the text in the composer. The settings of the next chat start again from what that
/// machine was last used with.
pub(crate) fn machine_changed(app: &AppWindow) {
    crate::stream::reset();
    crate::chat_md::reset();
    let s = app.global::<AppState>();
    s.set_messages(ModelRc::from(Rc::new(VecModel::<Message>::default())));
    s.set_busy(false);
    s.set_session_title(crate::i18n::tr("新しいセッション").into());
    s.set_cwd_text("".into());
    s.set_context_percent(0);
    s.set_usage_text("".into());
    s.set_rate_text("".into());
    s.set_account_label("".into());
    s.set_full_confirm_open(false);
    app.global::<SidebarState>().set_account_initial("".into());
    STATE.with(|state| {
        let mut st = state.borrow_mut();
        let old = std::mem::take(&mut *st);
        *st = State {
            prefs: old.prefs,
            outcome: old.outcome,
            discovery_running: old.discovery_running,
            discovery_started: old.discovery_started,
            favorites: old.favorites,
            use_filter: old.use_filter,
            settings: Settings {
                cwd: crate::gui_prefs::load_last_cwd(),
                ..Settings::default()
            },
            ..State::default()
        };
        sync_project_cwds(&mut st);
        refresh_pickers(app, &st);
        rebuild_projects(app, &st);
        crate::coding::render_approvals(app, &st);
    });
    crate::model_init::machine_changed();
    crate::models_enrich::machine_changed();
    crate::refused_model::machine_changed(app);
    crate::metrics::reset(app);
    crate::nav::machine_changed(app);
    crate::sidebar::machine_changed(app);
    crate::prompts::machine_changed(app);
    crate::attach::machine_changed(app);
    crate::panel_data::machine_changed(app);
    crate::coding::machine_changed(app);
    crate::signin_watch::machine_changed(app);
    crate::plugin_waiting::machine_changed(app);
    crate::connector_icons::machine_changed();
    crate::cards::machine_changed();
    crate::debate_live::machine_changed();
    crate::reply::machine_changed(app);
    crate::chat_actions::machine_changed();
    crate::import_page::machine_changed(app);
    crate::accounts_page::machine_changed(app);
    crate::combos_page::machine_changed();
    crate::settings_page::machine_changed(app);
    crate::tabs::machine_changed(app);
    app.global::<PaletteState>().set_query("".into());
    crate::palette::show_recents(app);
}

pub(crate) fn apply(app: &AppWindow, state: &RefCell<State>, event: Event) {
    match event {
        Event::Status(text, level) => {
            app.global::<AppState>().set_disconnected(
                level == Level::Error && text.starts_with(&crate::i18n::tr("未接続")),
            );
            app.global::<AppState>().set_status(text.into());
            app.global::<AppState>().set_status_level(match level {
                Level::Info => 0,
                Level::Ok => 1,
                Level::Warn => 2,
                Level::Error => 3,
            });
        }
        Event::Transport(name) => {
            app.global::<AppState>().set_transport(name.into());
            // A new connection: requests of the old one are gone with it.
            let mut st = state.borrow_mut();
            st.pending.clear();
            crate::coding::render_approvals(app, &st);
        }
        Event::HostChanged => {}
        Event::HostRefused(message) => crate::hosts::refused(app, &message),
        Event::OwnServer(own) => crate::settings_page::own_server(app, own),
        Event::NeedFolder => crate::hosts::pick_folder(app),
        Event::Unsent { text, items, why } => crate::prompts::on_unsent(app, &text, items, &why),
        Event::Models(list) => {
            let mut st = state.borrow_mut();
            st.settings.programs = list.clone();
            st.models = list;
            st.models_loaded = true;
            crate::settings_page::boot();
            refresh_pickers(app, &st);
            // Discovery runs once the main app-server has its own list.
            let first = !st.discovery_started;
            st.discovery_started = true;
            drop(st);
            crate::model_init::on_models(app);
            if first {
                start_discovery(app, false);
            }
        }
        Event::Requirements {
            policies,
            sandboxes,
        } => {
            let mut st = state.borrow_mut();
            st.allowed_policies = policies;
            st.allowed_sandboxes = sandboxes;
            refresh_pickers(app, &st);
        }
        Event::Daybreak(on) => {
            let mut st = state.borrow_mut();
            st.settings.daybreak = on;
            refresh_pickers(app, &st);
        }
        Event::Applied {
            model,
            provider,
            effort,
            approval,
            sandbox,
            reviewer,
            cwd,
            modes,
        } => {
            let mut st = state.borrow_mut();
            st.applied_model = model;
            st.applied_effort = effort;
            // A thread that was just opened uses the model recorded on it; when that model is not
            // on the list nothing is chosen (no other model is put in its place).
            if st.sync_model && !st.applied_model.is_empty() {
                st.sync_model = false;
                let found = visible_models(&st)
                    .iter()
                    .find(|m| {
                        m.id == st.applied_model && (provider.is_empty() || m.provider == provider)
                    })
                    .map(|m| (m.id.clone(), m.provider.clone()));
                st.thread_provider = found.as_ref().map(|f| f.1.clone());
                match found {
                    Some((id, provider)) => {
                        st.settings.model = Some(id);
                        st.settings.model_provider = Some(provider);
                        if let Some((fast, daybreak)) = modes {
                            let visible = visible_models(&st);
                            let tier = selected_model(&st, &visible)
                                .and_then(|m| m.fast_tier())
                                .map(str::to_string);
                            st.settings.service_tier = tier.filter(|_| fast).map(Some);
                            st.settings.daybreak = daybreak;
                        }
                    }
                    None => {
                        st.settings.model = None;
                        st.settings.model_provider = None;
                    }
                }
                crate::model_init::push(&st);
            }
            if !approval.is_empty() {
                st.applied_perm = Some(Perm::from_server(&approval, &sandbox, &reviewer));
            }
            crate::coding::on_applied(app, &mut st, &sandbox, &cwd);
            // The branch of a folder of another machine stays until that machine answers.
            if !crate::hosts::remote() || st.active_cwd != cwd {
                st.branch = git_branch(&cwd);
                crate::git_panel::set_branch(app, &st.branch);
            }
            st.active_cwd = cwd.clone();
            crate::panel_data::on_thread_active(app, &st.active, &cwd);
            app.global::<AppState>().set_cwd_text(cwd.into());
            refresh_pickers(app, &st);
            // The folder of the open session is marked in the sidebar.
            rebuild_projects(app, &st);
            drop(st);
            crate::git_panel::far_branch(app);
        }
        Event::Account { logged_in, label } => {
            app.global::<AppState>().set_logged_in(logged_in);
            // The avatar shows the first letter of the label (never the e-mail address).
            let initial: String = label
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            app.global::<SidebarState>()
                .set_account_initial(initial.into());
            app.global::<AppState>().set_account_label(label.into());
            if !logged_in {
                app.global::<AppState>()
                    .set_status(crate::i18n::tr("未ログイン").into());
                app.global::<AppState>().set_status_level(2);
            }
        }
        Event::Usage { percent, text } => {
            app.global::<AppState>().set_context_percent(percent);
            app.global::<AppState>().set_usage_text(text.into());
        }
        Event::RateLimits(text) => app.global::<AppState>().set_rate_text(text.into()),
        // The sidebar owns the list request (sort, filter, paging), so a list the client reloaded
        // on its own only triggers a refresh with the sidebar's own parameters.
        Event::Threads(_) => {
            crate::plugin_waiting::refresh();
            crate::signin_watch::refresh();
            crate::sidebar::refresh();
            crate::projects::request_list();
        }
        Event::ThreadActive { id, title } => {
            let (active_id, active_title) = (id.clone(), title.clone());
            crate::sidebar::on_thread_active(&id);
            crate::metrics::reset(app);
            crate::nav::visit(app, crate::nav::Entry::Thread(id.clone()));
            let mut st = state.borrow_mut();
            st.active = id;
            // A thread with a title is an existing one: it brings its own model. A new one has
            // the server's default recorded, which is not a choice.
            st.sync_model = !title.is_empty();
            st.model_locked = !title.is_empty();
            // A thread of ours was started with the chosen provider; an old one is told by its model.
            if title.is_empty() {
                st.thread_provider = st.settings.model_provider.clone();
            }
            st.busy = false;
            app.global::<AppState>().set_busy(false);
            // Each thread has its own approvals: show the ones of this thread.
            crate::coding::render_approvals(app, &st);
            app.global::<AppState>()
                .set_session_title(if title.is_empty() {
                    crate::i18n::tr("新しいセッション").into()
                } else {
                    SharedString::from(title)
                });
            rebuild_projects(app, &st);
            drop(st);
            // The checklist panel shows the working checklist of this thread.
            crate::tabs::kb::render_plan(app);
            crate::import_page::on_thread_active(app, &active_id, &active_title);
        }
        Event::ThreadTitle(title) => {
            let mut st = state.borrow_mut();
            st.sync_model = !title.is_empty();
            st.model_locked = !title.is_empty();
            app.global::<AppState>()
                .set_session_title(match title.is_empty() {
                    true => crate::i18n::tr("新しいセッション").into(),
                    false => title.into(),
                });
            rebuild_projects(app, &st);
        }
        Event::History(list) => {
            crate::stream::reset();
            let rows: Vec<Message> = list
                .into_iter()
                .map(
                    |Msg {
                         id,
                         role,
                         text,
                         detail,
                         turn_id,
                         item_index,
                         stats,
                     }| {
                        let blocks = if role == "assistant" {
                            crate::chat_md::blocks_of(&text)
                        } else {
                            Default::default()
                        };
                        let mut m = Message {
                            gone: id.starts_with(client::GONE),
                            id: id.into(),
                            role: role.into(),
                            text: text.into(),
                            detail: clip_detail(&detail).into(),
                            blocks,
                            turn_id: turn_id.into(),
                            item_index,
                            stats: stats.into(),
                            ..Default::default()
                        };
                        crate::reply::decorate(&mut m);
                        m
                    },
                )
                .collect();
            crate::chat_md::reset();
            app.global::<MessageActions>().set_selecting(-1);
            app.global::<AppState>()
                .set_messages(ModelRc::from(Rc::new(VecModel::from(rows))));
            app.invoke_scroll_bottom(true);
            crate::reply::number_all(app);
            crate::thread_stats::refresh(app);
            crate::connector_icons::apply(app);
        }
        Event::AnswerTakenBack => {
            crate::stream::flush(app);
            crate::chat_md::reset();
            crate::chat_actions::answer_taken_back(app);
        }
        Event::AnswerStats(label) => {
            crate::stream::flush(app);
            messages_with(app, |model| {
                let last = (0..model.row_count())
                    .rev()
                    .find(|&i| model.row_data(i).is_some_and(|m| m.role == "assistant"));
                if let Some(i) = last {
                    if let Some(mut m) = model.row_data(i) {
                        m.stats = label.as_str().into();
                        model.set_row_data(i, m);
                    }
                }
            });
        }
        Event::AssistantStart => {
            // The answer before is final now; a new one starts.
            crate::stream::flush(app);
            crate::chat_md::sync_last(app, true);
            crate::chat_md::reset();
            messages_with(app, |m| push(m, "", "assistant", ""));
        }
        Event::TokenTotals {
            total,
            last_total,
            last_output,
            last_ms,
        } => crate::metrics::totals(app, total, last_total, last_output, last_ms),
        Event::TokenSplit {
            input,
            cached,
            output,
            total,
        } => crate::thread_stats::usage(app, input, cached, output, total),
        Event::Delta(delta) => {
            crate::metrics::chunk(app, &delta);
            // Written to the screen at a fixed interval (src/stream.rs): one layout per tick, not
            // one per piece.
            crate::stream::delta(&delta);
            crate::stream::start(app);
        }
        Event::Tool { id, text, detail } => {
            crate::stream::flush(app);
            crate::chat_md::sync_last(app, true);
            // A finished item brings its whole body; an empty one keeps what streamed in. The single
            // changes of a turn that has its diff row are not shown again.
            messages_with(app, |model| {
                if text.starts_with(&crate::i18n::tr("ファイル変更"))
                    && has_tool(model, "turn-diff")
                {
                    return;
                }
                upsert_tool(
                    model,
                    &id,
                    &text,
                    if detail.is_empty() {
                        None
                    } else {
                        Some(&detail)
                    },
                );
            });
            crate::connector_icons::apply(app);
            app.invoke_scroll_bottom(true);
        }
        Event::ToolDelta { id, delta } => {
            crate::metrics::chunk(app, &delta);
            crate::stream::tool_delta(&id, &delta);
            crate::stream::start(app);
        }
        Event::Note { id, text, detail } => {
            crate::stream::flush(app);
            messages_with(app, |model| {
                // The edits of the turn are one row: the rows of the single changes go.
                if id == "turn-diff" {
                    for i in (0..model.row_count()).rev() {
                        if model
                            .row_data(i)
                            .map(|r| {
                                r.role == "tool"
                                    && r.text.starts_with(&crate::i18n::tr("ファイル変更"))
                            })
                            .unwrap_or(false)
                        {
                            model.remove(i);
                        }
                    }
                }
                upsert_tool(model, &id, &text, Some(&detail));
            });
            app.invoke_scroll_bottom(true);
        }
        Event::TurnStarted => {
            crate::metrics::turn_started(app);
            crate::prompts::clear_banner(app);
            let mut st = state.borrow_mut();
            st.busy = true;
            app.global::<AppState>().set_busy(true);
            rebuild_projects(app, &st);
        }
        Event::TurnDone { interrupted } => {
            crate::stream::flush(app);
            crate::chat_md::sync_last(app, true);
            crate::reply::after_turn(app);
            crate::metrics::turn_done(app);
            let mut st = state.borrow_mut();
            st.busy = false;
            app.global::<AppState>().set_busy(false);
            rebuild_projects(app, &st);
            crate::panel_data::refresh_terminals(&st.active);
            crate::prompts::on_turn_done(&st.active, interrupted);
            if !interrupted {
                crate::os_notify::notify(
                    "InoCode",
                    &crate::i18n::trf(
                        "{} が完了しました",
                        &[&app.global::<AppState>().get_session_title()],
                    ),
                );
            }
            // The turn's plan and file changes end up at the bottom, and the next turn starts new rows.
            messages_with(app, |model| {
                for key in ["turn-diff", "turn-plan"] {
                    if let Some(i) = (0..model.row_count()).find(|i| {
                        model
                            .row_data(*i)
                            .map(|r| r.role == "tool" && r.id == key)
                            .unwrap_or(false)
                    }) {
                        if let Some(mut row) = model.row_data(i) {
                            model.remove(i);
                            row.id = format!("{key}-done").into();
                            model.push(row);
                        }
                    }
                }
            });
            if interrupted {
                messages_with(app, |m| {
                    push(m, "", "tool", &crate::i18n::tr("中断しました"))
                });
                app.invoke_scroll_bottom(true);
            }
        }
        Event::Approval(info) => {
            crate::os_notify::notify("InoCode", &crate::i18n::tr("承認が必要です"));
            let mut st = state.borrow_mut();
            crate::coding::push_pending(
                &mut st.pending,
                &info.thread,
                crate::coding::to_approval(&info),
            );
            crate::coding::render_approvals(app, &st);
        }
        Event::Questions { key, items } => crate::prompts::on_questions(app, key, items),
        Event::ApprovalResolved(key) => {
            crate::prompts::on_resolved(app, &key);
            let mut st = state.borrow_mut();
            st.pending.retain(|(_, a)| a.key != key.as_str());
            crate::coding::render_approvals(app, &st);
        }
        // Rpc / Notify are delivered to the screen tabs (src/tabs) before apply().
        Event::Rpc { tag, result } => {
            crate::model_init::on_rpc(app, &tag, &result);
            crate::models_enrich::on_rpc(app, &tag, &result);
            crate::refused_model::on_rpc(app, &tag, &result);
            crate::model_limit::on_rpc(app, &tag, &result);
            crate::prompts::on_rpc(app, &tag, &result);
            crate::attach::on_rpc(app, &tag, &result);
            crate::projects::on_rpc(app, &tag, &result);
            crate::hosts::on_rpc(app, &tag, &result);
            crate::panel_data::on_rpc(app, &tag, &result);
            crate::settings_page::on_rpc(app, &tag, &result);
            crate::about_page::on_rpc(app, &tag, &result);
            crate::accounts_page::on_rpc(app, &tag, &result);
            crate::sidebar::on_rpc(app, &tag, &result);
            crate::chat_actions::on_rpc(app, &tag, &result);
            crate::coding::on_rpc(app, &tag, &result);
            crate::plugin_waiting::on_rpc(app, &tag, &result);
            crate::signin_watch::on_rpc(app, &tag, &result);
            crate::connector_icons::on_rpc(app, &tag, &result);
            crate::reply::on_rpc(app, &tag, &result);
            crate::chat_cmds::on_rpc(app, &tag, &result);
            crate::cards::on_rpc(app, &tag, &result);
            crate::mock_data::on_rpc(app, &tag, &result);
            crate::debate_live::on_rpc(app, &tag, &result);
        }
        Event::Notify { method, params } => {
            crate::panel_data::on_notify(app, &method, &params);
            crate::mock_data::on_notify(app, &method, &params);
            if method == "debate/step" {
                crate::debate_live::on_step(app, &params);
            }
            crate::accounts_page::on_notify(app, &method, &params);
            crate::signin_watch::on_notify(app, &method, &params);
            crate::import_page::on_notify(app, &method, &params);
            // The name of the open thread changed (a title was made, or it was renamed).
            if method == "thread/name/updated" {
                let name = params
                    .get("threadName")
                    .or_else(|| params.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let mine = params.get("threadId").and_then(|v| v.as_str())
                    == Some(state.borrow().active.as_str());
                if mine && !name.is_empty() {
                    app.global::<AppState>()
                        .set_session_title(SharedString::from(name));
                }
            }
            if method == "inocode/accounts/switched" {
                // One line in the chat: which account, and why (alias only).
                let to = params.get("toAlias").and_then(|v| v.as_str()).unwrap_or("");
                let why = match params.get("reason").and_then(|v| v.as_str()) {
                    Some("threshold") => crate::i18n::tr("使用量がしきい値に近づいたため"),
                    Some("limitReached") => crate::i18n::tr("上限に達したため"),
                    Some("manual") => crate::i18n::tr("手動の切り替え"),
                    _ => String::new(),
                };
                let text = if why.is_empty() {
                    crate::i18n::trf("アカウントを切り替えました: {}", &[&to])
                } else {
                    crate::i18n::trf("アカウントを切り替えました: {} ({})", &[&to, &why])
                };
                let id = format!(
                    "switch:{}",
                    messages_with(app, |m| m.row_count()).unwrap_or(0)
                );
                messages_with(app, |m| upsert_tool(m, &id, &text, None));
                app.invoke_scroll_bottom(true);
            }
            crate::coding::on_notify(app, &method, &params);
            crate::cards::on_notify(app, &method, &params);
            crate::sidebar::on_notify(&method);
            crate::prompts::on_notify(app, &method, &params);
        }
        Event::Error(e) => {
            // A model found only through version discovery is not verified with InoCode:
            // when its turn fails, say so as part of the error.
            let unverified = {
                let st = state.borrow();
                st.settings
                    .model
                    .as_deref()
                    .and_then(|id| st.extra.iter().find(|m| m.id == id))
                    .and_then(|m| m.min_version.clone().map(|v| (m.name.clone(), v)))
            };
            let text = match unverified {
                Some((name, v)) => crate::i18n::trf(
                    "エラー: {}\n「{}」は InoCode で動作が確認されていません（必要な公式バージョン {}）。",
                    &[&e, &name, &v],
                ),
                None => crate::i18n::trf("エラー: {}", &[&e]),
            };
            // An error is a banner above the composer with a retry button, not a chat message.
            crate::prompts::show_banner(app, &text, 2);
            crate::signin_watch::after_failure(&e);
        }
    }
}
