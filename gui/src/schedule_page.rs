//! The section of the prompts that run at set times (docs/evidence/schedule.md).
//! ui/schedule_page.slint.

use crate::client::{gui_provider, server_provider};
use crate::i18n::{mark, tr, trf};
use crate::model_field::Chosen;
use crate::operations_page::{day_label, local, mode_name};
use crate::settings_page::rpc;
use crate::state::{strings, visible_models, STATE};
use crate::{AppWindow, ScheduleRow, ScheduleState};
use chrono::{DateTime, Local, NaiveDate, NaiveTime};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

const ONCE: usize = 0;
const DAILY: usize = 1;
const WEEKDAYS: usize = 2;
const WEEKLY: usize = 3;
const MONTHLY: usize = 4;
const CRON: usize = 5;
const REPEATS: [&str; 6] = [
    mark("1 回だけ"),
    mark("毎日"),
    mark("平日"),
    mark("毎週"),
    mark("毎月"),
    mark("カスタム（cron）"),
];
/// In the order of the choices, Monday first; cron counts from Sunday.
const DAYS_OF_WEEK: [&str; 7] = [
    mark("月曜"),
    mark("火曜"),
    mark("水曜"),
    mark("木曜"),
    mark("金曜"),
    mark("土曜"),
    mark("日曜"),
];
const MODES: [&str; 3] = ["on-request", "auto", "full"];
const STEP: usize = 15;

/// The times of a schedule as the form shows them.
#[derive(Debug, Clone, PartialEq)]
struct Times {
    repeat: usize,
    /// Hour and minute.
    at: (u32, u32),
    weekday: usize,
    day: usize,
    date: String,
    cron: String,
}

impl Times {
    /// Reads five cron fields or one time.
    fn read(when: &str, today: NaiveDate) -> Self {
        let mut times = Self {
            repeat: CRON,
            at: (9, 0),
            weekday: 0,
            day: 1,
            date: today.format("%Y-%m-%d").to_string(),
            cron: when.to_string(),
        };
        let time = |hour: &str, minute: &str| -> Option<(u32, u32)> {
            let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
            NaiveTime::from_hms_opt(hour, minute, 0).map(|_| (hour, minute))
        };
        let words: Vec<&str> = when.split([' ', 'T']).filter(|w| !w.is_empty()).collect();
        match words[..] {
            [date, clock] => {
                if let Some(at) = clock.split_once(':').and_then(|(h, m)| time(h, m)) {
                    (times.repeat, times.at, times.date) = (ONCE, at, date.into());
                }
            }
            [minute, hour, day, "*", week] => {
                let Some(at) = time(hour, minute) else {
                    return times;
                };
                times.repeat = match (day, week) {
                    ("*", "*") => DAILY,
                    ("*", "1-5") => WEEKDAYS,
                    ("*", week) => match week.parse::<usize>() {
                        Ok(number) if number <= 7 => {
                            times.weekday = (number + 6) % 7;
                            WEEKLY
                        }
                        _ => return times,
                    },
                    (day, "*") => match day.parse::<usize>() {
                        Ok(number) if (1..=31).contains(&number) => {
                            times.day = number;
                            MONTHLY
                        }
                        _ => return times,
                    },
                    _ => return times,
                };
                times.at = at;
            }
            _ => {}
        }
        times
    }

    /// As the server takes them.
    fn write(&self) -> String {
        let (hour, minute) = self.at;
        match self.repeat {
            ONCE => format!("{} {hour:02}:{minute:02}", self.date.trim()),
            DAILY => format!("{minute} {hour} * * *"),
            WEEKDAYS => format!("{minute} {hour} * * 1-5"),
            WEEKLY => format!("{minute} {hour} * * {}", (self.weekday + 1) % 7),
            MONTHLY => format!("{minute} {hour} {} * *", self.day),
            _ => self.cron.trim().to_string(),
        }
    }

    fn clock(&self) -> String {
        format!("{}:{:02}", self.at.0, self.at.1)
    }

