//! What the stats screen shows beside the per-model figures of
//! `usage_log`: the figures by day and by turn, how much of an account's
//! usage windows the tokens took, what given tokens would take, and the
//! same learned from Codex's history. Design: docs/evidence/stats.md.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::store::{store_error, SessionId, Store};
use crate::usage_log::{self, Row};
use crate::ErrorInfo;

/// Where a seen window comes from: a provider's answer, or Codex's history.
const LIVE: &str = "live";
const SEEDED: &str = "codex-history";
/// The provider, account and request purpose Codex's history is kept under;
/// its requests have the outcome `imported`, so no speed is read from them.
const CODEX: &str = "codex";
const IMPORTED: &str = "imported";
/// A reset time that moved by more than this means the window started over.
const RESET_SLACK_MS: i64 = 10 * 60_000;
/// Intervals with one model alone needed before its share of the windows
/// is told.
const MIN_INTERVALS: usize = 8;
/// Days the shares of the windows are learned from, at least.
const RATE_DAYS: i64 = 30;
const DAY_MS: i64 = 86_400_000;

/// The usage windows of one account as seen at one time, in percent used.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Snapshot {
    pub at: i64,
    pub provider: String,
    pub account: String,
    pub short: Option<f64>,
    pub short_reset: Option<i64>,
    pub weekly: Option<f64>,
    pub weekly_reset: Option<i64>,
}

fn insert_snapshot(db: &Connection, snapshot: &Snapshot, source: &str) -> Result<(), ErrorInfo> {
    db.execute(
        "INSERT INTO usage_snapshots(at, provider, account, short, short_reset, weekly,
                                     weekly_reset, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            snapshot.at,
            snapshot.provider,
            snapshot.account,
            snapshot.short,
            snapshot.short_reset,
            snapshot.weekly,
            snapshot.weekly_reset,
            source
        ],
    )
    .map(drop)
    .map_err(store_error)
}

impl Store {
    /// Keeps the windows a provider's answer showed.
    pub(crate) async fn record_snapshot(&self, snapshot: Snapshot) -> Result<(), ErrorInfo> {
        self.write(move |db| insert_snapshot(db, &snapshot, LIVE))
            .await
    }

    /// The windows seen since `since`, per account in time order.
    async fn snapshots(&self, since: i64) -> Result<Vec<Snapshot>, ErrorInfo> {
        self.read(Duration::from_secs(30), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT at, provider, account, short, short_reset, weekly, weekly_reset
                     FROM usage_snapshots WHERE at >= ?1 ORDER BY provider, account, at, id",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map([since], |row| {
                    Ok(Snapshot {
                        at: row.get(0)?,
                        provider: row.get(1)?,
                        account: row.get(2)?,
                        short: row.get(3)?,
                        short_reset: row.get(4)?,
                        weekly: row.get(5)?,
                        weekly_reset: row.get(6)?,
                    })
                })
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// The person's messages of `session`, as `(seq, created)` in order:
    /// where its turns begin.
    pub(crate) async fn person_messages(
        &self,
        session: SessionId,
    ) -> Result<Vec<(i64, i64)>, ErrorInfo> {
        self.read(Duration::from_secs(30), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT seq, created FROM messages
                     WHERE session_id = ?1 AND role = 'user'
                       AND json_extract(body, '$.body.from') = 'person'
                     ORDER BY seq",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map([session.0], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// Replaces what an earlier seed from Codex's history stored with
    /// `requests` and `snapshots`.
    async fn replace_seed(
        &self,
        requests: Vec<Row>,
        snapshots: Vec<Snapshot>,
    ) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            tx.execute(
                "DELETE FROM requests WHERE purpose = ?1 AND outcome = ?2",
                params![CODEX, IMPORTED],
            )
            .map_err(store_error)?;
            tx.execute("DELETE FROM usage_snapshots WHERE source = ?1", [SEEDED])
                .map_err(store_error)?;
            for row in &requests {
                tx.execute(
                    "INSERT INTO requests(at, session_id, purpose, provider, model, input,
                                          output, cached, first_output_ms, duration_ms, outcome)
                     VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, NULL, 0, ?8)",
                    params![
                        row.at,
                        CODEX,
                        row.provider,
                        row.model,
                        row.input,
                        row.output,
                        row.cached,
                        IMPORTED
                    ],
                )
                .map_err(store_error)?;
            }
            for snapshot in &snapshots {
                insert_snapshot(&tx, snapshot, SEEDED)?;
            }
            tx.commit().map_err(store_error)
        })
        .await
    }
}

/// Tokens of one kind of request, split as the windows count them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Tokens {
    uncached: f64,
    cached: f64,
    output: f64,
}

impl Tokens {
    fn of(row: &Row) -> Self {
        let input = row.input.unwrap_or(0).max(0) as f64;
        let cached = row.cached.unwrap_or(0).max(0) as f64;
        Self {
            uncached: (input - cached).max(0.0),
            cached,
            output: row.output.unwrap_or(0).max(0) as f64,
        }
    }

