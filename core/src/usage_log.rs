//! The log of requests to models, and what it tells per model: tokens, how
//! much was read from the cache, how soon the answer starts and how fast it
//! comes, also by hour of the day. Design: docs/evidence/usage-log.md.

use std::collections::BTreeMap;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::store::{store_error, SessionId, Store};
use crate::{ErrorInfo, RequestRecord};

/// Requests of one model, summed up.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelStats {
    pub provider: String,
    pub model: String,
    pub requests: u64,
    pub failed: u64,
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    /// The part of the input tokens read from the cache.
    pub cache_share: Option<f64>,
    /// The median time from sending to the first text, in milliseconds.
    pub first_output_ms: Option<u64>,
    /// The median speed of the answers, in output tokens per second.
    pub tokens_per_second: Option<f64>,
    /// The same by hour of the day, in the time zone the caller gave.
    pub by_hour: Vec<HourStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HourStats {
    pub hour: u8,
    pub requests: u64,
    pub first_output_ms: Option<u64>,
    pub tokens_per_second: Option<f64>,
}

/// One logged request as read back.
pub(crate) struct Row {
    pub at: i64,
    pub session: Option<i64>,
    pub provider: String,
    pub model: String,
    pub input: Option<i64>,
    pub output: Option<i64>,
    pub cached: Option<i64>,
    pub first_output_ms: Option<i64>,
    pub duration_ms: i64,
    pub outcome: String,
}

impl Store {
    /// Logs the requests of a turn, all in one write.
    pub(crate) async fn log_requests(
        &self,
        session: SessionId,
        records: &[RequestRecord],
    ) -> Result<(), ErrorInfo> {
        self.insert_requests(Some(session), records).await
    }

