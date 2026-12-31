//! Prompts that run by themselves at set times, while the server runs
//! (docs/evidence/schedule.md).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeDelta, TimeZone, Timelike};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::conversation::ToolSpec;
use crate::store::{store_error, SessionId, Store};
use crate::{Activity, Core, ErrorInfo, ThreadChange};

pub(crate) const SCHEDULE: &str = "schedule";

/// Schedules kept at most.
const MOST: usize = 50;
/// A run that was due this long ago is not made up for.
const MISSED_DAYS: i64 = 7;
/// A run starting later than this is told as late.
const LATE_MS: i64 = 2 * 60 * 1000;
/// Runs shown of each schedule, and kept.
const RUNS_SHOWN: usize = 10;
const RUNS_KEPT: usize = 200;
const NAME_CHARS: usize = 80;

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message.into())
}

/// When a schedule runs, in this computer's time zone.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Timing {
    Once(NaiveDateTime),
    Cron(Cron),
}

/// The five fields of a cron expression.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cron {
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days: BTreeSet<u32>,
    months: BTreeSet<u32>,
    /// 0 is Sunday.
    weekdays: BTreeSet<u32>,
    /// With both the day of the month and of the week given, either is
    /// enough, as in cron.
    either_day: bool,
}

impl Timing {
    fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        for format in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"] {
            if let Ok(at) = NaiveDateTime::parse_from_str(text, format) {
                return Ok(Self::Once(at));
            }
        }
        let fields: Vec<&str> = text.split_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields[..] else {
            return Err(format!(
                "\"{text}\" is neither five cron fields (minute hour day month weekday) nor a \
                 time as YYYY-MM-DD HH:MM"
            ));
        };
        let mut week = field(weekdays, 0, 7)?;
        if week.remove(&7) {
            week.insert(0);
        }
        Ok(Self::Cron(Cron {
            minutes: field(minutes, 0, 59)?,
            hours: field(hours, 0, 23)?,
            days: field(days, 1, 31)?,
            months: field(months, 1, 12)?,
            weekdays: week,
            either_day: !days.starts_with('*') && !weekdays.starts_with('*'),
        }))
    }

    /// The first time after `after`; `None` when there is none.
    fn next(&self, after: DateTime<Local>) -> Option<DateTime<Local>> {
        match self {
            Self::Once(at) => local(*at).filter(|at| *at > after),
            Self::Cron(cron) => cron.next(after),
        }
    }
}

/// Splits what `/schedule add` is given into the times, in quotes or not,
/// and the prompt after them.
pub(crate) fn split(text: &str) -> (String, String) {
    let text = text.trim();
    if let Some((when, prompt)) = text.strip_prefix('"').and_then(|rest| rest.split_once('"')) {
        return (when.to_string(), prompt.trim().to_string());
    }
    // A time begins with its year and a hyphen after four digits.
    let once = text
        .split('-')
        .next()
        .is_some_and(|year| year.len() == 4 && year.chars().all(|digit| digit.is_ascii_digit()));
    let mut rest = text;
    let mut when = Vec::new();
    for _ in 0..if once { 2 } else { 5 } {
        let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        when.push(word);
        rest = after.trim_start();
    }
    (when.join(" ").trim().to_string(), rest.to_string())
}

/// The time `at` on this computer's clock. One the clock skips when
/// daylight saving starts is taken an hour later.
fn local(at: NaiveDateTime) -> Option<DateTime<Local>> {
    Local.from_local_datetime(&at).earliest().or_else(|| {
        Local
            .from_local_datetime(&(at + TimeDelta::hours(1)))
            .earliest()
    })
}

fn field(text: &str, low: u32, high: u32) -> Result<BTreeSet<u32>, String> {
    let wrong = || format!("\"{text}\" is no cron field from {low} to {high}");
    let mut set = BTreeSet::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().map_err(|_| wrong())?),
            None => (part, 1),
        };
        let number = |text: &str| text.parse::<u32>().map_err(|_| wrong());
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((from, to)) => (number(from)?, number(to)?),
            // `5/10` runs from 5 on.
            None if part.contains('/') => (number(range)?, high),
            None => (number(range)?, number(range)?),
        };
        if step == 0 || from < low || to > high || from > to {
            return Err(wrong());
        }
        set.extend((from..=to).step_by(step as usize));
    }
    Ok(set)
}

impl Cron {
    fn runs_on(&self, day: chrono::NaiveDate) -> bool {
        let of_month = self.days.contains(&day.day());
        let of_week = self
            .weekdays
            .contains(&day.weekday().num_days_from_sunday());
        self.months.contains(&day.month())
            && match self.either_day {
                true => of_month || of_week,
                false => of_month && of_week,
            }
    }