    /// In words, for the list.
    fn label(&self) -> String {
        let clock = self.clock();
        match self.repeat {
            ONCE => format!("{} {clock}", self.date),
            DAILY => trf("毎日 {}", &[&clock]),
            WEEKDAYS => trf("平日 {}", &[&clock]),
            WEEKLY => trf("毎週{} {}", &[&tr(DAYS_OF_WEEK[self.weekday]), &clock]),
            MONTHLY => trf("毎月{}日 {}", &[&self.day, &clock]),
            _ => format!("cron {}", self.cron),
        }
    }
}

/// The schedule that is open.
struct Form {
    /// None: it is not saved yet.
    id: Option<i64>,
    times: Times,
    project: Option<String>,
    model: Option<Chosen>,
    mode: String,
    /// The chat every run continues, with its title.
    thread: Option<(i64, String)>,
    /// The chat that can be chosen for that.
    offered: Option<(i64, String)>,
    /// Another model was chosen here.
    model_changed: bool,
}

#[derive(Default)]
struct Data {
    schedules: Vec<Value>,
    open: Option<Form>,
    /// The saved one is to run once its answer comes.
    run: bool,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
    static AGAIN: slint::Timer = slint::Timer::default();
}

pub(crate) fn machine_changed() {
    AGAIN.with(|t| t.stop());
    D.with(|d| *d.borrow_mut() = Data::default());
}

/// Opens the section: the list.
pub(crate) fn open(app: &AppWindow) {
    machine_changed();
    let g = app.global::<ScheduleState>();
    g.set_note("".into());
    g.set_loading(true);
    render(app);
    read();
    // The states of the runs change while the list is looked at.
    let weak = app.as_weak();
    AGAIN.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(5),
            move || {
                let shown = weak
                    .upgrade()
                    .is_some_and(|app| crate::settings_page::schedules_shown(&app));
                match shown {
                    true => read(),
                    false => AGAIN.with(|t| t.stop()),
                }
            },
        )
    });
}