    /// The input the latest logged turn request of `session` measured, when
    /// `model` answered it.
    pub(crate) async fn last_turn_input(
        &self,
        session: SessionId,
        model: &str,
    ) -> Result<Option<u64>, ErrorInfo> {
        let model = model.to_string();
        self.read(Duration::from_secs(5), move |db| {
            let latest: Option<(String, Option<i64>)> = db
                .query_row(
                    "SELECT model, input FROM requests
                         WHERE session_id = ?1 AND purpose = 'turn' ORDER BY id DESC LIMIT 1",
                    [session.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(store_error)?;
            Ok(latest
                .filter(|(answered, _)| *answered == model)
                .and_then(|(_, input)| input)
                .and_then(|input| u64::try_from(input).ok()))
        })
        .await
    }

    /// Logs requests made outside a thread, such as `chat`.
    pub(crate) async fn log_unthreaded(&self, records: &[RequestRecord]) -> Result<(), ErrorInfo> {
        self.insert_requests(None, records).await
    }

    async fn insert_requests(
        &self,
        session: Option<SessionId>,
        records: &[RequestRecord],
    ) -> Result<(), ErrorInfo> {
        if records.is_empty() {
            return Ok(());
        }
        let records = records.to_vec();
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            for record in &records {
                tx.execute(
                    "INSERT INTO requests(at, session_id, purpose, provider, model, input,
                                          output, cached, first_output_ms, duration_ms, outcome)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        record.at_ms as i64,
                        session.map(|session| session.0),
                        record.purpose,
                        record.provider,
                        record.model,
                        record.usage.map(|usage| usage.input as i64),
                        record.usage.map(|usage| usage.output as i64),
                        record.usage.map(|usage| usage.cached as i64),
                        record.first_output_ms.map(|ms| ms as i64),
                        record.duration_ms as i64,
                        record.outcome,
                    ],
                )
                .map_err(store_error)?;
            }
            tx.commit().map_err(store_error)
        })
        .await
    }

    /// The requests since `since_ms` (milliseconds since the Unix epoch),
    /// per provider and model, the busiest first. Hours are counted in the
    /// time zone `utc_offset_minutes` ahead of UTC.
    pub async fn model_stats(
        &self,
        since_ms: u64,
        utc_offset_minutes: i64,
    ) -> Result<Vec<ModelStats>, ErrorInfo> {
        let rows = self.request_rows(since_ms as i64, None).await?;
        Ok(summarize(rows, utc_offset_minutes))
    }

    /// The requests since `since_ms`, of the thread `session` alone when
    /// given, oldest first.
    pub(crate) async fn request_rows(
        &self,
        since_ms: i64,
        session: Option<SessionId>,
    ) -> Result<Vec<Row>, ErrorInfo> {
        self.read(Duration::from_secs(30), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT at, session_id, provider, model, input, output, cached,
                            first_output_ms, duration_ms, outcome
                     FROM requests WHERE at >= ?1 AND (?2 IS NULL OR session_id = ?2)
                     ORDER BY at",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(params![since_ms, session.map(|session| session.0)], |row| {
                    Ok(Row {
                        at: row.get(0)?,
                        session: row.get(1)?,
                        provider: row.get(2)?,
                        model: row.get(3)?,
                        input: row.get(4)?,
                        output: row.get(5)?,
                        cached: row.get(6)?,
                        first_output_ms: row.get(7)?,
                        duration_ms: row.get(8)?,
                        outcome: row.get(9)?,
                    })
                })
                .map_err(store_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
        })
        .await
    }

    /// The request that wrote each answer of `session` stored at the times
    /// `created`: the latest request of a turn sent after the message before
    /// the answer was stored and before the answer was (requests are not tied
    /// to messages when logged; docs/evidence/answer-speed.md).
    pub(crate) async fn answer_requests(
        &self,
        session: SessionId,
        created: Vec<i64>,
    ) -> Result<Vec<Option<Row>>, ErrorInfo> {
        self.read(Duration::from_secs(30), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT at, output, first_output_ms, duration_ms, outcome FROM requests
                     WHERE session_id = ?1 AND purpose = 'turn' AND at < ?2
                       AND at > (SELECT COALESCE(MAX(created), 0) FROM messages
                                 WHERE session_id = ?1 AND created < ?2)
                     ORDER BY at DESC LIMIT 1",
                )
                .map_err(store_error)?;
            created
                .into_iter()
                .map(|created| {
                    statement
                        .query_row(params![session.0, created], |row| {
                            Ok(Row {
                                at: row.get(0)?,
                                session: Some(session.0),
                                provider: String::new(),
                                model: String::new(),
                                input: None,
                                output: row.get(1)?,
                                cached: None,
                                first_output_ms: row.get(2)?,
                                duration_ms: row.get(3)?,
                                outcome: row.get(4)?,
                            })
                        })
                        .optional()
                        .map_err(store_error)
                })
                .collect()
        })
        .await
    }

    /// The median speed of `model`'s completed requests of the last 30 days,
    /// the latest `SPEED_REQUESTS` of them, whatever the provider.
    pub(crate) async fn model_speed(
        &self,
        model: &str,
    ) -> Result<crate::estimate::Speed, ErrorInfo> {
        let since = crate::store::now() - 30 * 24 * 3_600_000;
        let model = model.to_string();
        let rows = self
            .read(Duration::from_secs(10), move |db| {
                let mut statement = db
                    .prepare_cached(
                        "SELECT at, output, first_output_ms, duration_ms FROM requests
                         WHERE model = ?1 AND at >= ?2 AND outcome = 'completed'
                         ORDER BY at DESC LIMIT ?3",
                    )
                    .map_err(store_error)?;
                let rows = statement
                    .query_map(params![model, since, SPEED_REQUESTS], |row| {
                        Ok(Row {
                            at: row.get(0)?,
                            session: None,
                            provider: String::new(),
                            model: String::new(),
                            input: None,
                            output: row.get(1)?,
                            cached: None,
                            first_output_ms: row.get(2)?,
                            duration_ms: row.get(3)?,
                            outcome: "completed".into(),
                        })
                    })
                    .map_err(store_error)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(store_error)
            })
            .await?;
        let rows: Vec<&Row> = rows.iter().collect();
        Ok(crate::estimate::Speed {
            tokens_per_second: median_speed(&rows),
        })
    }
}

/// Requests a model's speed is measured over.
const SPEED_REQUESTS: i64 = 500;

