//! 統計の画面(設定の「InoCode」群): モデルごとの費用(枠の消費)と速度。
//! 値はすべて inocode/stats/* から取る。画面側に固定の係数は持たない。
//! 仕様は ref/docs/24-stats-rpc.md。

use super::Host;
use crate::client::Event;
use crate::{AppWindow, StatsBar, StatsModel, StatsState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

const TAG_SUMMARY: &str = "stats.summary";
const TAG_HOURLY: &str = "stats.hourly";
const TAG_DAILY: &str = "stats.daily";
const TAG_ESTIMATE: &str = "stats.estimate";
const TAG_SEED: &str = "stats.seed";
const TAG_TURNS: &str = "stats.turns";

/// 期間の選択肢(日数)。StatsState.periods と同じ順。
const PERIODS: [i64; 3] = [3, 7, 30];
/// 日ごとの推移で読む日数
const DAILY_DAYS: i64 = 14;
/// 1 時間帯の件数がこれより少ないとき、棒を薄くする
const MIN_SAMPLES: i64 = 5;

#[derive(Default)]
struct S {
    summary: Value,
    hourly: Value,
    daily: Value,
    /// the turns of the open thread (inocode/stats/turns), oldest first
    turns: Vec<Value>,
    selected_model: String,
    job_id: String,
}

thread_local! {
    static S: RefCell<S> = RefCell::new(S::default());
}

// ------------------------------------------------------------------ pure helpers (tested)

fn payload(v: &Value) -> &Value {
    v.get("response").unwrap_or(v)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(Value::as_f64)
}

/// トークン数 -> "950" / "80K" / "1.2M"
fn tokens_label(n: f64) -> String {
    let trim = |x: f64| {
        let t = format!("{x:.1}");
        t.strip_suffix(".0").map(str::to_string).unwrap_or(t)
    };
    if n >= 1_000_000.0 {
        format!("{}M", trim(n / 1_000_000.0))
    } else if n >= 10_000.0 {
        format!("{}K", (n / 1000.0).round() as i64)
    } else if n >= 1000.0 {
        format!("{}K", trim(n / 1000.0))
    } else {
        format!("{}", n.round() as i64)
    }
}

/// 枠の使用率 -> "18.4%" (1% 未満は小数 2 桁)
fn pct_label(p: f64) -> String {
    if p.abs() < 1.0 && p != 0.0 {
        format!("{p:.2}%")
    } else {
        format!("{p:.1}%")
    }
}

fn pct_of(v: Option<&Value>, k: &str) -> String {
    v.and_then(|v| num(v, k))
        .map(pct_label)
        .unwrap_or_else(|| "—".into())
}

fn speed_label(v: Option<f64>) -> String {
    v.map(|s| format!("{}", s.round() as i64))
        .unwrap_or_else(|| "—".into())
}

/// 100 万トークンあたりの枠の消費。サンプルが少ない(insufficient か null)ときは「データが足りない」。
fn per_million_label(m: &Value) -> String {
    let q = m.get("quotaPerMillion").filter(|q| q.is_object());
    if m.get("insufficient")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || q.is_none()
    {
        return crate::i18n::tr("100万トークンあたり: データ不足");
    }
    let q = q.unwrap();
    let one = |k: &str| {
        let w = q.get(k);
        format!(
            "{} / {}",
            pct_of(w, "primaryPercent"),
            pct_of(w, "secondaryPercent")
        )
    };
    crate::i18n::trf(
        "100万トークンあたり(5時間 / 週)  入力 {}  キャッシュ {}  出力 {}",
        &[&one("uncachedInput"), &one("cachedInput"), &one("output")],
    )
}

fn model_names(summary: &Value) -> Vec<String> {
    summary
        .get("models")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|m| str_of(m, "model").to_string()).collect())
        .unwrap_or_default()
}