fn read() {
    rpc("spage.schedule.list", "inocode/schedule/list", json!({}));
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// What the last run came to, in words.
fn last_run(schedule: &Value) -> Option<String> {
    let run = schedule["runs"].get(0)?;
    let state = match (text(run, "outcome"), text(run, "state")) {
        ("skipped", _) => tr("スキップ"),
        ("failed", _) | (_, "failed") => tr("失敗"),
        (_, "running") => tr("実行中"),
        (_, "waiting") => tr("許可待ち"),
        (_, "completed") => tr("完了"),
        _ => tr("中断"),
    };
    Some(trf("前回 {}", &[&state]))
}

fn sub(schedule: &Value, now: DateTime<Local>) -> String {
    let when = text(schedule, "when");
    let mut parts = vec![Times::read(when, now.date_naive()).label()];
    if let Some(next) = schedule["next_at"].as_i64().and_then(local) {
        let day = day_label(next, now);
        parts.push(trf("次回 {} {}", &[&day, &next.format("%-H:%M")]));
    }
    parts.extend(last_run(schedule));
    parts.join(" · ")
}

/// The folders to choose from, `own` among them.
fn folders(own: Option<&String>) -> Vec<String> {
    let mut all = STATE.with(|s| s.borrow().project_cwds.clone());
    if let Some(own) = own.filter(|own| !all.contains(own)) {
        all.push(own.clone());
    }
    all
}

/// The names of `folders`; two of the same name are shown with their whole paths.
fn folder_names(folders: &[String]) -> Vec<String> {
    let names: Vec<String> = folders
        .iter()
        .map(|f| crate::hosts::folder_name(f))
        .collect();
    folders
        .iter()
        .zip(&names)
        .map(|(folder, name)| {
            let same = names.iter().filter(|n| *n == name).count() > 1;
            if name.is_empty() || same {
                folder.clone()
            } else {
                name.clone()
            }
        })
        .collect()
}

fn clocks() -> Vec<String> {
    (0..24 * 60 / STEP)
        .map(|i| format!("{}:{:02}", i * STEP / 60, i * STEP % 60))
        .collect()
}

/// The approval modes offered; `now`, when it is another one, is among them.
fn modes(now: &str) -> Vec<String> {
    let mut all: Vec<String> = MODES.map(str::to_string).to_vec();
    if !all.iter().any(|m| m == now) {
        all.insert(0, now.into());
    }
    all
}

fn render(app: &AppWindow) {
    let g = app.global::<ScheduleState>();
    D.with(|d| {
        let d = d.borrow();
        let now = Local::now();
        let rows: Vec<ScheduleRow> = d
            .schedules
            .iter()
            .map(|s| ScheduleRow {
                name: text(s, "name").into(),
                sub: sub(s, now).into(),
                on: s["enabled"] == true,
            })
            .collect();
        g.set_rows(ModelRc::from(Rc::new(VecModel::from(rows))));
        g.set_detail(d.open.is_some());
        let Some(form) = &d.open else { return };
        g.set_is_new(form.id.is_none());
        g.set_repeats(strings(REPEATS.map(tr)));
        g.set_repeat(form.times.repeat as i32);
        let clocks = clocks();
        let clock = form.times.clock();
        g.set_time(
            clocks
                .iter()
                .position(|c| *c == clock)
                .map_or(-1, |i| i as i32),
        );
        g.set_time_text(clock.into());
        g.set_times(strings(clocks));
        g.set_weekdays(strings(DAYS_OF_WEEK.map(tr)));
        g.set_weekday(form.times.weekday as i32);
        g.set_days(strings((1..=31).map(|day| day.to_string())));
        g.set_day(form.times.day as i32 - 1);
        let mut places = vec![tr("毎回新しいチャット")];
        if let Some((_, title)) = form.thread.as_ref().or(form.offered.as_ref()) {
            places.push(trf("「{}」の続き", &[title]));
        }
        g.set_places(strings(places));
        g.set_place(i32::from(form.thread.is_some()));
        let folders = folders(form.project.as_ref());
        let project = folders
            .iter()
            .position(|f| Some(f) == form.project.as_ref());
        g.set_project(project.map_or(-1, |i| i as i32));
        g.set_projects(strings(folder_names(&folders)));
        g.set_model(form.model.as_ref().map_or("", |m| &m.name).into());
        g.set_model_default(form.model.is_none());
        let modes = modes(&form.mode);
        g.set_mode(modes.iter().position(|m| *m == form.mode).unwrap_or(0) as i32);
        g.set_modes(strings(modes.iter().map(|m| mode_name(m))));
        g.set_mode_note(
            match form.mode.as_str() {
                "full" => tr("確認せずに、このコンピューター上のすべての操作を行います。"),
                _ => String::new(),
            }
            .into(),
        );
    });
}

/// The name a model has in the lists.
fn named(provider: String, id: String) -> Chosen {
    let name = STATE.with(|s| {
        let st = s.borrow();
        let found = visible_models(&st)
            .into_iter()
            .find(|m| m.provider == provider && m.id == id)
            .map(|m| m.name.clone());
        found.filter(|name| !name.is_empty())
    });
    Chosen {
        name: name.unwrap_or_else(|| id.clone()),
        provider,
        id,
    }
}

/// The open chat and its title.
fn open_chat() -> Option<(i64, String)> {
    STATE.with(|s| {
        let st = s.borrow();
        let id: i64 = st.active.parse().ok()?;
        let title = st.threads.iter().find(|t| t.id == st.active)?.title.clone();
        Some((id, title))
    })
}

fn title_of(thread: i64) -> String {
    let id = thread.to_string();
    STATE
        .with(|s| {
            let st = s.borrow();
            st.threads
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.title.clone())
        })
        .unwrap_or(id)
}