    fn add(&mut self, other: Self) {
        self.uncached += other.uncached;
        self.cached += other.cached;
        self.output += other.output;
    }

    fn total(self) -> f64 {
        self.uncached + self.cached + self.output
    }

    fn millions(self) -> [f64; 3] {
        [self.uncached / 1e6, self.cached / 1e6, self.output / 1e6]
    }
}

/// The two windows: the short one (five hours) and the weekly one.
#[derive(Debug, Clone, Copy)]
enum Window {
    Short,
    Weekly,
}

const WINDOWS: [Window; 2] = [Window::Short, Window::Weekly];

/// The time between two sightings of one account's windows: how much each
/// window rose and the tokens of the requests that ended in it, per model.
#[derive(Debug, Clone, PartialEq)]
struct Interval {
    end: i64,
    short: Option<f64>,
    weekly: Option<f64>,
    models: BTreeMap<String, Tokens>,
}

impl Interval {
    fn rise(&self, window: Window) -> Option<f64> {
        match window {
            Window::Short => self.short,
            Window::Weekly => self.weekly,
        }
    }

    fn total(&self) -> f64 {
        self.models.values().map(|tokens| tokens.total()).sum()
    }

    /// The rise of `window` per model, by its share of the tokens; `None`
    /// for a rise when no request of this device ended in the interval.
    fn shares(&self, window: Window) -> Option<Vec<(&str, f64)>> {
        let rise = self.rise(window)?;
        let total = self.total();
        (total > 0.0).then(|| {
            self.models
                .iter()
                .map(|(model, tokens)| (model.as_str(), rise * tokens.total() / total))
                .collect()
        })
    }
}

/// How much a window rose from `a` to `b`; `None` when it started over in
/// between or either is unknown.
fn rise(a: Option<f64>, a_reset: Option<i64>, b: Option<f64>, b_reset: Option<i64>) -> Option<f64> {
    let (a, b) = (a?, b?);
    if let (Some(x), Some(y)) = (a_reset, b_reset) {
        if (y - x).abs() > RESET_SLACK_MS {
            return None;
        }
    }
    (b >= a).then_some(b - a)
}

/// The intervals between the sightings of each account. A request counts in
/// the interval its answer ended in: a provider reports the windows with an
/// answer's head, before that answer's tokens are counted.
fn intervals(snapshots: &[Snapshot], rows: &[Row]) -> Vec<Interval> {
    let mut ends: BTreeMap<&str, Vec<(i64, &Row)>> = BTreeMap::new();
    for row in rows {
        ends.entry(row.provider.as_str())
            .or_default()
            .push((row.at + row.duration_ms.max(0), row));
    }
    for list in ends.values_mut() {
        list.sort_by_key(|(end, _)| *end);
    }
    let mut out = Vec::new();
    for pair in snapshots.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.provider != b.provider || a.account != b.account {
            continue;
        }
        let short = rise(a.short, a.short_reset, b.short, b.short_reset);
        let weekly = rise(a.weekly, a.weekly_reset, b.weekly, b.weekly_reset);
        if short.is_none() && weekly.is_none() {
            continue;
        }
        let mut models: BTreeMap<String, Tokens> = BTreeMap::new();
        if let Some(list) = ends.get(a.provider.as_str()) {
            let from = list.partition_point(|(end, _)| *end < a.at);
            for (end, row) in &list[from..] {
                if *end >= b.at {
                    break;
                }
                models
                    .entry(row.model.clone())
                    .or_default()
                    .add(Tokens::of(row));
            }
        }
        out.push(Interval {
            end: b.at,
            short,
            weekly,
            models,
        });
    }
    out
}

/// Non-negative least squares of `y ≈ x · rates` over three unknowns: the
/// best of the solutions on every subset of them that has no negative rate.
fn fit(points: &[([f64; 3], f64)]) -> Option<[f64; 3]> {
    let mut best: Option<([f64; 3], f64)> = None;
    for mask in 1u8..8 {
        let used: Vec<usize> = (0..3).filter(|i| mask & (1 << i) != 0).collect();
        let n = used.len();
        let mut a = vec![vec![0.0; n + 1]; n];
        for (x, y) in points {
            for (r, &i) in used.iter().enumerate() {
                for (c, &j) in used.iter().enumerate() {
                    a[r][c] += x[i] * x[j];
                }
                a[r][n] += x[i] * y;
            }
        }
        let Some(solved) = solve(a) else { continue };
        if solved.iter().any(|rate| *rate < 0.0) {
            continue;
        }
        let mut rates = [0.0; 3];
        for (k, &i) in used.iter().enumerate() {
            rates[i] = solved[k];
        }
        let error: f64 = points
            .iter()
            .map(|(x, y)| {
                let guess: f64 = (0..3).map(|i| x[i] * rates[i]).sum();
                (guess - y).powi(2)
            })
            .sum();
        if best.as_ref().is_none_or(|(_, least)| error < *least) {
            best = Some((rates, error));
        }
    }
    best.map(|(rates, _)| rates)
}