/// summary -> 表の行
fn model_rows(summary: &Value, selected: &str) -> Vec<StatsModel> {
    let Some(models) = summary.get("models").and_then(Value::as_array) else {
        return vec![];
    };
    models
        .iter()
        .map(|m| {
            let t = m.get("tokens");
            let tok = |k: &str| {
                t.and_then(|t| num(t, k))
                    .map(tokens_label)
                    .unwrap_or_else(|| "—".into())
            };
            let q = m.get("quotaUsed");
            let name = str_of(m, "model");
            StatsModel {
                name: name.into(),
                label: name.into(),
                uncached: tok("uncachedInput").into(),
                cached: tok("cachedInput").into(),
                output: tok("output").into(),
                q5: pct_of(q, "primaryPercent").into(),
                qw: pct_of(q, "secondaryPercent").into(),
                speed: speed_label(num(m, "avgTokensPerSecond")).into(),
                per_million: per_million_label(m).into(),
                selected: !selected.is_empty() && name == selected,
            }
        })
        .collect()
}

/// hourly(モデルごとの系列)から、そのモデルの 24 本の棒。件数の少ない時間帯は薄く、件数 0 の時間帯は棒なし。
fn hour_bars(hourly: &Value, model: &str) -> Vec<StatsBar> {
    let hours = hourly
        .get("series")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|x| str_of(x, "model") == model))
        .and_then(|x| x.get("hours"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let max = hours
        .iter()
        .filter_map(|h| num(h, "avgTokensPerSecond"))
        .fold(0.0_f64, f64::max);
    hours
        .iter()
        .map(|h| {
            let hour = h.get("hour").and_then(Value::as_i64).unwrap_or(0);
            let samples = h.get("samples").and_then(Value::as_i64).unwrap_or(0);
            let avg = num(h, "avgTokensPerSecond");
            StatsBar {
                top: avg
                    .map(|a| format!("{}", a.round() as i64))
                    .unwrap_or_default()
                    .into(),
                label: if hour % 6 == 0 {
                    crate::i18n::trf("{}時", &[&hour])
                } else {
                    String::new()
                }
                .into(),
                sub: "".into(),
                ratio: match avg {
                    Some(a) if max > 0.0 && samples > 0 => (a / max) as f32,
                    _ => 0.0,
                },
                faint: samples < MIN_SAMPLES,
            }
        })
        .collect()
}

/// daily(各日の models[])から、そのモデルの日ごとの棒(5時間枠の消費)。下に日付と、そのモデルの tok/s。
/// そのモデルを使わなかった日は棒なし。
fn day_bars(daily: &Value, model: &str) -> Vec<StatsBar> {
    let days = daily
        .get("days")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let entry = |d: &Value| -> Option<Value> {
        d.get("models")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|m| str_of(m, "model") == model))
            .cloned()
    };
    let max = days
        .iter()
        .filter_map(&entry)
        .filter_map(|m| num(&m, "quotaPrimaryPercent"))
        .fold(0.0_f64, f64::max);
    days.iter()
        .map(|d| {
            let date = str_of(d, "date");
            let m = entry(d);
            let q = m.as_ref().and_then(|m| num(m, "quotaPrimaryPercent"));
            StatsBar {
                top: q.map(pct_label).unwrap_or_default().into(),
                label: date.get(5..).unwrap_or(date).into(),
                sub: m
                    .as_ref()
                    .and_then(|m| num(m, "avgTokensPerSecond"))
                    .map(|s| format!("{} tok/s", s.round() as i64))
                    .unwrap_or_default()
                    .into(),
                ratio: match q {
                    Some(q) if max > 0.0 => (q / max) as f32,
                    _ => 0.0,
                },
                faint: false,
            }
        })
        .collect()
}

/// 入力欄の数 ("1,200" "" など) -> トークン数。空は 0。
fn parse_count(text: &str) -> Result<i64, String> {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != ',')
        .collect();
    if t.is_empty() {
        return Ok(0);
    }
    t.parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(|| crate::i18n::trf("「{}」は数値として認識できません", &[&text]))
}