/// A new schedule starts with the project, the model and the mode of the open chat.
fn new_form() -> Form {
    let (project, model, mode) = STATE.with(|s| {
        let st = s.borrow();
        let project = Some(st.active_cwd.clone()).filter(|c| !c.is_empty());
        let model = crate::state::selected_model(&st, &visible_models(&st))
            .map(|m| (m.provider.clone(), m.id.clone()));
        let mode = match st.settings.perm.or(st.applied_perm) {
            Some(crate::client::Perm::Guardian) => "auto",
            // Whatever runs without anybody there gets full access only by a choice made here.
            _ => "on-request",
        };
        (project, model, mode)
    });
    Form {
        id: None,
        times: Times::read("0 9 * * 1-5", Local::now().date_naive()),
        project,
        model: model.map(|(provider, id)| named(provider, id)),
        mode: mode.into(),
        thread: None,
        offered: open_chat(),
        model_changed: true,
    }
}

fn form_of(schedule: &Value) -> Form {
    let model = match (text(schedule, "provider"), text(schedule, "model")) {
        ("", _) | (_, "") => None,
        (provider, model) => Some(named(gui_provider(provider), model.to_string())),
    };
    Form {
        id: schedule["id"].as_i64(),
        times: Times::read(text(schedule, "when"), Local::now().date_naive()),
        project: schedule["project"].as_str().map(str::to_string),
        model,
        mode: text(schedule, "mode").to_string(),
        thread: schedule["thread_id"].as_i64().map(|id| (id, title_of(id))),
        offered: open_chat(),
        model_changed: false,
    }
}

fn enter(app: &AppWindow, id: Option<i64>) {
    let found = D.with(|d| {
        let mut d = d.borrow_mut();
        let (form, prompt) = match id {
            None => (new_form(), String::new()),
            Some(id) => {
                let schedule = d.schedules.iter().find(|s| s["id"] == id)?;
                (form_of(schedule), text(schedule, "prompt").to_string())
            }
        };
        let g = app.global::<ScheduleState>();
        g.set_prompt(prompt.into());
        g.set_date(form.times.date.as_str().into());
        g.set_cron(form.times.write().into());
        d.open = Some(form);
        d.run = false;
        Some(())
    });
    if found.is_none() {
        return;
    }
    let g = app.global::<ScheduleState>();
    g.set_note("".into());
    g.set_confirm(false);
    render(app);
    let name = id.map_or(String::new(), |id| id.to_string());
    crate::nav::dialog_visit(app, crate::nav::Entry::Schedule(name));
}

/// The history stepped to the schedule `id`; "" is the one being added.
pub(crate) fn show_at(app: &AppWindow, id: &str) {
    let kept = D.with(|d| std::mem::take(&mut d.borrow_mut().schedules));
    crate::settings_page::show_schedules(app);
    D.with(|d| d.borrow_mut().schedules = kept);
    enter(app, id.parse().ok());
}

/// The provider and model of the open schedule, for the model picker.
pub(crate) fn chosen() -> Option<(String, String)> {
    D.with(|d| {
        let d = d.borrow();
        let model = d.open.as_ref()?.model.as_ref()?;
        Some((model.provider.clone(), model.id.clone()))
    })
}

pub(crate) fn choose_model(app: &AppWindow, model: Option<Chosen>) {
    change(app, |form| {
        form.model = model;
        form.model_changed = true;
    });
}

fn change(app: &AppWindow, change: impl FnOnce(&mut Form)) {
    D.with(|d| {
        if let Some(form) = &mut d.borrow_mut().open {
            change(form);
        }
    });
    app.global::<ScheduleState>().set_note("".into());
    render(app);
}

/// The form as `schedule/add` and `schedule/update` take it.
fn params(form: &Form, prompt: &str) -> Value {
    let mut params = json!({
        "when": form.times.write(),
        "prompt": prompt,
        "same_thread": form.thread.is_some(),
    });
    if let Some(id) = form.id {
        params["id"] = json!(id);
    }
    if let Some((thread, _)) = &form.thread {
        params["thread_id"] = json!(thread);
        return params;
    }
    if let Some(project) = &form.project {
        params["project"] = json!(project);
    }
    if form.model_changed {
        params["provider"] = json!(form.model.as_ref().map(|m| server_provider(&m.provider)));
        params["model"] = json!(form.model.as_ref().map(|m| &m.id));
    }
    params["mode"] = json!(form.mode);
    params
}