    fn next(&self, after: DateTime<Local>) -> Option<DateTime<Local>> {
        // The 29th of February comes back within eight years.
        const DAYS: u64 = 366 * 8;
        let first = after.date_naive();
        (0..=DAYS)
            .filter_map(|days| first.checked_add_days(chrono::Days::new(days)))
            .filter(|day| self.runs_on(*day))
            .find_map(|day| {
                self.hours
                    .iter()
                    .flat_map(|hour| self.minutes.iter().map(move |minute| (*hour, *minute)))
                    // On the first day, hours already past need no look.
                    .filter(|(hour, _)| day != first || *hour + 1 >= after.hour())
                    .filter_map(|(hour, minute)| local(day.and_hms_opt(hour, minute, 0)?))
                    .find(|at| *at > after)
            })
    }
}

/// A schedule as it is due.
struct Due {
    id: i64,
    name: String,
    prompt: String,
    timing: String,
    project: Option<String>,
    settings: Option<String>,
    thread: Option<i64>,
    due: i64,
}

/// What a schedule to add says.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct NewSchedule {
    #[serde(default)]
    pub name: Option<String>,
    pub prompt: String,
    pub when: String,
    /// Run in the thread it is made in, not in a new one each time.
    #[serde(default)]
    pub same_thread: bool,
}

/// What a schedule's own threads run on, over the settings it has.
#[derive(Debug, Default)]
struct Runs {
    project: Option<String>,
    settings: Option<String>,
}

/// The name of a schedule nobody named.
fn name_of(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or_default();
    line.chars().take(NAME_CHARS).collect()
}

/// `when` with single spaces, and the first time it comes.
fn first_time(when: &str) -> Result<(String, i64), ErrorInfo> {
    let when = when.split_whitespace().collect::<Vec<_>>().join(" ");
    let next = Timing::parse(&when)
        .map_err(invalid)?
        .next(Local::now())
        .ok_or_else(|| invalid(format!("\"{when}\" never comes")))?
        .timestamp_millis();
    Ok((when, next))
}

impl Store {
    /// Adds a schedule made in `thread`, whose project, model and approval
    /// mode its runs take.
    pub(crate) async fn add_schedule(
        &self,
        thread: SessionId,
        new: NewSchedule,
    ) -> Result<Value, ErrorInfo> {
        self.insert_schedule(Some(thread), new, Runs::default())
            .await
    }