/// 見積もりの入力 -> estimate のパラメータ
fn estimate_params(
    model: &str,
    days: i64,
    uncached: &str,
    cached: &str,
    output: &str,
) -> Result<Value, String> {
    if model.is_empty() {
        return Err(crate::i18n::tr("モデルを選んでください"));
    }
    let (u, c, o) = (
        parse_count(uncached)?,
        parse_count(cached)?,
        parse_count(output)?,
    );
    if u + c + o == 0 {
        return Err(crate::i18n::tr("トークン数を入力してください"));
    }
    Ok(
        json!({ "model": model, "days": days, "tokens": { "uncachedInput": u, "cachedInput": c, "output": o } }),
    )
}

fn seconds_label(secs: f64) -> String {
    let s = secs.round() as i64;
    if s < 60 {
        crate::i18n::trf("約 {} 秒", &[&s])
    } else {
        crate::i18n::trf("約 {} 分 {} 秒", &[&(s / 60), &(s % 60)])
    }
}

/// estimate の応答 -> 1 行の結果
/// What rose in the windows without tokens of this device: "他の端末の使用 5時間枠 +1.5% · 週枠 +0.2%".
/// Empty when it is nothing or the server does not say.
fn elsewhere_label(summary: &Value) -> String {
    let Some(e) = summary.get("usedElsewhere").filter(|e| e.is_object()) else {
        return String::new();
    };
    let p = num(e, "primaryPercent").unwrap_or(0.0);
    let w = num(e, "secondaryPercent").unwrap_or(0.0);
    if p <= 0.0 && w <= 0.0 {
        return String::new();
    }
    crate::i18n::trf(
        "他のデバイスでの使用 5時間枠 +{} · 週枠 +{}",
        &[&pct_label(p), &pct_label(w)],
    )
}

pub(crate) fn estimate_label(v: &Value) -> String {
    if v.get("insufficient")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return crate::i18n::tr("データ不足");
    }
    let p = num(v, "primaryPercent")
        .map(pct_label)
        .unwrap_or_else(|| "—".into());
    let w = num(v, "secondaryPercent")
        .map(pct_label)
        .unwrap_or_else(|| "—".into());
    let t = num(v, "seconds")
        .map(seconds_label)
        .unwrap_or_else(|| "—".into());
    if v.get("upperBound")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        // other devices may be in it: it is at most this
        return crate::i18n::trf("5時間枠 約 {} まで、週枠 約 {} まで、{}", &[&p, &w, &t]);
    }
    crate::i18n::trf("5時間枠 約 {}、週枠 約 {}、{}", &[&p, &w, &t])
}