fn save(app: &AppWindow, run: bool) {
    let g = app.global::<ScheduleState>();
    let prompt = g.get_prompt().trim().to_string();
    if prompt.is_empty() {
        g.set_note(tr("依頼を入力してください").into());
        return;
    }
    let asked = D.with(|d| {
        let mut d = d.borrow_mut();
        d.run = run;
        let form = d.open.as_mut()?;
        form.times.date = g.get_date().to_string();
        form.times.cron = g.get_cron().to_string();
        Some((form.id.is_some(), params(form, &prompt)))
    });
    if let Some((there, params)) = asked {
        let method = match there {
            true => "inocode/schedule/update",
            false => "inocode/schedule/add",
        };
        g.set_note("".into());
        rpc("spage.schedule.save", method, params);
    }
}

pub(crate) fn install(app: &AppWindow) {
    let g = app.global::<ScheduleState>();
    let weak = app.as_weak();
    g.on_open(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let id = D.with(|d| d.borrow().schedules.get(i as usize)?["id"].as_i64());
        if id.is_some() {
            enter(&app, id);
        }
    });
    let weak = app.as_weak();
    g.on_begin(move || {
        if let Some(app) = weak.upgrade() {
            enter(&app, None);
        }
    });
    g.on_toggle(|i, on| {
        let id = D.with(|d| {
            d.borrow()
                .schedules
                .get(i as usize)
                .map(|s| s["id"].clone())
        });
        if let Some(id) = id {
            rpc(
                "spage.schedule.enable",
                "inocode/schedule/enable",
                json!({ "id": id, "enabled": on }),
            );
        }
    });
    let weak = app.as_weak();
    g.on_choose(move |what, i| {
        let Some(app) = weak.upgrade() else { return };
        let i = i.max(0) as usize;
        change(&app, |form| match what.as_str() {
            "repeat" => form.times.repeat = i.min(CRON),
            "time" => form.times.at = ((i * STEP / 60) as u32, (i * STEP % 60) as u32),
            "weekday" => form.times.weekday = i.min(6),
            "day" => form.times.day = i.min(30) + 1,
            "place" => {
                form.thread = match i {
                    0 => {
                        // The chat it ran in stays to be chosen again.
                        form.offered = form.thread.take().or(form.offered.take());
                        None
                    }
                    _ => form.thread.take().or(form.offered.clone()),
                }
            }
            "project" => {
                form.project = folders(form.project.as_ref()).get(i).cloned();
            }
            "mode" => {
                if let Some(mode) = modes(&form.mode).get(i) {
                    form.mode = mode.clone();
                }
            }
            _ => {}
        });
    });
    let weak = app.as_weak();
    g.on_save(move || {
        if let Some(app) = weak.upgrade() {
            save(&app, false);
        }
    });
    let weak = app.as_weak();
    g.on_run(move || {
        if let Some(app) = weak.upgrade() {
            save(&app, true);
        }
    });
    g.on_remove(|| {
        if let Some(id) = D.with(|d| d.borrow().open.as_ref()?.id) {
            rpc(
                "spage.schedule.remove",
                "inocode/schedule/remove",
                json!({ "id": id }),
            );
        }
    });
}

fn error_text(error: &str) -> String {
    if error.contains("never comes") || error.contains("is over") {
        tr("その日時は過ぎているか、存在しません")
    } else if error.contains("neither five cron fields") || error.contains("no cron field") {
        tr("日時の書き方が正しくありません")
    } else if error.contains("schedules already") {
        tr("定期実行は 50 件までです")
    } else if error.contains("is not a folder") {
        tr("プロジェクトのフォルダーが見つかりません")
    } else {
        crate::errmsg::short(error)
    }
}

