//! Two sections of the settings: "このアプリについて" (version, a newer release, the license,
//! the database copy, the server's log) and "言語" (the screen's language, and languages the
//! LLM makes and the pull request that proposes one). ui/about_page.slint.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::i18n::{self, tr, trf};
use crate::state::{
    current_rail, selected_model, shown_models, visible_models, Item, State, FAVORITES, STATE,
};
use crate::{AboutState, AppState, AppWindow, LangRow};

const LICENSE_URL: &str = "https://github.com/mouseos/inocode/blob/HEAD/LICENSE";

/// A language being made: what is left to send, and what came back.
struct Making {
    language: String,
    code: String,
    model: (String, String),
    next: usize,
    done: HashMap<String, String>,
    used: String,
    stopped: bool,
}

#[derive(Default)]
struct Data {
    /// The model that translates (provider, id), once the language section was opened.
    model: Option<(String, String)>,
    /// The language section was opened: its picker follows the models.
    opened: bool,
    making: Option<Making>,
    told_update: bool,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn rpc(tag: &str, method: &str, params: Value) {
    crate::settings_page::rpc(tag, method, params);
}

pub(crate) fn install(app: &AppWindow) {
    let st = app.global::<AboutState>();
    st.set_version(env!("CARGO_PKG_VERSION").into());
    st.set_log_path(
        crate::client::home()
            .join("logs")
            .join("server.log")
            .display()
            .to_string()
            .into(),
    );
    st.on_check_update({
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                app.global::<AboutState>().set_checking(true);
            }
            check_update();
        }
    });
    st.on_open_update({
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                let url = app.global::<AboutState>().get_update_url();
                crate::settings_page::open_url(&url);
            }
        }
    });
    st.on_open_license(|| crate::settings_page::open_url(LICENSE_URL));
    st.on_open_logs(|| {
        let folder = crate::client::home().join("logs");
        let _ = std::fs::create_dir_all(&folder);
        crate::settings_page::open_url(&folder.display().to_string());
    });
    st.on_backup({
        let weak = app.as_weak();
        move || {
            let Some(app) = weak.upgrade() else { return };
            let Some(path) = rfd::FileDialog::new()
                .set_file_name("inocode-backup.db")
                .save_file()
            else {
                return;
            };
            app.global::<AboutState>()
                .set_backup_note(tr("バックアップしています…").into());
            rpc(
                "about.backup",
                "inocode/store/backup",
                json!({ "path": path.display().to_string() }),
            );
        }
    });

    st.on_choose_language({
        let weak = app.as_weak();
        move |code| {
            let Some(app) = weak.upgrade() else { return };
            crate::gui_prefs::save_language(&code);
            crate::show_language(&app, &code);
            reopen(&app);
        }
    });
    st.on_choose_system({
        let weak = app.as_weak();
        move || {
            let Some(app) = weak.upgrade() else { return };
            crate::gui_prefs::save_language("system");
            crate::show_language(&app, &i18n::system_language());
            reopen(&app);
        }
    });
    st.on_pick_model({
        let weak = app.as_weak();
        move |index| {
            let Some(app) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                let picked = match shown_models(&st).get(index as usize) {
                    Some(Item::Model(m)) => Some((m.provider.clone(), m.id.clone())),
                    Some(Item::More(_)) => None,
                    None => return,
                };
                match picked {
                    Some(model) => D.with(|d| d.borrow_mut().model = Some(model)),
                    None => st.show_more = !st.show_more,
                }
                refresh_picker(&app, &st);
            });
        }
    });
    st.on_picker_opened({
        let weak = app.as_weak();
        move || {
            let Some(app) = weak.upgrade() else { return };
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.show_more = false;
                st.model_filter.clear();
                st.rail.clear();
                // Without starred models the list starts on the chosen model's provider.
                if current_rail(&st) != FAVORITES {
                    if let Some((provider, _)) = D.with(|d| d.borrow().model.clone()) {
                        st.rail = provider;
                    }
                }
                crate::view::refresh_pickers(&app, &st);
            });
        }
    });
    st.on_make_language({
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                start_making(&app);
            }
        }
    });
    st.on_stop_making(|| {
        D.with(|d| {
            if let Some(making) = d.borrow_mut().making.as_mut() {
                making.stopped = true;
            }
        });
    });
    st.on_send_pull_request({
        let weak = app.as_weak();
        move |code| {
            let Some(app) = weak.upgrade() else { return };
            let path = i18n::made_folder().join(format!("{code}.po"));
            let Ok(po) = std::fs::read_to_string(&path) else {
                return;
            };
            let name = i18n::header(&po, "Language-Name").unwrap_or_else(|| code.to_string());
            app.global::<AboutState>()
                .set_pr_note(tr("プルリクエストを作成しています…").into());
            rpc(
                "about.pr",
                "inocode/locale/pullRequest",
                json!({ "code": code.as_str(), "name": name, "po": po }),
            );
        }
    });
}