/// seedProgress の通知 -> (進み具合 0〜1, 表示, 終わったか)
fn seed_progress(p: &Value) -> (f32, String, bool) {
    let done = p.get("done").and_then(Value::as_bool).unwrap_or(false);
    let total = p.get("filesTotal").and_then(Value::as_i64).unwrap_or(0);
    let finished = p.get("filesDone").and_then(Value::as_i64).unwrap_or(0);
    let added = p.get("samplesAdded").and_then(Value::as_i64).unwrap_or(0);
    if done {
        return (
            1.0,
            crate::i18n::trf("インポート完了 · {} 件", &[&added]),
            true,
        );
    }
    let ratio = if total > 0 {
        (finished as f32 / total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (
        ratio,
        crate::i18n::trf("{} / {} ファイル · {} 件", &[&finished, &total, &added]),
        false,
    )
}

// ------------------------------------------------------------------ screen

fn days_of(app: &AppWindow) -> i64 {
    PERIODS[(app.global::<StatsState>().get_period().max(0) as usize).min(PERIODS.len() - 1)]
}

fn refresh(app: &AppWindow, host: &Host) {
    host.rpc(
        TAG_SUMMARY,
        "inocode/stats/summary",
        json!({ "days": days_of(app), "model": Value::Null, "provider": Value::Null }),
    );
    host.rpc(
        TAG_HOURLY,
        "inocode/stats/hourly",
        json!({ "days": days_of(app), "model": Value::Null }),
    );
    host.rpc(
        TAG_DAILY,
        "inocode/stats/daily",
        json!({ "days": DAILY_DAYS }),
    );
    // The speed of the turns of the open thread (the past ones too).
    let thread = crate::state::STATE.with(|s| s.borrow().active.clone());
    if thread.is_empty() {
        S.with(|s| s.borrow_mut().turns.clear());
        render_turns(app);
    } else {
        host.rpc(
            TAG_TURNS,
            "inocode/stats/turns",
            json!({ "threadId": thread, "limit": TURNS_SHOWN }),
        );
    }
}

/// How many of the latest turns the speed chart shows
const TURNS_SHOWN: usize = 30;

/// One bar per turn (the number of the turn under every fifth): the speed it was measured at; a turn
/// without a measured speed has no bar and no number.
fn turn_bars(turns: &[Value]) -> Vec<StatsBar> {
    let speeds: Vec<Option<f64>> = turns.iter().map(|t| num(t, "avgTokensPerSecond")).collect();
    let max = speeds.iter().flatten().cloned().fold(0.0_f64, f64::max);
    let first = turns.len().saturating_sub(TURNS_SHOWN);
    speeds
        .iter()
        .enumerate()
        .skip(first)
        .map(|(i, v)| StatsBar {
            top: v
                .map(|a| format!("{}", a.round() as i64))
                .unwrap_or_default()
                .into(),
            label: if (i + 1) % 5 == 0 || i == first {
                format!("{}", i + 1)
            } else {
                String::new()
            }
            .into(),
            sub: "".into(),
            ratio: match v {
                Some(a) if max > 0.0 => (*a / max) as f32,
                _ => 0.0,
            },
            faint: false,
        })
        .collect()
}

fn render_turns(app: &AppWindow) {
    let bars = S.with(|s| turn_bars(&s.borrow().turns));
    let st = app.global::<StatsState>();
    st.set_turns(ModelRc::from(Rc::new(VecModel::from(bars))));
}

/// グラフに出すモデル: 選んだモデル。選んでいない(またはこの期間に無い)ときは、表の先頭のモデル。
fn effective_model(selected: &str, names: &[String]) -> String {
    if names.iter().any(|n| n == selected) {
        selected.to_string()
    } else {
        names.first().cloned().unwrap_or_default()
    }
}

fn render_charts(app: &AppWindow) {
    let st = app.global::<StatsState>();
    let (hours, days) = S.with(|s| {
        let s = s.borrow();
        let model = effective_model(&s.selected_model, &model_names(&s.summary));
        (hour_bars(&s.hourly, &model), day_bars(&s.daily, &model))
    });
    st.set_hours(ModelRc::from(Rc::new(VecModel::from(hours))));
    st.set_days(ModelRc::from(Rc::new(VecModel::from(days))));
}

/// The models the app knows (id, name), hidden ones too: what the server lists for each provider.
fn catalog() -> Vec<(String, String)> {
    crate::state::STATE.with(|st| {
        let st = st.borrow();
        let mut v: Vec<(String, String)> = Vec::new();
        let all = st
            .provider_models
            .values()
            .flatten()
            .chain(st.models.iter())
            .chain(st.extra.iter());
        for m in all {
            if !v.iter().any(|(id, _)| *id == m.id) {
                v.push((
                    m.id.clone(),
                    if m.name.is_empty() {
                        m.id.clone()
                    } else {
                        m.name.clone()
                    },
                ));
            }
        }
        v
    })
}

/// The summary with only the models the catalog knows (ids it cannot place — a test, an old
/// provider — stay out of the lists; the summary itself keeps them). Unchanged while the
/// catalog is not loaded.
fn known_models(summary: &Value, catalog: &[(String, String)]) -> Value {
    let mut out = summary.clone();
    if catalog.is_empty() {
        return out;
    }
    if let Some(a) = out.get_mut("models").and_then(Value::as_array_mut) {
        a.retain(|m| catalog.iter().any(|(id, _)| id == str_of(m, "model")));
    }
    out
}

fn render_models(app: &AppWindow) {
    let st = app.global::<StatsState>();
    let catalog = catalog();
    let (rows, selected, names, upper, elsewhere) = S.with(|s| {
        let s = s.borrow();
        let known = known_models(&s.summary, &catalog);
        let names = model_names(&known);
        let selected = effective_model(&s.selected_model, &names);
        (
            {
                let mut rows = model_rows(&known, &selected);
                for r in rows.iter_mut() {
                    if let Some((_, n)) = catalog
                        .iter()
                        .find(|(id, _)| id.as_str() == r.name.as_str())
                    {
                        r.label = n.as_str().into();
                    }
                }
                rows
            },
            selected,
            names,
            s.summary
                .get("quotaIsUpperBound")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            elsewhere_label(&s.summary),
        )
    });
    st.set_upper_bound(upper);
    st.set_elsewhere(elsewhere.into());
    st.set_empty(rows.is_empty());
    st.set_models(ModelRc::from(Rc::new(VecModel::from(rows))));
    st.set_selected_model(selected.into());
    render_charts(app);
    let est = st.get_est_model().to_string();
    if !names.contains(&est) {
        st.set_est_model(names.first().cloned().unwrap_or_default().into());
    }
}

pub fn install(app: &AppWindow, host: &Host) {
    let st = app.global::<StatsState>();

    let (weak, h) = (app.as_weak(), host.clone());
    st.on_refresh(move || {
        if let Some(app) = weak.upgrade() {
            refresh(&app, &h);
        }
    });

    let (weak, h) = (app.as_weak(), host.clone());
    st.on_set_period(move |i| {
        let Some(app) = weak.upgrade() else { return };
        app.global::<StatsState>().set_period(i);
        refresh(&app, &h);
    });

    let weak = app.as_weak();
    st.on_select_model(move |name| {
        let Some(app) = weak.upgrade() else { return };
        S.with(|s| s.borrow_mut().selected_model = name.to_string());
        render_models(&app);
    });

    let (weak, h) = (app.as_weak(), host.clone());
    st.on_estimate(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<StatsState>();
        match estimate_params(
            &st.get_est_model(),
            days_of(&app),
            &st.get_est_uncached(),
            &st.get_est_cached(),
            &st.get_est_output(),
        ) {
            Ok(p) => h.rpc(TAG_ESTIMATE, "inocode/stats/estimate", p),
            Err(e) => st.set_est_result(e.into()),
        }
    });

    let (weak, h) = (app.as_weak(), host.clone());
    st.on_seed(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<StatsState>();
        st.set_seeding(true);
        st.set_seed_ratio(0.0);
        st.set_seed_text("".into());
        h.rpc(
            TAG_SEED,
            "inocode/stats/seedFromCodexHistory",
            json!({ "path": Value::Null }),
        );
    });
}