/// The answers of this section. False when `tag` is not one of its.
pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(what) = tag.strip_prefix("spage.schedule.") else {
        return false;
    };
    let g = app.global::<ScheduleState>();
    let answer = match result {
        Ok(answer) => answer,
        Err(error) => {
            g.set_loading(false);
            g.set_note(error_text(error).into());
            // A switch that did not take goes back.
            render(app);
            return true;
        }
    };
    if what == "list" {
        g.set_loading(false);
        let new = answer["schedules"].as_array().cloned().unwrap_or_default();
        let changed = D.with(|d| std::mem::replace(&mut d.borrow_mut().schedules, new));
        // The form and the switches are not drawn anew for nothing.
        if D.with(|d| d.borrow().open.is_none() && d.borrow().schedules != changed) {
            render(app);
        }
        return true;
    }
    if what == "save" && D.with(|d| std::mem::take(&mut d.borrow_mut().run)) {
        rpc(
            "spage.schedule.run",
            "inocode/schedule/run",
            json!({ "id": answer["id"] }),
        );
        return true;
    }
    if matches!(what, "save" | "run" | "remove") {
        crate::settings_page::show_schedules(app);
    } else {
        read();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_form_reads_the_times_it_writes() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        for (when, repeat, label) in [
            ("0 9 * * *", DAILY, "毎日 9:00"),
            ("5 9 * * 1-5", WEEKDAYS, "平日 9:05"),
            ("0 17 * * 5", WEEKLY, "毎週金曜 17:00"),
            ("0 17 * * 0", WEEKLY, "毎週日曜 17:00"),
            ("30 8 15 * *", MONTHLY, "毎月15日 8:30"),
            ("2027-01-05 09:30", ONCE, "2027-01-05 9:30"),
            ("*/10 * * * *", CRON, "cron */10 * * * *"),
            ("0 9 1 * 1", CRON, "cron 0 9 1 * 1"),
            ("0 9 * 3 *", CRON, "cron 0 9 * 3 *"),
            ("0 25 * * *", CRON, "cron 0 25 * * *"),
        ] {
            let times = Times::read(when, today);
            assert_eq!(
                (times.repeat, times.label().as_str()),
                (repeat, label),
                "{when}"
            );
            assert_eq!(times.write(), when);
        }
    }

    #[test]
    fn a_row_tells_the_next_time_and_what_the_last_run_came_to() {
        let now = Local.with_ymd_and_hms(2026, 12, 30, 16, 0, 0).unwrap();
        let next = Local.with_ymd_and_hms(2026, 12, 31, 9, 0, 0).unwrap();
        let mut schedule = json!({ "when": "0 9 * * 1-5", "next_at": next.timestamp_millis(),
            "runs": [{ "outcome": "started", "state": "completed" }] });
        assert_eq!(
            sub(&schedule, now),
            "平日 9:00 · 次回 12月31日 9:00 · 前回 完了"
        );
        schedule["next_at"] = Value::Null;
        schedule["runs"][0]["state"] = json!("waiting");
        assert_eq!(sub(&schedule, now), "平日 9:00 · 前回 許可待ち");
        schedule["runs"] = json!([]);
        assert_eq!(sub(&schedule, now), "平日 9:00");
    }

    #[test]
    fn a_schedule_of_a_chat_leaves_the_rest_to_the_chat() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        let mut form = Form {
            id: Some(3),
            times: Times::read("0 9 * * *", today),
            project: Some("/p".into()),
            model: None,
            mode: "auto".into(),
            thread: None,
            offered: None,
            model_changed: false,
        };
        let own = params(&form, "look");
        assert_eq!(own["project"], "/p");
        assert_eq!(own["mode"], "auto");
        // The model it has is kept.
        assert!(own.get("model").is_none());
        form.thread = Some((7, "T".into()));
        assert_eq!(
            params(&form, "look"),
            json!({ "id": 3, "when": "0 9 * * *", "prompt": "look", "same_thread": true,
                    "thread_id": 7 })
        );
    }
}