    /// Adds a schedule that takes from `thread` what `runs` does not say.
    async fn insert_schedule(
        &self,
        thread: Option<SessionId>,
        new: NewSchedule,
        runs: Runs,
    ) -> Result<Value, ErrorInfo> {
        let prompt = new.prompt.trim().to_string();
        let (when, next) = first_time(&new.when)?;
        if prompt.is_empty() {
            return Err(invalid("\"prompt\" must not be empty"));
        }
        let name = new
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| name_of(&prompt), name_of);
        let project = match &runs.project {
            Some(key) => Some(self.project(key).await?.0),
            None => None,
        };
        let id = self
            .write(move |db| {
                let count: i64 = db
                    .query_row("SELECT count(*) FROM schedules", [], |row| row.get(0))
                    .map_err(store_error)?;
                if count >= MOST as i64 {
                    return Err(invalid(format!(
                        "there are {MOST} schedules already; remove one first"
                    )));
                }
                let there = match thread {
                    Some(thread) => db
                        .query_row("SELECT 1 FROM sessions WHERE id = ?1", [thread.0], |_| {
                            Ok(())
                        })
                        .optional()
                        .map_err(store_error)?
                        .is_some(),
                    None => !new.same_thread,
                };
                if !there {
                    return Err(crate::unknown_thread());
                }
                db.execute(
                    "INSERT INTO schedules(name, prompt, timing, project_id, settings,
                                               session_id, enabled, next_at, created)
                         VALUES (?1, ?2, ?3,
                                 coalesce(?8, (SELECT project_id FROM sessions WHERE id = ?7)),
                                 coalesce(?9, (SELECT settings FROM thread_settings
                                               WHERE session_id = ?7)),
                                 CASE WHEN ?4 THEN ?7 END, 1, ?5, ?6)",
                    params![
                        name,
                        prompt,
                        when,
                        new.same_thread,
                        next,
                        Local::now().timestamp_millis(),
                        thread.map(|thread| thread.0),
                        project,
                        runs.settings,
                    ],
                )
                .map_err(store_error)?;
                Ok(db.last_insert_rowid())
            })
            .await?;
        self.schedule(id).await
    }

    pub(crate) async fn schedules(&self) -> Result<Vec<Value>, ErrorInfo> {
        self.read(Duration::from_secs(10), move |db| {
            let mut runs = db
                .prepare_cached(
                    "SELECT due, at, session_id, outcome, reason, ended FROM schedule_runs
                     WHERE schedule_id = ?1 ORDER BY id DESC LIMIT ?2",
                )
                .map_err(store_error)?;
            let mut schedules = db
                .prepare_cached(
                    "SELECT c.id, c.name, c.prompt, c.timing, p.key, c.session_id, c.enabled,
                            c.next_at, c.settings
                     FROM schedules c LEFT JOIN projects p ON p.id = c.project_id ORDER BY c.id",
                )
                .map_err(store_error)?;
            let rows = schedules
                .query_map([], |row| {
                    let id: i64 = row.get(0)?;
                    let runs: Vec<Value> = runs
                        .query_map(params![id, RUNS_SHOWN as i64], |run| {
                            Ok(json!({
                                "due": run.get::<_, i64>(0)?,
                                "at": run.get::<_, i64>(1)?,
                                "thread_id": run.get::<_, Option<i64>>(2)?,
                                "outcome": run.get::<_, String>(3)?,
                                "reason": run.get::<_, Option<String>>(4)?,
                                "ended": run.get::<_, Option<String>>(5)?,
                            }))
                        })?
                        .collect::<Result<_, _>>()?;
                    let settings: Value = row
                        .get::<_, Option<String>>(8)?
                        .and_then(|text| serde_json::from_str(&text).ok())
                        .unwrap_or_default();
                    Ok(json!({
                        "id": id,
                        "name": row.get::<_, String>(1)?,
                        "prompt": row.get::<_, String>(2)?,
                        "when": row.get::<_, String>(3)?,
                        "project": row.get::<_, Option<String>>(4)?,
                        // The thread every run continues; `null`: a new one each.
                        "thread_id": row.get::<_, Option<i64>>(5)?,
                        "enabled": row.get::<_, bool>(6)?,
                        "next_at": row.get::<_, Option<i64>>(7)?,
                        "provider": settings["provider"],
                        "model": settings["model"],
                        "mode": settings["mode"],
                        "runs": runs,
                    }))
                })
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }

    async fn schedule(&self, id: i64) -> Result<Value, ErrorInfo> {
        self.schedules()
            .await?
            .into_iter()
            .find(|schedule| schedule["id"] == id)
            .ok_or_else(|| invalid(format!("there is no schedule {id}")))
    }

    /// A schedule and the thread settings it keeps for its runs.
    async fn schedule_settings(&self, id: i64) -> Result<(Value, Value), ErrorInfo> {
        let schedule = self.schedule(id).await?;
        let settings = self
            .read(Duration::from_secs(5), move |db| {
                db.query_row(
                    "SELECT settings FROM schedules WHERE id = ?1",
                    [id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .map_err(store_error)
            })
            .await?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Ok((schedule, settings))
    }

    pub(crate) async fn remove_schedule(&self, id: i64) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            tx.execute("DELETE FROM schedule_runs WHERE schedule_id = ?1", [id])
                .map_err(store_error)?;
            let removed = tx
                .execute("DELETE FROM schedules WHERE id = ?1", [id])
                .map_err(store_error)?;
            tx.commit().map_err(store_error)?;
            match removed {
                0 => Err(invalid(format!("there is no schedule {id}"))),
                _ => Ok(()),
            }
        })
        .await
    }

    /// Turns a schedule on, from its next time on, or off.
    pub(crate) async fn enable_schedule(&self, id: i64, on: bool) -> Result<Value, ErrorInfo> {
        let schedule = self.schedule(id).await?;
        let when = schedule["when"].as_str().unwrap_or_default().to_string();
        let next = match on {
            true => Some(
                Timing::parse(&when)
                    .map_err(invalid)?
                    .next(Local::now())
                    .ok_or_else(|| invalid(format!("\"{when}\" is over")))?
                    .timestamp_millis(),
            ),
            false => None,
        };
        self.write(move |db| {
            db.execute(
                "UPDATE schedules SET enabled = ?1, next_at = ?2 WHERE id = ?3",
                params![on, next, id],
            )
            .map(|_| ())
            .map_err(store_error)
        })
        .await?;
        self.schedule(id).await
    }

    /// The schedules due at `now`, or the schedule `only` whether due or not.
    async fn due_schedules(&self, now: i64, only: Option<i64>) -> Result<Vec<Due>, ErrorInfo> {
        self.read(Duration::from_secs(10), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT c.id, c.name, c.prompt, c.timing, p.key, c.settings, c.session_id,
                            coalesce(c.next_at, ?1)
                     FROM schedules c LEFT JOIN projects p ON p.id = c.project_id
                     WHERE CASE WHEN ?2 IS NULL THEN c.enabled AND c.next_at <= ?1
                                ELSE c.id = ?2 END
                     ORDER BY c.next_at, c.id",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(params![now, only], |row| {
                    Ok(Due {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        prompt: row.get(2)?,
                        timing: row.get(3)?,
                        project: row.get(4)?,
                        settings: row.get(5)?,
                        thread: row.get(6)?,
                        due: row.get(7)?,
                    })
                })
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }

    /// Moves the schedule on from the time `due` to `next`; `false` when
    /// another server did, which then makes the run.
    async fn take_schedule(&self, id: i64, due: i64, next: Option<i64>) -> Result<bool, ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "UPDATE schedules SET next_at = ?1, enabled = ?1 IS NOT NULL
                 WHERE id = ?2 AND enabled AND next_at = ?3",
                params![next, id, due],
            )
            .map(|changed| changed == 1)
            .map_err(store_error)
        })
        .await
    }

    async fn last_run_thread(&self, id: i64) -> Result<Option<SessionId>, ErrorInfo> {
        self.read(Duration::from_secs(5), move |db| {
            db.query_row(
                "SELECT session_id FROM schedule_runs
                 WHERE schedule_id = ?1 AND session_id IS NOT NULL ORDER BY id DESC LIMIT 1",
                [id],
                |row| row.get(0).map(SessionId),
            )
            .optional()
            .map_err(store_error)
        })
        .await
    }

    async fn record_run(
        &self,
        id: i64,
        due: i64,
        thread: Option<SessionId>,
        outcome: &'static str,
        reason: Option<String>,
    ) -> Result<i64, ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "INSERT INTO schedule_runs(schedule_id, due, at, session_id, outcome, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    due,
                    Local::now().timestamp_millis(),
                    thread.map(|thread| thread.0),
                    outcome,
                    reason
                ],
            )
            .map_err(store_error)?;
            let run = db.last_insert_rowid();
            db.execute(
                "DELETE FROM schedule_runs WHERE schedule_id = ?1 AND id NOT IN
                    (SELECT id FROM schedule_runs WHERE schedule_id = ?1
                     ORDER BY id DESC LIMIT ?2)",
                params![id, RUNS_KEPT as i64],
            )
            .map(|_| run)
            .map_err(store_error)
        })
        .await
    }

    /// Notes that the run `run` could not start.
    async fn fail_run(&self, run: i64, reason: String) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "UPDATE schedule_runs SET outcome = 'failed', reason = ?1 WHERE id = ?2",
                params![reason, run],
            )
            .map(|_| ())
            .map_err(store_error)
        })
        .await
    }

    /// Keeps how the turn of the run in `thread` ended, if it was one's.
    pub(crate) async fn end_run(
        &self,
        thread: SessionId,
        ended: &'static str,
    ) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "UPDATE schedule_runs SET ended = ?1
                 WHERE id = (SELECT max(id) FROM schedule_runs
                             WHERE session_id = ?2 AND outcome IN ('started', 'late'))
                   AND ended IS NULL",
                params![ended, thread.0],
            )
            .map(|_| ())
            .map_err(store_error)
        })
        .await
    }

    /// Changes the fields of a schedule; `None` leaves one as it is.
    async fn update_schedule(&self, id: i64, change: Change) -> Result<Value, ErrorInfo> {
        let project = match &change.runs.project {
            Some(key) => Some(self.project(key).await?.0),
            None => None,
        };
        let (when, next) = change.when.unzip();
        self.write(move |db| {
            db.execute(
                "UPDATE schedules SET
                     name = coalesce(?1, name), prompt = coalesce(?2, prompt),
                     timing = coalesce(?3, timing),
                     next_at = CASE WHEN enabled THEN coalesce(?4, next_at) END,
                     project_id = coalesce(?5, project_id), settings = coalesce(?6, settings),
                     session_id = CASE WHEN ?7 THEN ?8 ELSE session_id END
                 WHERE id = ?9",
                params![
                    change.name,
                    change.prompt,
                    when,
                    next,
                    project,
                    change.runs.settings,
                    change.thread.is_some(),
                    change.thread.flatten().map(|thread| thread.0),
                    id
                ],
            )
            .map(|_| ())
            .map_err(store_error)
        })
        .await?;
        self.schedule(id).await
    }
}