/// Fills the "このアプリについて" section when it is opened.
pub(crate) fn open_about(_app: &AppWindow) {
    check_update();
}

/// Fills the "言語" section when it is opened.
pub(crate) fn open_languages(app: &AppWindow) {
    show_languages(app);
    STATE.with(|s| {
        let st = s.borrow();
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.opened = true;
            if d.model.is_none() {
                d.model = selected_model(&st, &visible_models(&st))
                    .map(|m| (m.provider.clone(), m.id.clone()));
            }
        });
        refresh_picker(app, &st);
    });
}

/// Rebuilds the translation's model picker from the same list as the chat's.
pub(crate) fn refresh_picker(app: &AppWindow, st: &State) {
    let Some(model) = D.with(|d| {
        let d = d.borrow();
        d.opened.then(|| d.model.clone())
    }) else {
        return;
    };
    let visible = visible_models(st);
    let chosen = model.and_then(|(provider, id)| {
        visible
            .iter()
            .copied()
            .find(|m| m.provider == provider && m.id == id)
    });
    let mut picker = crate::view::picker_state(st, chosen);
    // Only the model is chosen here: the button shows its name alone.
    if let Some(m) = chosen {
        picker.trigger = m.name.clone().into();
    }
    picker.badge = "".into();
    app.global::<AboutState>().set_picker(picker);
}

/// Once the server answers: tells about a newer release on the status line, once.
pub(crate) fn boot() {
    check_update();
}

fn check_update() {
    rpc("about.update", "inocode/app/update", json!({}));
}

/// Shows the settings again after the language changed: their list and this section are made
/// in Rust, so they are made again in the new language.
fn reopen(app: &AppWindow) {
    crate::settings_page::relabel(app);
}

fn show_languages(app: &AppWindow) {
    let saved = crate::gui_prefs::load_language();
    let follow = saved.as_deref().is_none_or(|code| code == "system");
    let current = if follow {
        i18n::system_language()
    } else {
        saved.unwrap_or_default()
    };
    let total = i18n::MESSAGES.len();
    let rows: Vec<LangRow> = i18n::languages()
        .into_iter()
        .map(|language| LangRow {
            note: if language.code == "ja" {
                tr("元の言語").into()
            } else if language.made_here {
                trf(
                    "{} / {} 件を翻訳済み（LLM で作成）",
                    &[&language.translated, &total],
                )
                .into()
            } else {
                trf("{} / {} 件を翻訳済み", &[&language.translated, &total]).into()
            },
            current: language.code == current,
            made_here: language.made_here,
            font: i18n::sans_font(&language.code).into(),
            code: language.code.into(),
            name: language.name.into(),
        })
        .collect();
    let st = app.global::<AboutState>();
    st.set_follow_system(follow);
    st.set_languages(ModelRc::from(Rc::new(VecModel::from(rows))));
}

/// The code a language the person typed is saved under: a code as given (`de`, `pt-BR`),
/// else a code made from the name's letters.
fn code_of(language: &str) -> String {
    let language = language.trim();
    // `de`, `fil`, `pt-BR`, `zh-Hant`: two or three small letters, then parts after `-`.
    let mut parts = language.split(['-', '_']);
    let first = parts.next().unwrap_or_default();
    let looks_like_code = (2..=3).contains(&first.len())
        && first.chars().all(|c| c.is_ascii_lowercase())
        && parts
            .all(|p| (2..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()));
    if looks_like_code {
        return language.to_string();
    }
    let ascii: String = language
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    if ascii.is_empty() {
        format!("x-{:08x}", fnv(language))
    } else {
        ascii
    }
}