pub(crate) fn summarize(rows: Vec<Row>, utc_offset_minutes: i64) -> Vec<ModelStats> {
    let mut groups: BTreeMap<(String, String), Vec<Row>> = BTreeMap::new();
    for row in rows {
        groups
            .entry((row.provider.clone(), row.model.clone()))
            .or_default()
            .push(row);
    }
    let mut models: Vec<ModelStats> = groups
        .into_iter()
        .map(|((provider, model), rows)| {
            let sum = |value: fn(&Row) -> Option<i64>| -> u64 {
                rows.iter()
                    .filter_map(value)
                    .map(|value| value.max(0) as u64)
                    .sum()
            };
            let input = sum(|row| row.input);
            let cached = sum(|row| row.cached);
            let completed: Vec<&Row> = rows
                .iter()
                .filter(|row| row.outcome == "completed")
                .collect();
            let mut by_hour = Vec::new();
            for hour in 0..24u8 {
                let in_hour: Vec<&Row> = completed
                    .iter()
                    .copied()
                    .filter(|row| hour_of(row.at, utc_offset_minutes) == hour)
                    .collect();
                if in_hour.is_empty() {
                    continue;
                }
                by_hour.push(HourStats {
                    hour,
                    requests: in_hour.len() as u64,
                    first_output_ms: median_first_output(&in_hour),
                    tokens_per_second: median_speed(&in_hour),
                });
            }
            ModelStats {
                requests: rows.len() as u64,
                failed: rows.iter().filter(|row| row.outcome == "failed").count() as u64,
                input,
                output: sum(|row| row.output),
                cached,
                cache_share: (input > 0).then_some(cached as f64 / input as f64),
                first_output_ms: median_first_output(&completed),
                tokens_per_second: median_speed(&completed),
                by_hour,
                provider,
                model,
            }
        })
        .collect();
    models.sort_by_key(|stats| std::cmp::Reverse(stats.requests));
    models
}

/// The hour of the day of `at_ms` in the time zone `offset` minutes ahead
/// of UTC.
pub(crate) fn hour_of(at_ms: i64, offset_minutes: i64) -> u8 {
    let minutes = at_ms.div_euclid(60_000) + offset_minutes;
    (minutes.div_euclid(60).rem_euclid(24)) as u8
}

/// Output tokens per second of one answer, over the whole request: the
/// tokens count thinking the provider may not show, so the wait for the first
/// text is part of the time they took.
pub(crate) fn speed(row: &Row) -> Option<f64> {
    let output = row.output.filter(|output| *output > 0)? as f64;
    (row.duration_ms > 0).then_some(output / (row.duration_ms as f64 / 1000.0))
}

pub(crate) fn median_speed(rows: &[&Row]) -> Option<f64> {
    let mut speeds: Vec<f64> = rows.iter().filter_map(|row| speed(row)).collect();
    if speeds.is_empty() {
        return None;
    }
    speeds.sort_by(f64::total_cmp);
    Some(speeds[speeds.len() / 2])
}