pub fn event(app: &AppWindow, host: &Host, event: &Event) {
    let st = app.global::<StatsState>();
    match event {
        Event::Rpc { tag, result } => match (tag.as_str(), result) {
            (TAG_SUMMARY, Ok(v)) => {
                st.set_note("".into());
                S.with(|s| s.borrow_mut().summary = payload(v).clone());
                render_models(app);
            }
            (TAG_HOURLY, Ok(v)) => {
                S.with(|s| s.borrow_mut().hourly = payload(v).clone());
                render_charts(app);
            }
            (TAG_DAILY, Ok(v)) => {
                S.with(|s| s.borrow_mut().daily = payload(v).clone());
                render_charts(app);
            }
            (TAG_TURNS, Ok(v)) => {
                S.with(|s| {
                    s.borrow_mut().turns = payload(v)
                        .get("turns")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default()
                });
                render_turns(app);
            }
            (TAG_TURNS, Err(_)) => {
                S.with(|s| s.borrow_mut().turns.clear());
                render_turns(app);
            }
            (TAG_ESTIMATE, Ok(v)) => st.set_est_result(estimate_label(payload(v)).into()),
            (TAG_ESTIMATE, Err(e)) => st.set_est_result(e.as_str().into()),
            (TAG_SEED, Ok(v)) => {
                S.with(|s| s.borrow_mut().job_id = str_of(payload(v), "jobId").to_string());
            }
            (TAG_SEED, Err(e)) => {
                st.set_seeding(false);
                st.set_seed_text(e.as_str().into());
            }
            (TAG_SUMMARY, Err(e)) | (TAG_HOURLY, Err(e)) | (TAG_DAILY, Err(e)) => {
                st.set_note(e.as_str().into())
            }
            _ => {}
        },
        Event::Notify { method, params } if method == "inocode/stats/seedProgress" => {
            let (ratio, text, done) = seed_progress(params);
            st.set_seed_ratio(ratio);
            st.set_seed_text(text.into());
            if done {
                st.set_seeding(false);
                refresh(app, host);
            }
        }
        _ => {}
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    S.with(|s| *s.borrow_mut() = S::default());
    render_turns(app);
    render_charts(app);
    render_models(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/contract")
            .join(name);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        v["response"].clone()
    }

    #[test]
    fn numbers_are_short_and_readable() {
        assert_eq!(tokens_label(950.0), "950");
        assert_eq!(tokens_label(1200.0), "1.2K");
        assert_eq!(tokens_label(80_000.0), "80K");
        assert_eq!(tokens_label(1_200_000.0), "1.2M");
        assert_eq!(tokens_label(2_000_000.0), "2M");
        assert_eq!(pct_label(18.43), "18.4%");
        assert_eq!(pct_label(0.05), "0.05%");
        assert_eq!(pct_label(0.0), "0.0%");
    }

    #[test]
    fn model_rows_say_when_data_is_short() {
        let rows = model_rows(&fixture("stats-summary.json"), "gpt-5.6-sol");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "gpt-5.6-luna");
        assert_eq!(
            (rows[0].uncached.as_str(), rows[0].output.as_str()),
            ("1.2M", "80K")
        );
        assert_eq!(
            (
                rows[0].q5.as_str(),
                rows[0].qw.as_str(),
                rows[0].speed.as_str()
            ),
            ("12.0%", "3.0%", "62")
        );
        assert!(rows[0].per_million.contains("22.0% / 5.5%"));
        assert!(!rows[0].selected);
        assert!(rows[1].selected);
        assert!(rows[1].per_million.contains("データ不足"));
        assert!(model_rows(&json!({}), "").is_empty());
        assert_eq!(model_names(&fixture("stats-summary.json")).len(), 2);
        // 窓ごとに値が無いときは「—」
        let m = json!({ "model": "m", "quotaPerMillion": { "uncachedInput": { "primaryPercent": 2.0, "secondaryPercent": null } }, "insufficient": false });
        assert!(per_million_label(&m).contains("入力 2.0% / —"));
    }

    #[test]
    fn hourly_bars_fade_with_few_samples() {
        let hourly = fixture("stats-hourly.json");
        let bars = hour_bars(&hourly, "gpt-5.6-luna");
        assert_eq!(bars.len(), 24);
        // 件数 0 の時間は棒なし
        assert_eq!(bars[0].ratio, 0.0);
        assert_eq!(bars[0].top, "");
        // 件数が少ない時間は薄い、多い時間は濃い
        assert!(bars.iter().any(|b| b.faint && b.ratio > 0.0));
        assert!(bars.iter().any(|b| !b.faint && b.ratio > 0.0));
        assert!(bars.iter().any(|b| (b.ratio - 1.0).abs() < 1e-6));
        assert_eq!(bars[6].label, "6時");
        assert_eq!(bars[7].label, "");
        // モデルごとに別の系列(混ぜない)。系列の無いモデルは空
        let other = hour_bars(&hourly, "claude-sonnet-5-5");
        assert_eq!(other.len(), 24);
        assert_ne!(bars[1].top, other[1].top);
        assert!(hour_bars(&hourly, "none").is_empty());
    }

    #[test]
    fn turn_bars_leave_unmeasured_turns_blank() {
        let turns = fixture("stats-turns.json");
        let list = payload(&turns)
            .get("turns")
            .and_then(Value::as_array)
            .cloned()
            .unwrap();
        let bars = turn_bars(&list);
        assert_eq!(bars.len(), 2);
        assert_eq!((bars[0].top.as_str(), bars[0].ratio), ("52", 1.0));
        assert_eq!((bars[1].top.as_str(), bars[1].ratio), ("", 0.0));
        assert!(turn_bars(&[]).is_empty());
    }

    #[test]
    fn daily_bars_show_date_and_speed() {
        let daily = fixture("stats-daily.json");
        let bars = day_bars(&daily, "gpt-5.6-luna");
        assert_eq!(bars.len(), daily["days"].as_array().unwrap().len());
        assert_eq!(bars[0].label, "11-11");
        assert!(bars[0].sub.ends_with("tok/s"));
        assert!((bars[0].ratio - 1.0).abs() < 1e-6);
        // 速度はモデルごと(同じ日でも値が違う)
        let other = day_bars(&daily, "claude-sonnet-5-5");
        assert_ne!(bars[0].sub, other[0].sub);
        // そのモデルを使わなかった日は棒なし
        let two = json!({ "days": [
            { "date": "2026-11-10", "models": [ { "model": "a", "avgTokensPerSecond": 50.0, "quotaPrimaryPercent": 2.0 } ] },
            { "date": "2026-11-11", "models": [ { "model": "b", "avgTokensPerSecond": 30.0, "quotaPrimaryPercent": 1.0 } ] }
        ] });
        let a = day_bars(&two, "a");
        assert_eq!(
            (a[1].ratio, a[1].sub.as_str(), a[1].top.as_str()),
            (0.0, "", "")
        );
        assert_eq!(a[0].sub, "50 tok/s");
    }

    #[test]
    fn chart_model_falls_back_to_the_first_one() {
        let names = vec!["a".to_string(), "b".to_string()];
        assert_eq!(effective_model("b", &names), "b");
        assert_eq!(effective_model("", &names), "a");
        assert_eq!(effective_model("gone", &names), "a");
        assert_eq!(effective_model("x", &[]), "");
    }

    #[test]
    fn estimate_input_and_result() {
        let p = estimate_params("gpt-5.6-luna", 3, "200,000", " 800000", "").unwrap();
        assert_eq!(
            p["tokens"],
            json!({ "uncachedInput": 200000, "cachedInput": 800000, "output": 0 })
        );
        assert_eq!(p["days"], 3);
        assert!(estimate_params("", 3, "1", "", "").is_err());
        assert!(estimate_params("m", 3, "", "", "").is_err());
        assert!(estimate_params("m", 3, "abc", "", "").is_err());
        assert!(estimate_params("m", 3, "-5", "", "").is_err());
        // the fixture is an upper bound (other devices may be in it)
        assert_eq!(
            estimate_label(&fixture("stats-estimate.json")),
            "5時間枠 約 1.4% まで、週枠 約 0.30% まで、約 45 秒"
        );
        assert_eq!(
            estimate_label(
                &json!({ "primaryPercent": 1.4, "secondaryPercent": 0.3, "seconds": 45.0, "upperBound": false })
            ),
            "5時間枠 約 1.4%、週枠 約 0.30%、約 45 秒"
        );
        assert_eq!(
            estimate_label(&json!({ "insufficient": true, "primaryPercent": null })),
            "データ不足"
        );
        assert_eq!(seconds_label(45.0), "約 45 秒");
    }

    #[test]
    fn seed_progress_reads_the_notification() {
        let (r, t, done) = seed_progress(&fixture("stats-seedProgress.json"));
        assert!((r - 120.0 / 340.0).abs() < 1e-6);
        assert_eq!(t, "120 / 340 ファイル · 2210 件");
        assert!(!done);
        let (r, t, done) = seed_progress(
            &json!({ "done": true, "samplesAdded": 5000, "filesDone": 340, "filesTotal": 340 }),
        );
        assert_eq!(
            (r, t.as_str(), done),
            (1.0, "インポート完了 · 5000 件", true)
        );
    }
}