/// Gaussian elimination of an augmented square system; `None` when it is
/// singular.
fn solve(mut a: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let n = a.len();
    for column in 0..n {
        let pivot =
            (column..n).max_by(|&x, &y| a[x][column].abs().total_cmp(&a[y][column].abs()))?;
        if a[pivot][column].abs() < 1e-12 {
            return None;
        }
        a.swap(column, pivot);
        for row in 0..n {
            if row != column {
                let factor = a[row][column] / a[column][column];
                for k in column..=n {
                    a[row][k] -= factor * a[column][k];
                }
            }
        }
    }
    Some((0..n).map(|i| a[i][n] / a[i][i]).collect())
}

/// Percent of each window per million tokens of a model, by kind
/// (uncached input, cached input, output); `None` for a window with too
/// little to learn from.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Rates {
    short: Option<[f64; 3]>,
    weekly: Option<[f64; 3]>,
}

impl Rates {
    fn of(&self, window: Window) -> Option<[f64; 3]> {
        match window {
            Window::Short => self.short,
            Window::Weekly => self.weekly,
        }
    }
}

type Points = [Vec<([f64; 3], f64)>; 2];

/// The rates of each model, learned from the intervals in which it alone
/// was used.
fn rates(intervals: &[Interval]) -> BTreeMap<String, Rates> {
    let mut points: BTreeMap<&str, Points> = BTreeMap::new();
    for interval in intervals {
        let mut models = interval.models.iter();
        let (Some((model, tokens)), None) = (models.next(), models.next()) else {
            continue;
        };
        if tokens.total() <= 0.0 {
            continue;
        }
        for (slot, window) in WINDOWS.iter().enumerate() {
            if let Some(rise) = interval.rise(*window) {
                points.entry(model).or_default()[slot].push((tokens.millions(), rise));
            }
        }
    }
    points
        .into_iter()
        .map(|(model, [short, weekly])| {
            let learned = |points: &[([f64; 3], f64)]| {
                let risen: f64 = points.iter().map(|(_, rise)| rise).sum();
                (points.len() >= MIN_INTERVALS && risen > 0.0)
                    .then(|| fit(points))
                    .flatten()
            };
            (
                model.to_string(),
                Rates {
                    short: learned(&short),
                    weekly: learned(&weekly),
                },
            )
        })
        .collect()
}

/// The rows with the provider of each model made the one it was used on
/// most, so one model is one line whatever provider served it.
fn by_model(mut rows: Vec<Row>) -> Vec<Row> {
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for row in &rows {
        *counts
            .entry((row.model.clone(), row.provider.clone()))
            .or_default() += 1;
    }
    let mut chosen: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for ((model, provider), count) in counts {
        let slot = chosen.entry(model).or_insert((0, String::new()));
        if count > slot.0 {
            *slot = (count, provider);
        }
    }
    for row in &mut rows {
        if let Some((_, provider)) = chosen.get(&row.model) {
            row.provider = provider.clone();
        }
    }
    rows
}