fn fnv(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

fn start_making(app: &AppWindow) {
    let st = app.global::<AboutState>();
    let language = st.get_new_language().trim().to_string();
    if language.is_empty() {
        st.set_progress(tr("言語を入力してください。").into());
        return;
    }
    let Some(model) = D.with(|d| d.borrow().model.clone()) else {
        st.set_progress(tr("翻訳に使うモデルを選んでください。").into());
        return;
    };
    D.with(|d| {
        d.borrow_mut().making = Some(Making {
            code: code_of(&language),
            language,
            model,
            next: 0,
            done: HashMap::new(),
            used: String::new(),
            stopped: false,
        })
    });
    st.set_translating(true);
    send_next(app);
}

/// Sends the next batch of texts, or saves the language when all are back.
fn send_next(app: &AppWindow) {
    let st = app.global::<AboutState>();
    let total = i18n::MESSAGES.len();
    let batch = D.with(|d| {
        let d = d.borrow();
        let making = d.making.as_ref()?;
        if making.stopped || making.next >= total {
            return None;
        }
        let end = (making.next + BATCH).min(total);
        Some((
            making.language.clone(),
            format!("{}/{}", making.model.0, making.model.1),
            i18n::MESSAGES[making.next..end].to_vec(),
            making.next,
        ))
    });
    match batch {
        Some((language, model, texts, from)) => {
            st.set_progress(trf("翻訳しています: {} / {} 件", &[&from, &total]).into());
            rpc(
                "about.translate",
                "inocode/locale/translate",
                json!({ "language": language, "model": model, "texts": texts }),
            );
        }
        None => finish(app),
    }
}

/// How many texts one request carries (core's `ui_locale::BATCH`).
const BATCH: usize = 120;

fn finish(app: &AppWindow) {
    let st = app.global::<AboutState>();
    st.set_translating(false);
    let Some(making) = D.with(|d| d.borrow_mut().making.take()) else {
        return;
    };
    if making.done.is_empty() {
        st.set_progress(tr("翻訳された項目はありません。").into());
        return;
    }
    let po = i18n::write_po(&making.code, &making.language, &making.used, &making.done);
    let folder = i18n::made_folder();
    let path = folder.join(format!("{}.po", making.code));
    let saved = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&path, po));
    match saved {
        Ok(()) => {
            st.set_progress(
                trf(
                    "{} / {} 件を翻訳し、{} に保存しました。上の一覧から選択できます。",
                    &[&making.done.len(), &i18n::MESSAGES.len(), &path.display()],
                )
                .into(),
            );
            st.set_new_language("".into());
        }
        Err(error) => st.set_progress(trf("保存できませんでした: {}", &[&error]).into()),
    }
    show_languages(app);
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    let st = app.global::<AboutState>();
    match tag {
        "about.update" => {
            st.set_checking(false);
            match result {
                Ok(v) => {
                    let latest = v.get("latest").and_then(Value::as_str).unwrap_or_default();
                    let url = v.get("url").and_then(Value::as_str).unwrap_or_default();
                    if v.get("newer").and_then(Value::as_bool) == Some(true) {
                        st.set_update_note(trf("新しいバージョン {} を利用できます。", &[&latest]).into());
                        st.set_update_url(url.into());
                        let first =
                            D.with(|d| !std::mem::replace(&mut d.borrow_mut().told_update, true));
                        if first {
                            let state = app.global::<AppState>();
                            state.set_status(
                                trf(
                                    "新しいバージョン {} を利用できます（設定 › このアプリについて）",
                                    &[&latest],
                                )
                                .into(),
                            );
                            state.set_status_level(1);
                        }
                    } else if latest.is_empty() {
                        st.set_update_note(tr("公開されたリリースはまだありません。").into());
                        st.set_update_url("".into());
                    } else {
                        st.set_update_note(tr("最新バージョンです。").into());
                        st.set_update_url("".into());
                    }
                }
                Err(e) => st.set_update_note(
                    trf("確認できませんでした: {}", &[&crate::errmsg::short(e)]).into(),
                ),
            }
        }
        "about.backup" => st.set_backup_note(
            match result {
                Ok(v) => trf(
                    "{} にバックアップしました。",
                    &[&v.get("path").and_then(Value::as_str).unwrap_or_default()],
                ),
                Err(e) => trf("バックアップできませんでした: {}", &[&crate::errmsg::short(e)]),
            }
            .into(),
        ),
        "about.pr" => st.set_pr_note(
            match result {
                Ok(v) => trf(
                    "プルリクエストを作成しました: {}",
                    &[&v.get("url").and_then(Value::as_str).unwrap_or_default()],
                ),
                Err(e) => trf(
                    "プルリクエストを作成できませんでした: {}",
                    &[&crate::errmsg::short(e)],
                ),
            }
            .into(),
        ),
        "about.translate" => {
            let failed = D.with(|d| {
                let mut d = d.borrow_mut();
                let making = d.making.as_mut()?;
                let end = (making.next + BATCH).min(i18n::MESSAGES.len());
                match result {
                    Ok(v) => {
                        if let Some(model) = v.get("model").and_then(Value::as_str) {
                            making.used = model.to_string();
                        }
                        let translations = v
                            .get("translations")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for (message, translated) in
                            i18n::MESSAGES[making.next..end].iter().zip(translations)
                        {
                            let translated = translated.as_str().unwrap_or_default();
                            if !translated.is_empty() {
                                making
                                    .done
                                    .insert(message.to_string(), translated.to_string());
                            }
                        }
                        making.next = end;
                        None
                    }
                    Err(e) => {
                        making.stopped = true;
                        Some(e.clone())
                    }
                }
            });
            if let Some(error) = failed {
                st.set_progress(
                    trf("翻訳できませんでした: {}", &[&crate::errmsg::short(&error)]).into(),
                );
            }
            send_next(app);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_language_gets_a_code_to_be_saved_under() {
        assert_eq!(code_of("de"), "de");
        assert_eq!(code_of(" pt-BR "), "pt-BR");
        assert_eq!(code_of("Deutsch"), "deutsch");
        assert_eq!(code_of("Español"), "espaol");
        assert_eq!(code_of("zh-Hant"), "zh-Hant");
        assert!(code_of("العربية").starts_with("x-"));
    }
}