/// What [`Store::update_schedule`] changes.
#[derive(Debug, Default)]
struct Change {
    name: Option<String>,
    prompt: Option<String>,
    when: Option<(String, i64)>,
    /// The thread every run continues, or none.
    thread: Option<Option<SessionId>>,
    runs: Runs,
}

impl Core {
    /// The `project`, `provider`, `model` and `mode` of `params` for a
    /// schedule that has the thread settings `kept`.
    async fn schedule_runs(&self, params: &Value, kept: Value) -> Result<Runs, ErrorInfo> {
        let text = |name: &str| match &params[name] {
            Value::Null => Ok(None),
            Value::String(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_string())),
            _ => Err(invalid(format!("\"{name}\" must be a string"))),
        };
        let project = text("project")?;
        if let Some(folder) = &project {
            if !std::path::Path::new(folder).is_dir() {
                return Err(invalid(format!("{folder} is not a folder")));
            }
        }
        let mut chosen: crate::ThreadChoice = match kept {
            Value::Null => Default::default(),
            kept => serde_json::from_value(kept)
                .map_err(|error| ErrorInfo::new("store", format!("thread settings: {error}")))?,
        };
        let before = chosen.clone();
        // Both `null` is the settings' own choice.
        if params.get("provider").is_some() || params.get("model").is_some() {
            let (provider, model) = (text("provider")?, text("model")?);
            if (&provider, &model) != (&chosen.provider, &chosen.model) {
                chosen.combo_target = None;
                chosen.effort = None;
            }
            (chosen.provider, chosen.model) = (provider, model);
            let settings = self.settings().await?;
            if chosen.provider.is_some() {
                self.client(&settings, &crate::Choice::of(&chosen, &settings.default))?;
            }
        }
        if let Some(mode) = text("mode")? {
            crate::turn::Mode::parse(&mode)
                .ok_or_else(|| invalid(format!("\"{mode}\" is no approval mode")))?;
            chosen.mode = Some(mode);
        }
        let settings = match chosen == before {
            true => None,
            false => Some(
                serde_json::to_string(&chosen)
                    .map_err(|error| ErrorInfo::new("internal", error.to_string()))?,
            ),
        };
        Ok(Runs { project, settings })
    }

    /// `schedule` with the state of its last run in place of how its turn
    /// ended: `running`, `waiting` for the person, `completed`, `length`,
    /// `cancelled` or `failed`.
    async fn schedule_view(&self, mut schedule: Value) -> Result<Value, ErrorInfo> {
        let mode = crate::turn::Mode::default().as_str();
        if schedule["mode"].is_null() {
            schedule["mode"] = json!(mode);
        }
        let Some(run) = schedule["runs"].get_mut(0) else {
            return Ok(schedule);
        };
        let Some(thread) = run["thread_id"].as_i64().map(SessionId) else {
            return Ok(schedule);
        };
        if !matches!(run["outcome"].as_str(), Some("started" | "late")) {
            return Ok(schedule);
        }
        let questions = self.store()?.waiting(thread).await?;
        let status = self.listed_status(thread, questions.as_deref())?;
        let state = match (status, run["ended"].is_null()) {
            (crate::ThreadStatus::Waiting, _) => json!("waiting"),
            (crate::ThreadStatus::Running, true) => json!("running"),
            // The server stopped under it.
            (crate::ThreadStatus::Idle, true) => json!("cancelled"),
            (_, false) => run["ended"].clone(),
        };
        run["state"] = state;
        Ok(schedule)
    }

    /// `schedule/update {id, ...}`: changes any of `when`, `prompt`, `name`,
    /// `project`, `provider` and `model`, `mode`, and `same_thread` with the
    /// `thread_id` it is to continue.
    async fn update_schedule(&self, id: i64, params: &Value) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        let (now, kept) = store.schedule_settings(id).await?;
        let text = |name: &str| match &params[name] {
            Value::Null => Ok(None),
            Value::String(text) if !text.trim().is_empty() => Ok(Some(text.trim().to_string())),
            Value::String(_) => Err(invalid(format!("\"{name}\" must not be empty"))),
            _ => Err(invalid(format!("\"{name}\" must be a string"))),
        };
        let when = match text("when")? {
            Some(when) if Some(when.as_str()) != now["when"].as_str() => Some(first_time(&when)?),
            _ => None,
        };
        let prompt = text("prompt")?;
        let unnamed = now["name"].as_str() == now["prompt"].as_str().map(name_of).as_deref();
        let name = match text("name")? {
            Some(name) => Some(name_of(&name)),
            None => prompt.as_deref().filter(|_| unnamed).map(name_of),
        };
        let thread = match &params["same_thread"] {
            Value::Null => None,
            Value::Bool(false) => Some(None),
            Value::Bool(true) => {
                let thread = params["thread_id"]
                    .as_i64()
                    .map(SessionId)
                    .ok_or_else(|| invalid("\"thread_id\" must be a number"))?;
                if !store.session_exists(thread).await? {
                    return Err(crate::unknown_thread());
                }
                Some(Some(thread))
            }
            _ => return Err(invalid("\"same_thread\" must be true or false")),
        };
        let change = Change {
            name,
            prompt,
            when,
            thread,
            runs: self.schedule_runs(params, kept).await?,
        };
        store.update_schedule(id, change).await
    }

    /// Starts the runs that are due, each as a turn no connection asked
    /// for. Runs missed while no server ran are made up for by one, unless
    /// they are [`MISSED_DAYS`] old. Gives how many turns started.
    pub async fn run_due_schedules(self: &Arc<Self>) -> Result<usize, ErrorInfo> {
        let store = self.store()?;
        let now = Local::now();
        let mut started = 0;
        for due in store.due_schedules(now.timestamp_millis(), None).await? {
            let next = Timing::parse(&due.timing)
                .ok()
                .and_then(|timing| timing.next(now))
                .map(|next| next.timestamp_millis());
            if !store.take_schedule(due.id, due.due, next).await? {
                continue;
            }
            let late = now.timestamp_millis() - due.due;
            if late > TimeDelta::days(MISSED_DAYS).num_milliseconds() {
                let reason = format!("missed more than {MISSED_DAYS} days ago");
                store
                    .record_run(due.id, due.due, None, "skipped", Some(reason))
                    .await?;
                continue;
            }
            let outcome = if late > LATE_MS { "late" } else { "started" };
            started += usize::from(self.run_schedule(&due, outcome).await?.is_some());
        }
        Ok(started)
    }

    /// Makes one run of `due` and records it; the thread it runs in, or
    /// `None` when it did not start.
    async fn run_schedule(
        self: &Arc<Self>,
        due: &Due,
        outcome: &'static str,
    ) -> Result<Option<SessionId>, ErrorInfo> {
        let store = self.store()?;
        let before = match due.thread {
            Some(thread) => Some(SessionId(thread)),
            None => store.last_run_thread(due.id).await?,
        };
        if before.is_some_and(|thread| self.turn_running(thread)) {
            let reason = "the turn before it has not ended".to_string();
            store
                .record_run(due.id, due.due, before, "skipped", Some(reason))
                .await?;
            return Ok(None);
        }
        let thread = match self.run_thread(due).await {
            Ok(thread) => thread,
            Err(error) => {
                store
                    .record_run(due.id, due.due, None, "failed", Some(error.message))
                    .await?;
                return Ok(None);
            }
        };
        // Kept before the turn starts, which may end at once.
        let run = store
            .record_run(due.id, due.due, Some(thread), outcome, None)
            .await?;
        match self.start_run(thread, due).await {
            Ok(()) => Ok(Some(thread)),
            Err(error) => {
                store.fail_run(run, error.message).await?;
                Ok(None)
            }
        }
    }

    async fn run_thread(&self, due: &Due) -> Result<SessionId, ErrorInfo> {
        let store = self.store()?;
        Ok(match due.thread {
            Some(thread) => SessionId(thread),
            None => {
                let project = match &due.project {
                    Some(key) => Some(store.project(key).await?),
                    None => None,
                };
                let thread = store.start_session(project, &due.name).await?;
                if let Some(settings) = &due.settings {
                    store.set_thread_settings(thread, settings.clone()).await?;
                }
                let _ = self.activity.send((
                    thread,
                    Activity::Changed(ThreadChange::Created { from: None }),
                ));
                thread
            }
        })
    }

    async fn start_run(self: &Arc<Self>, thread: SessionId, due: &Due) -> Result<(), ErrorInfo> {
        let store = self.store()?;
        let (id, _) = self.add_to_queue(thread, due.prompt.clone(), None).await?;
        // Still queued: it could not be sent. Asking again tells why.
        let waits = |queue: Vec<crate::store::Queued>| queue.iter().any(|one| one.queue_id == id);
        if waits(store.queue(thread).await?) && !self.turn_running(thread) {
            if let Err(error) = self.start_queue(thread).await {
                store.delete_queued(thread, id).await?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// `schedule/list`.
    pub async fn list_schedules(&self) -> Result<Value, ErrorInfo> {
        let mut schedules = Vec::new();
        for schedule in self.store()?.schedules().await? {
            schedules.push(self.schedule_view(schedule).await?);
        }
        Ok(json!({ "schedules": schedules }))
    }

    /// `schedule/add {when, prompt, thread_id?, name?, same_thread?,
    /// project?, provider?, model?, mode?}`: what is not given is taken from
    /// the thread, when one is.
    pub async fn add_schedule(
        &self,
        thread: Option<SessionId>,
        params: &Value,
    ) -> Result<Value, ErrorInfo> {
        let new = NewSchedule::deserialize(params).map_err(|error| invalid(error.to_string()))?;
        let store = self.store()?;
        let kept = match thread {
            Some(thread) => store.thread_settings(thread).await?,
            None => None,
        };
        let kept = kept.and_then(|text| serde_json::from_str(&text).ok());
        let runs = self.schedule_runs(params, kept.unwrap_or_default()).await?;
        let added = store.insert_schedule(thread, new, runs).await?;
        self.schedule_view(added).await
    }

    /// `schedule/remove`, `schedule/enable`, `schedule/update` and
    /// `schedule/run`, each with the `id` of a schedule.
    pub async fn change_schedule(
        self: &Arc<Self>,
        method: &str,
        params: &Value,
    ) -> Result<Value, ErrorInfo> {
        let id = params["id"]
            .as_i64()
            .ok_or_else(|| invalid("\"id\" must be a number"))?;
        let store = self.store()?;
        let schedule = match method {
            "schedule/remove" => {
                store.remove_schedule(id).await?;
                return Ok(json!({ "removed": id }));
            }
            "schedule/update" => self.update_schedule(id, params).await?,
            "schedule/enable" => {
                let on = params["enabled"]
                    .as_bool()
                    .ok_or_else(|| invalid("\"enabled\" must be true or false"))?;
                store.enable_schedule(id, on).await?
            }
            _ => {
                let now = Local::now().timestamp_millis();
                let mut due = store
                    .due_schedules(now, Some(id))
                    .await?
                    .pop()
                    .ok_or_else(|| invalid(format!("there is no schedule {id}")))?;
                due.due = now;
                self.run_schedule(&due, "started").await?;
                store.schedule(id).await?
            }
        };
        self.schedule_view(schedule).await
    }
}

pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: SCHEDULE.into(),
        description: "Work with prompts that run by themselves at set times: list them, add \
            one, or pause, resume or remove one by its id. Use it when the person asks for \
            something later or again and again. A run starts a turn in a new thread of this \
            project, with this thread's model and approval mode, or in this thread with \
            same_thread; it sees nothing of this conversation in a new thread, so the prompt \
            must say everything. when is five cron fields (minute hour day month weekday) or \
            one time as YYYY-MM-DD HH:MM, in this computer's time zone. Runs start only while \
            inocode's server runs."
            .into(),
        parameters: json!({
            "type": "object",
            "required": ["action"],
            "properties": {
                "action": {"type": "string", "enum": ["list", "add", "pause", "resume", "remove"]},
                "id": {"type": "integer"},
                "name": {"type": "string"},
                "prompt": {"type": "string"},
                "when": {"type": "string"},
                "same_thread": {"type": "boolean"}
            }
        }),
    }
}