fn median_first_output(rows: &[&Row]) -> Option<u64> {
    let mut times: Vec<u64> = rows
        .iter()
        .filter_map(|row| row.first_output_ms)
        .map(|ms| ms.max(0) as u64)
        .collect();
    if times.is_empty() {
        return None;
    }
    times.sort_unstable();
    Some(times[times.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenUsage;

    fn record(
        model: &str,
        at_ms: u64,
        output: u64,
        first: Option<u64>,
        duration: u64,
    ) -> RequestRecord {
        RequestRecord {
            at_ms,
            purpose: "turn",
            provider: "openai@example.com".into(),
            model: model.into(),
            usage: Some(TokenUsage {
                input: 1_000,
                output,
                cached: 600,
            }),
            first_output_ms: first,
            duration_ms: duration,
            outcome: "completed",
        }
    }

    #[tokio::test]
    async fn each_answer_finds_the_request_that_wrote_it() {
        use crate::conversation::{AssistantPart, Body, Message, Origin, Speaker, StopReason};
        let said = |id: &str, person: bool| Message {
            id: id.into(),
            body: match person {
                true => Body::User {
                    from: Speaker::Person,
                    parts: vec![id.into()],
                    images: Vec::new(),
                },
                false => Body::Assistant {
                    origin: Origin {
                        format: crate::ProviderKind::Anthropic,
                        model: "m".into(),
                    },
                    stop: StopReason::Completed,
                    parts: vec![AssistantPart::Text { text: id.into() }],
                },
            },
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(20));
        let dir = crate::test_output::tempdir().expect("dir");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let session = store.start_session(None, "t").await.expect("session");
        store
            .append(session, vec![said("hi", true)])
            .await
            .expect("q");
        pause().await;
        let sent = crate::store::now() as u64;
        // A failed try, then the request that answered: the latest one counts.
        let mut failed = record("m", sent, 0, None, 10);
        failed.outcome = "failed";
        store
            .log_requests(
                session,
                &[failed, record("m", sent + 1, 100, Some(999), 1_000)],
            )
            .await
            .expect("log");
        pause().await;
        store
            .append(session, vec![said("answer", false)])
            .await
            .expect("a");
        pause().await;
        // An answer with no logged request since the message before it.
        store
            .append(session, vec![said("again", true)])
            .await
            .expect("q2");
        pause().await;
        store
            .append(session, vec![said("unlogged", false)])
            .await
            .expect("a2");

        let page = store.page(session, None, 10).await.expect("page");
        let created: Vec<i64> = page.iter().map(|stored| stored.created).collect();
        let found = store
            .answer_requests(session, vec![created[1], created[3]])
            .await
            .expect("found");
        let first = found[0].as_ref().expect("the answer's request");
        assert_eq!(first.output, Some(100));
        assert_eq!(speed(first), Some(100.0));
        assert!(found[1].is_none());
    }

    #[tokio::test]
    async fn requests_are_logged_and_summed_up_per_model_and_hour() {
        let dir = crate::test_output::tempdir().expect("dir");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let session = store.start_session(None, "t").await.expect("session");
        // 2026-01-01 08:00 and 09:00 UTC.
        let eight = 1_767_254_400_000;
        let nine = eight + 3_600_000;
        let mut failed = record("slow", nine, 0, None, 5_000);
        failed.outcome = "failed";
        failed.usage = None;
        store
            .log_requests(
                session,
                &[
                    // The wait for the first text counts: 100 tokens in 1 s.
                    record("fast", eight, 100, Some(500), 1_000),
                    record("fast", eight + 1, 300, Some(700), 1_500),
                    record("fast", nine, 100, None, 4_000),
                    record("slow", nine, 50, Some(2_000), 5_000),
                    failed,
                ],
            )
            .await
            .expect("log");

        let stats = store.model_stats(0, 0).await.expect("stats");
        assert_eq!(stats.len(), 2);
        let fast = &stats[0];
        assert_eq!(
            (fast.model.as_str(), fast.requests, fast.failed),
            ("fast", 3, 0)
        );
        assert_eq!((fast.input, fast.output, fast.cached), (3_000, 500, 1_800));
        assert_eq!(fast.cache_share, Some(0.6));
        assert_eq!(fast.first_output_ms, Some(700));
        // Speeds 100, 200 and 25 tokens/s: the median is 100.
        assert_eq!(fast.tokens_per_second, Some(100.0));
        assert_eq!(
            fast.by_hour
                .iter()
                .map(|hour| (hour.hour, hour.requests))
                .collect::<Vec<_>>(),
            [(8, 2), (9, 1)]
        );
        let slow = &stats[1];
        assert_eq!((slow.requests, slow.failed, slow.output), (2, 1, 50));
        assert_eq!(slow.tokens_per_second, Some(10.0));

        // In Japan, nine hours ahead.
        let japan = store.model_stats(0, 540).await.expect("stats");
        assert_eq!(japan[0].by_hour[0].hour, 17);
        // Only what is recent enough.
        assert!(store
            .model_stats(nine + 1, 0)
            .await
            .expect("stats")
            .is_empty());
    }

    #[test]
    fn hours_wrap_around_the_day() {
        assert_eq!(hour_of(0, -60), 23);
        assert_eq!(hour_of(23 * 3_600_000, 120), 1);
    }
}