fn round(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// The local date of `at_ms` in the time zone `offset` minutes ahead of
/// UTC, as `YYYY-MM-DD`.
fn date_of(at_ms: i64, offset_minutes: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at_ms + offset_minutes * 60_000)
        .map(|time| time.date_naive().format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// The time zone of the request, else the server's: hours and days are the
/// person's.
fn offset(params: &Value) -> Result<i64, ErrorInfo> {
    match params.get("utc_offset_minutes") {
        None | Some(Value::Null) => {
            Ok(i64::from(chrono::Local::now().offset().local_minus_utc()) / 60)
        }
        Some(value) => value
            .as_i64()
            .filter(|offset| (-720..=840).contains(offset))
            .ok_or_else(|| {
                ErrorInfo::new(
                    "invalid_params",
                    "\"utc_offset_minutes\" must be from -720 to 840",
                )
            }),
    }
}

fn days(params: &Value, default: i64) -> Result<i64, ErrorInfo> {
    match params.get("days") {
        None | Some(Value::Null) => Ok(default),
        Some(value) => value
            .as_i64()
            .filter(|days| (1..=3_650).contains(days))
            .ok_or_else(|| ErrorInfo::new("invalid_params", "\"days\" must be from 1 to 3650")),
    }
}

fn optional_text<'a>(params: &'a Value, name: &str) -> Option<&'a str> {
    params
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn percents(short: Option<f64>, weekly: Option<f64>) -> Value {
    json!({ "primaryPercent": short.map(round), "secondaryPercent": weekly.map(round) })
}

/// What a model's tokens take of the windows by its rates.
fn taken(rates: &Rates, tokens: Tokens) -> (Option<f64>, Option<f64>) {
    let by = |window: Window| {
        rates.of(window).map(|rate| {
            let x = tokens.millions();
            (0..3).map(|i| x[i] * rate[i]).sum::<f64>()
        })
    };
    (by(Window::Short), by(Window::Weekly))
}

/// The figures the stats screen reads, from what the store holds.
struct Figures {
    rows: Vec<Row>,
    intervals: Vec<Interval>,
    rates: BTreeMap<String, Rates>,
}

impl crate::Core {
    async fn figures(&self, since: i64) -> Result<Figures, ErrorInfo> {
        let store = self.store()?;
        let learn_from = since.min(crate::store::now() - RATE_DAYS * DAY_MS);
        let rows = store.request_rows(learn_from, None).await?;
        let snapshots = store.snapshots(learn_from).await?;
        let all = intervals(&snapshots, &rows);
        let rates = rates(&all);
        Ok(Figures {
            rows: by_model(rows.into_iter().filter(|row| row.at >= since).collect()),
            intervals: all
                .into_iter()
                .filter(|interval| interval.end >= since)
                .collect(),
            rates,
        })
    }

    /// `stats/summary {days?, model?, provider?}`: per model, its tokens and
    /// speed, how much of the windows it took and takes per million tokens.
    pub async fn stats_summary(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let days = days(params, 30)?;
        let offset = offset(params)?;
        let since = crate::store::now() - days * DAY_MS;
        let figures = self.figures(since).await?;
        let mut used: BTreeMap<String, [f64; 2]> = BTreeMap::new();
        let mut elsewhere = [0.0; 2];
        let mut any = false;
        for interval in &figures.intervals {
            for (slot, window) in WINDOWS.iter().enumerate() {
                if interval.rise(*window).is_some() {
                    any = true;
                }
                match interval.shares(*window) {
                    Some(shares) => {
                        for (model, share) in shares {
                            used.entry(model.to_string()).or_default()[slot] += share;
                        }
                    }
                    None => elsewhere[slot] += interval.rise(*window).unwrap_or(0.0),
                }
            }
        }
        let model = optional_text(params, "model");
        let provider = optional_text(params, "provider");
        let models: Vec<Value> = usage_log::summarize(figures.rows, offset)
            .into_iter()
            .filter(|stats| model.is_none_or(|model| stats.model == model))
            .filter(|stats| provider.is_none_or(|provider| stats.provider == provider))
            .map(|stats| {
                let rates = figures.rates.get(&stats.model).copied().unwrap_or_default();
                let per_million = |kind: usize| {
                    let rate = |window: Window| rates.of(window).map(|rate| rate[kind]);
                    percents(rate(Window::Short), rate(Window::Weekly))
                };
                let quota = used.get(&stats.model);
                json!({
                    "model": stats.model,
                    "provider": stats.provider,
                    "requests": stats.requests,
                    "tokens": {
                        "uncachedInput": stats.input.saturating_sub(stats.cached),
                        "cachedInput": stats.cached,
                        "output": stats.output,
                    },
                    "quotaUsed": quota.map(|[short, weekly]| percents(Some(*short), Some(*weekly))),
                    "quotaPerMillion": rates.short.map(|_| json!({
                        "uncachedInput": per_million(0),
                        "cachedInput": per_million(1),
                        "output": per_million(2),
                    })),
                    "avgTokensPerSecond": stats.tokens_per_second.map(round),
                    "insufficient": rates.short.is_none(),
                })
            })
            .collect();
        Ok(json!({
            "days": days,
            "models": models,
            "quotaIsUpperBound": any,
            "usedElsewhere": any.then(|| percents(Some(elsewhere[0]), Some(elsewhere[1]))),
        }))
    }

    /// `stats/hourly {days?, model?}`: per model, the speed by hour of the
    /// day.
    pub async fn stats_hourly(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let days = days(params, 30)?;
        let offset = offset(params)?;
        let store = self.store()?;
        let rows = store
            .request_rows(crate::store::now() - days * DAY_MS, None)
            .await?;
        let model = optional_text(params, "model");
        let series: Vec<Value> = usage_log::summarize(by_model(rows), offset)
            .into_iter()
            .filter(|stats| model.is_none_or(|model| stats.model == model))
            .map(|stats| {
                let hours: Vec<Value> = (0..24u8)
                    .map(|hour| {
                        let found = stats.by_hour.iter().find(|stats| stats.hour == hour);
                        json!({
                            "hour": hour,
                            "avgTokensPerSecond": found.and_then(|found| found.tokens_per_second).map(round),
                            "samples": found.map_or(0, |found| found.requests),
                        })
                    })
                    .collect();
                json!({ "model": stats.model, "provider": stats.provider, "hours": hours })
            })
            .collect();
        Ok(json!({ "series": series }))
    }

    /// `stats/daily {days?}`: each of the last days, its totals and per
    /// model its tokens, speed and share of the windows.
    pub async fn stats_daily(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let days = days(params, 14)?;
        let offset = offset(params)?;
        let now = crate::store::now();
        let figures = self.figures(now - days * DAY_MS).await?;
        let mut by_day: BTreeMap<String, Vec<Row>> = BTreeMap::new();
        for row in figures.rows {
            by_day.entry(date_of(row.at, offset)).or_default().push(row);
        }
        let mut quota: BTreeMap<String, BTreeMap<String, [f64; 2]>> = BTreeMap::new();
        let mut totals: BTreeMap<String, [f64; 2]> = BTreeMap::new();
        for interval in &figures.intervals {
            let date = date_of(interval.end, offset);
            for (slot, window) in WINDOWS.iter().enumerate() {
                totals.entry(date.clone()).or_default()[slot] +=
                    interval.rise(*window).unwrap_or(0.0);
                for (model, share) in interval.shares(*window).unwrap_or_default() {
                    quota
                        .entry(date.clone())
                        .or_default()
                        .entry(model.to_string())
                        .or_default()[slot] += share;
                }
            }
        }
        let list: Vec<Value> = (0..days)
            .rev()
            .map(|back| {
                let date = date_of(now - back * DAY_MS, offset);
                let models = usage_log::summarize(by_day.remove(&date).unwrap_or_default(), offset);
                let of_day = quota.get(&date);
                let parts: Vec<Value> = models
                    .iter()
                    .map(|stats| {
                        let taken = of_day.and_then(|models| models.get(&stats.model));
                        json!({
                            "model": stats.model,
                            "provider": stats.provider,
                            "requests": stats.requests,
                            "tokens": stats.input + stats.output,
                            "avgTokensPerSecond": stats.tokens_per_second.map(round),
                            "quotaPrimaryPercent": taken.map(|taken| round(taken[0])),
                            "quotaSecondaryPercent": taken.map(|taken| round(taken[1])),
                        })
                    })
                    .collect();
                let total = totals.get(&date);
                json!({
                    "date": date,
                    "requests": models.iter().map(|stats| stats.requests).sum::<u64>(),
                    "tokens": models.iter().map(|stats| stats.input + stats.output).sum::<u64>(),
                    "quotaPrimaryPercent": total.map(|total| round(total[0])),
                    "quotaSecondaryPercent": total.map(|total| round(total[1])),
                    "models": parts,
                })
            })
            .collect();
        Ok(json!({ "days": list }))
    }

    /// `stats/turns {threadId, limit?}`: the latest turns of a thread, oldest
    /// first, with their requests and speed.
    pub async fn stats_turns(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let thread = crate::team::thread_param(params)?;
        let limit = crate::team::limit(params, 30)?;
        let store = self.store()?;
        let starts = store.person_messages(thread).await?;
        let rows = store.request_rows(0, Some(thread)).await?;
        let mut turns = turns(&starts, &rows);
        let skip = turns.len().saturating_sub(limit);
        Ok(json!({ "turns": turns.split_off(skip) }))
    }

    /// `stats/estimate {model, days?, tokens: {uncachedInput, cachedInput,
    /// output}}`: how much of the windows the tokens would take on `model`
    /// and how long they would take.
    pub async fn stats_estimate(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let model = optional_text(params, "model")
            .ok_or_else(|| ErrorInfo::new("invalid_params", "requires a \"model\""))?;
        let days = days(params, 30)?;
        let count = |name: &str| -> Result<f64, ErrorInfo> {
            match params.get("tokens").and_then(|tokens| tokens.get(name)) {
                None | Some(Value::Null) => Ok(0.0),
                Some(value) => value.as_u64().map(|count| count as f64).ok_or_else(|| {
                    ErrorInfo::new(
                        "invalid_params",
                        format!("\"tokens.{name}\" must be a count of tokens"),
                    )
                }),
            }
        };
        let tokens = Tokens {
            uncached: count("uncachedInput")?,
            cached: count("cachedInput")?,
            output: count("output")?,
        };
        let figures = self.figures(crate::store::now() - days * DAY_MS).await?;
        let named = figures.rates.get(model).or_else(|| {
            model
                .split_once('/')
                .and_then(|(_, bare)| figures.rates.get(bare))
        });
        let Some(rates) = named.filter(|rates| rates.short.is_some()) else {
            return Ok(json!({
                "model": model, "days": days, "primaryPercent": null, "secondaryPercent": null,
                "seconds": null, "insufficient": true, "upperBound": true,
            }));
        };
        let (short, weekly) = taken(rates, tokens);
        let measured = self.store()?.model_speed(model).await?;
        let seconds = measured
            .tokens_per_second
            .filter(|speed| *speed > 0.0)
            .map(|speed| tokens.output / speed + speed_first(measured.first_output_ms));
        Ok(json!({
            "model": model,
            "days": days,
            "primaryPercent": short.map(round),
            "secondaryPercent": weekly.map(round),
            "seconds": seconds.map(round),
            "insufficient": false,
            "upperBound": true,
        }))
    }

    /// `stats/seedFromCodexHistory {path?}`: reads Codex's history (the
    /// folder `path`, else `~/.codex`) in the background, without changing
    /// it, and keeps its requests and windows in place of an earlier seed.
    /// Progress comes as `stats_seedProgress` notices of no thread.
    pub async fn seed_codex_history(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let store = self.store()?.clone();
        let folder = codex_folder(params)?;
        let job = format!("seed-{}", crate::store::now());
        let activity = self.activity.clone();
        let id = job.clone();
        tokio::spawn(async move {
            let notify = move |mut params: Value| {
                params["jobId"] = json!(id);
                let _ = activity.send((
                    crate::NO_THREAD,
                    crate::Activity::Notice("stats_seedProgress", params),
                ));
            };
            let outcome = seed(&store, folder, notify.clone()).await;
            notify(match outcome {
                Ok(seeded) => json!({
                    "done": true,
                    "filesDone": seeded["files"],
                    "filesTotal": seeded["files"],
                    "samplesAdded": seeded["samplesAdded"],
                }),
                Err(error) => json!({ "done": true, "samplesAdded": 0, "error": error.message }),
            });
        });
        Ok(json!({ "jobId": job }))
    }

    /// `/stats seed [path]`: the same seed, waited for.
    pub(crate) async fn seed_codex_history_now(&self, params: &Value) -> Result<Value, ErrorInfo> {
        seed(self.store()?, codex_folder(params)?, |_| {}).await
    }
}

/// The folder of Codex's history a seed reads: `path`, else `~/.codex`.
fn codex_folder(params: &Value) -> Result<PathBuf, ErrorInfo> {
    match params.get("path") {
        None | Some(Value::Null) => crate::plugins::home()
            .map(|home| home.join(".codex"))
            .ok_or_else(|| ErrorInfo::new("invalid_params", "no home folder")),
        Some(Value::String(path)) if !path.trim().is_empty() => Ok(PathBuf::from(path)),
        Some(_) => Err(ErrorInfo::new(
            "invalid_params",
            "\"path\" must be a folder or null",
        )),
    }
}

/// Reads Codex's history under `folder`, telling `notify` after each file,
/// and keeps it in place of an earlier seed.
async fn seed(
    store: &Store,
    folder: PathBuf,
    notify: impl Fn(Value) + Send + 'static,
) -> Result<Value, ErrorInfo> {
    let (files, requests, snapshots) =
        tokio::task::spawn_blocking(move || read_codex(&folder, &notify))
            .await
            .map_err(|error| ErrorInfo::new("internal", error.to_string()))?;
    let added = requests.len();
    store.replace_seed(requests, snapshots).await?;
    Ok(json!({ "files": files, "samplesAdded": added }))
}

fn speed_first(first_output_ms: Option<u64>) -> f64 {
    first_output_ms.map_or(0.0, |ms| ms as f64 / 1000.0)
}

/// The turns of a thread from where the person's messages begin them
/// (`(seq, created)`) and its requests: each request is of the turn begun
/// last before it was sent.
pub(crate) fn turns(starts: &[(i64, i64)], rows: &[Row]) -> Vec<Value> {
    starts
        .iter()
        .enumerate()
        .map(|(index, (seq, started))| {
            let next = starts.get(index + 1).map_or(i64::MAX, |(_, at)| *at);
            let of_turn: Vec<&Row> = rows
                .iter()
                .filter(|row| row.at >= *started && row.at < next)
                .collect();
            let completed: Vec<&Row> = of_turn
                .iter()
                .copied()
                .filter(|row| row.outcome == "completed")
                .collect();
            let ended = of_turn.iter().map(|row| row.at + row.duration_ms).max();
            let first = of_turn
                .iter()
                .find_map(|row| row.first_output_ms.map(|first| row.at + first - started));
            let last = of_turn.last();
            json!({
                "turnId": seq.to_string(),
                "startedAt": started / 1000,
                "completedAt": ended.map(|ended| ended / 1000),
                "durationMs": ended.map(|ended| ended - started),
                "timeToFirstTokenMs": first,
                "requests": of_turn.len(),
                "outputTokens": of_turn.iter().filter_map(|row| row.output).sum::<i64>(),
                "avgTokensPerSecond": usage_log::median_speed(&completed).map(round),
                "speedSamples": completed.iter().filter(|row| usage_log::speed(row).is_some()).count(),
                "model": last.map(|row| row.model.clone()),
                "provider": last.map(|row| row.provider.clone()),
            })
        })
        .collect()
}

/// The milliseconds of a Codex line's `timestamp`.
fn line_time(line: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(line["timestamp"].as_str()?)
        .ok()
        .map(|time| time.timestamp_millis())
}

/// A Codex rate-limit window: percent used, reset time, and whether it is
/// the short one (by its length, else by being `primary`).
fn codex_window(window: &Value, at: i64, primary: bool) -> Option<(f64, Option<i64>, bool)> {
    let used = window.get("used_percent")?.as_f64()?;
    let reset = match (
        window["resets_at"].as_i64(),
        window["resets_in_seconds"].as_i64(),
    ) {
        (Some(at), _) if at < 100_000_000_000 => Some(at * 1000),
        (Some(at), _) => Some(at),
        (None, Some(seconds)) => Some(at + seconds * 1000),
        _ => None,
    };
    let short = window["window_minutes"]
        .as_u64()
        .map_or(primary, |minutes| minutes < 7 * 24 * 60);
    Some((used, reset, short))
}

/// What one Codex history file holds: a request per counted answer, and
/// the windows each count showed.
fn read_codex_file(file: &Path, requests: &mut Vec<Row>, snapshots: &mut Vec<Snapshot>) {
    let Ok(lines) = crate::import_history::lines(file) else {
        return;
    };
    let mut model = String::new();
    let mut total = 0i64;
    for line in lines {
        let payload = &line["payload"];
        match line["type"].as_str() {
            Some("turn_context") => {
                if let Some(named) = payload["model"].as_str() {
                    model = named.to_string();
                }
            }
            Some("event_msg") if payload["type"] == "token_count" => {
                let Some(at) = line_time(&line) else { continue };
                let info = &payload["info"];
                let counted = info["total_token_usage"]["total_tokens"].as_i64();
                let last = &info["last_token_usage"];
                if let Some(counted) = counted.filter(|counted| *counted > total) {
                    total = counted;
                    if !model.is_empty() {
                        requests.push(Row {
                            at,
                            session: None,
                            provider: CODEX.into(),
                            model: model.clone(),
                            input: last["input_tokens"].as_i64(),
                            output: last["output_tokens"].as_i64(),
                            cached: last["cached_input_tokens"].as_i64(),
                            first_output_ms: None,
                            duration_ms: 0,
                            outcome: IMPORTED.into(),
                        });
                    }
                }
                let limits = &payload["rate_limits"];
                let mut snapshot = Snapshot {
                    at,
                    provider: CODEX.into(),
                    account: CODEX.into(),
                    short: None,
                    short_reset: None,
                    weekly: None,
                    weekly_reset: None,
                };
                for (name, primary) in [("primary", true), ("secondary", false)] {
                    if let Some((used, reset, short)) = codex_window(&limits[name], at, primary) {
                        if short {
                            snapshot.short = Some(used);
                            snapshot.short_reset = reset;
                        } else {
                            snapshot.weekly = Some(used);
                            snapshot.weekly_reset = reset;
                        }
                    }
                }
                if snapshot.short.is_some() || snapshot.weekly.is_some() {
                    snapshots.push(snapshot);
                }
            }
            _ => {}
        }
    }
}

/// Reads the history files under `folder` (`sessions` and
/// `archived_sessions`, else the folder itself), telling `notify` after
/// each.
fn read_codex(folder: &Path, notify: &impl Fn(Value)) -> (usize, Vec<Row>, Vec<Snapshot>) {
    let mut files = Vec::new();
    for root in [folder.join("sessions"), folder.join("archived_sessions")] {
        crate::import_history::rollouts(&root, &mut files);
    }
    if files.is_empty() {
        crate::import_history::rollouts(folder, &mut files);
    }
    let (mut requests, mut snapshots) = (Vec::new(), Vec::new());
    for (done, file) in files.iter().enumerate() {
        read_codex_file(file, &mut requests, &mut snapshots);
        notify(json!({
            "done": false,
            "filesDone": done + 1,
            "filesTotal": files.len(),
            "samplesAdded": requests.len(),
        }));
    }
    // Sessions of one account run side by side: its windows are one series.
    snapshots.sort_by_key(|snapshot| snapshot.at);
    (files.len(), requests, snapshots)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(at: i64, model: &str, input: i64, cached: i64, output: i64) -> Row {
        Row {
            at,
            session: None,
            provider: "p".into(),
            model: model.into(),
            input: Some(input),
            output: Some(output),
            cached: Some(cached),
            first_output_ms: Some(100),
            duration_ms: 1_000,
            outcome: "completed".into(),
        }
    }

    fn seen(at: i64, short: f64, weekly: f64) -> Snapshot {
        Snapshot {
            at,
            provider: "p".into(),
            account: "a".into(),
            short: Some(short),
            short_reset: Some(1_000_000),
            weekly: Some(weekly),
            weekly_reset: Some(9_000_000),
        }
    }

    #[test]
    fn a_rise_counts_for_the_requests_that_ended_before_it_was_seen() {
        let snapshots = [
            seen(0, 1.0, 0.5),
            seen(10_000, 3.0, 1.0),
            seen(20_000, 3.0, 1.0),
        ];
        // Ends at 6s: in the first interval. Ends at 10.5s: in the second.
        let rows = [row(5_000, "m", 1000, 0, 10), row(9_500, "n", 500, 0, 0)];
        let found = intervals(&snapshots, &rows);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].short, Some(2.0));
        assert_eq!(found[0].models.keys().collect::<Vec<_>>(), ["m"]);
        assert_eq!(found[1].short, Some(0.0));
        assert_eq!(found[1].models.keys().collect::<Vec<_>>(), ["n"]);
    }

    #[test]
    fn a_window_that_started_over_is_no_rise() {
        let mut later = seen(10_000, 0.5, 2.0);
        later.short_reset = Some(1_000_000 + 5 * 3_600_000);
        assert_eq!(intervals(&[seen(0, 40.0, 1.0), later], &[])[0].short, None);
        assert_eq!(rise(Some(5.0), None, Some(3.0), None), None);
    }

    #[test]
    fn rates_are_learned_without_negatives_from_intervals_of_one_model() {
        // 2% of the short window per million uncached, 10% per million output.
        let mut found = Vec::new();
        for i in 0..10 {
            let tokens = Tokens {
                uncached: 100_000.0 * (i + 1) as f64,
                cached: 50_000.0,
                output: 10_000.0 * ((i % 3) + 1) as f64,
            };
            let x = tokens.millions();
            found.push(Interval {
                end: i,
                short: Some(2.0 * x[0] + 10.0 * x[2]),
                weekly: None,
                models: BTreeMap::from([("m".to_string(), tokens)]),
            });
        }
        let learned = rates(&found)["m"];
        let short = learned.short.expect("enough intervals");
        assert!((short[0] - 2.0).abs() < 1e-6, "{short:?}");
        assert!(short[1].abs() < 1e-6, "{short:?}");
        assert!((short[2] - 10.0).abs() < 1e-6, "{short:?}");
        assert_eq!(learned.weekly, None);
        assert!(rates(&found[..MIN_INTERVALS - 1])["m"].short.is_none());
    }

    #[test]
    fn turns_begin_at_the_persons_messages() {
        let rows = [
            row(1_000, "m", 10, 0, 100),
            row(3_000, "m", 10, 0, 100),
            row(20_000, "m", 10, 0, 0),
        ];
        let found = turns(&[(1, 500), (4, 10_000)], &rows);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0]["turnId"], "1");
        assert_eq!(found[0]["requests"], 2);
        assert_eq!(found[0]["durationMs"], 3_500);
        assert_eq!(found[0]["timeToFirstTokenMs"], 600);
        assert_eq!(found[0]["outputTokens"], 200);
        assert_eq!(found[1]["requests"], 1);
        assert_eq!(found[1]["avgTokensPerSecond"], Value::Null);
    }

    #[test]
    fn codex_history_gives_requests_and_windows_and_is_left_as_it_was() {
        let home = tempfile::tempdir().expect("home");
        let file = home
            .path()
            .join("sessions/2026/11/02/rollout-2026-11-02-x.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).expect("folder");
        let count = |total: i64, at: &str| {
            json!({"timestamp": at, "type": "event_msg", "payload": {"type": "token_count",
                "info": {"total_token_usage": {"total_tokens": total},
                         "last_token_usage": {"input_tokens": 1000, "cached_input_tokens": 400,
                                              "output_tokens": 50}},
                "rate_limits": {"primary": {"used_percent": 12.0, "window_minutes": 300, "resets_at": 1_794_000_000},
                                "secondary": {"used_percent": 3.0, "window_minutes": 10080, "resets_in_seconds": 60}}}})
        };
        let lines = [
            json!({"type": "turn_context", "payload": {"model": "gpt-x"}}),
            count(1050, "2026-11-02T00:00:01Z"),
            count(1050, "2026-11-02T00:00:02Z"),
            count(2100, "2026-11-02T00:00:03Z"),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&file, &text).expect("write");
        let told = std::sync::Mutex::new(Vec::new());
        let (files, requests, snapshots) =
            read_codex(home.path(), &|value| told.lock().unwrap().push(value));
        assert_eq!(files, 1);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].model, "gpt-x");
        assert_eq!(requests[0].cached, Some(400));
        assert_eq!(snapshots.len(), 3);
        assert_eq!(snapshots[0].short, Some(12.0));
        assert_eq!(snapshots[0].short_reset, Some(1_794_000_000_000));
        assert_eq!(snapshots[0].weekly, Some(3.0));
        assert_eq!(told.lock().unwrap()[0]["filesTotal"], 1);
        assert_eq!(std::fs::read_to_string(&file).expect("kept"), text);
    }
}