fn action(arguments: &str) -> Option<String> {
    let arguments: Value = serde_json::from_str(arguments).ok()?;
    arguments["action"].as_str().map(str::to_string)
}

/// Whether the call changes the schedules.
pub(crate) fn changes(name: &str, arguments: &str) -> bool {
    name == SCHEDULE && action(arguments).as_deref() != Some("list")
}

/// Whether the call sets up runs nobody will start.
pub(crate) fn sets_up(name: &str, arguments: &str) -> bool {
    name == SCHEDULE && matches!(action(arguments).as_deref(), Some("add" | "resume"))
}

pub(crate) async fn run(
    context: &crate::agent_tools::Context<'_>,
    arguments: &str,
) -> Result<String, String> {
    let given: Value =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let id = || given["id"].as_i64().ok_or("give the id of the schedule");
    let store = context.store;
    let result = match given["action"].as_str() {
        Some("list") => store.schedules().await.map(|all| json!(all)),
        Some("add") => {
            let new = NewSchedule::deserialize(&given)
                .map_err(|error| format!("invalid arguments: {error}"))?;
            store.add_schedule(context.session, new).await
        }
        Some("pause") => store.enable_schedule(id()?, false).await,
        Some("resume") => store.enable_schedule(id()?, true).await,
        Some("remove") => {
            let id = id()?;
            store
                .remove_schedule(id)
                .await
                .map(|()| json!({ "removed": id }))
        }
        _ => return Err("action is list, add, pause, resume or remove".into()),
    };
    let mut result = result.map_err(|error| error.message)?;
    match &mut result {
        Value::Array(all) => all.iter_mut().for_each(readable),
        one => readable(one),
    }
    Ok(result.to_string())
}

/// Writes the times of a schedule as the model can read them.
fn readable(schedule: &mut Value) {
    let write = |value: &mut Value| {
        let at = value
            .as_i64()
            .and_then(|at| Local.timestamp_millis_opt(at).single());
        if let Some(at) = at {
            *value = json!(at.format("%Y-%m-%d %H:%M %a").to_string());
        }
    };
    if let Some(next) = schedule.get_mut("next_at") {
        write(next);
    }
    for run in schedule
        .get_mut("runs")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        for name in ["due", "at"] {
            write(&mut run[name]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Local> {
        local(NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").expect("time")).expect("local")
    }

    #[test]
    fn a_command_gives_the_times_before_the_prompt() {
        for (text, when, prompt) in [
            (
                "0 9 * * 1-5 sum up\nthe mail",
                "0 9 * * 1-5",
                "sum up\nthe mail",
            ),
            ("\"0 9 * * 1-5\" sum up", "0 9 * * 1-5", "sum up"),
            ("2027-01-05 09:00 sum up", "2027-01-05 09:00", "sum up"),
            ("soon", "soon", ""),
        ] {
            assert_eq!(
                split(text),
                (when.to_string(), prompt.to_string()),
                "{text}"
            );
        }
    }

    #[test]
    fn the_next_time_follows_the_cron_fields() {
        for (when, after, next) in [
            ("0 9 * * *", "2026-12-30 08:59", "2026-12-30 09:00"),
            ("0 9 * * *", "2026-12-30 09:00", "2026-12-31 09:00"),
            ("*/15 * * * *", "2026-12-30 23:46", "2026-12-31 00:00"),
            // Wednesday the 30th; Friday is the 1st.
            ("30 8 * * 1-5", "2027-01-01 08:30", "2027-01-04 08:30"),
            ("0 0 1 * *", "2026-12-30 12:00", "2027-01-01 00:00"),
            ("0 12 * * 7", "2026-12-30 12:00", "2027-01-03 12:00"),
            ("0 0 13 * 5", "2026-12-30 12:00", "2027-01-01 00:00"),
            ("5/20 6,18 * * *", "2026-12-30 06:25", "2026-12-30 06:45"),
            ("0 0 29 2 *", "2026-12-30 12:00", "2028-02-29 00:00"),
            ("2027-01-05 09:30", "2026-12-30 12:00", "2027-01-05 09:30"),
        ] {
            let timing = Timing::parse(when).expect(when);
            assert_eq!(
                timing.next(at(after)),
                Some(at(next)),
                "{when} after {after}"
            );
        }
        let past = Timing::parse("2026-01-01 00:00").expect("once");
        assert_eq!(past.next(at("2026-12-30 12:00")), None);
        let never = Timing::parse("0 0 31 2 *").expect("fields");
        assert_eq!(never.next(at("2026-12-30 12:00")), None);
        for wrong in [
            "",
            "9:00",
            "60 * * * *",
            "* * * *",
            "5-1 * * * *",
            "*/0 * * * *",
            "a * * * *",
        ] {
            assert!(Timing::parse(wrong).is_err(), "{wrong}");
        }
    }
    #[tokio::test]
    async fn runs_missed_while_no_server_ran_are_made_up_for_once() {
        let dir = crate::test_output::tempdir().expect("dir");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let thread = store.start_session(None, "").await.expect("thread");
        let add = |when: &str| {
            store.add_schedule(
                thread,
                NewSchedule {
                    prompt: "look".into(),
                    when: when.into(),
                    ..Default::default()
                },
            )
        };
        add("0 * * * *").await.expect("hourly");
        add("30 * * * *").await.expect("hourly");
        assert_eq!(add("soon").await.unwrap_err().code, "invalid_params");
        assert!(add("2020-01-01 00:00").await.is_err());
        let now = Local::now().timestamp_millis();
        let day = TimeDelta::days(1).num_milliseconds();
        for (id, days) in [(1, 3), (2, 8)] {
            store
                .write(move |db| {
                    db.execute(
                        "UPDATE schedules SET next_at = ?1 WHERE id = ?2",
                        [now - days * day, id],
                    )
                    .map_err(store_error)
                })
                .await
                .expect("missed");
        }
        let core = Arc::new(Core::new().with_store(store.clone()));
        core.run_due_schedules().await.expect("due");
        assert_eq!(core.run_due_schedules().await.expect("nothing left"), 0);
        let all = store.schedules().await.expect("schedules");
        let only_run = |index: usize| {
            let runs = all[index]["runs"].as_array().expect("runs");
            assert_eq!(runs.len(), 1, "{all:?}");
            runs[0]["outcome"].clone()
        };
        assert_ne!(only_run(0), "skipped");
        assert_eq!(only_run(1), "skipped");
        assert!(all[0]["next_at"].as_i64().expect("next") > now);
    }
}
