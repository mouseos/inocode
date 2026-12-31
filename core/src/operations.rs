//! What was done in the threads, on whose decision and from where it was
//! allowed (docs/evidence/operation-history.md).

use std::time::Duration;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::{store_error, SessionId, Store};
use crate::ErrorInfo;

/// Where a request came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Place {
    /// A program on this computer.
    Local,
    /// Remote access, from `address` when it is known.
    Remote { address: Option<String> },
}

tokio::task_local! {
    static PLACE: Place;
}

/// Runs `work` as asked for from `place`.
pub async fn from<F: std::future::Future>(place: Place, work: F) -> F::Output {
    PLACE.scope(place, work).await
}

/// Where the work running now was asked for: this computer, unless
/// [`from`] says otherwise.
pub fn place() -> Place {
    PLACE.try_with(Clone::clone).unwrap_or(Place::Local)
}

/// Who decided whether an operation runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// The person, asked or changing a setting.
    Person,
    /// The person, who allowed the same call before.
    Earlier,
    /// The model that reviews calls in the `auto` mode.
    Reviewer,
    /// A hook of the person or of a plugin.
    Hook,
    /// A rule of the project, or plan mode.
    Rule,
    /// The approval mode, which asks nobody for such a call.
    Mode,
    /// Nobody: the question could not be asked, or the turn was stopped.
    Nobody,
}

impl By {
    fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Earlier => "earlier",
            Self::Reviewer => "reviewer",
            Self::Hook => "hook",
            Self::Rule => "rule",
            Self::Mode => "mode",
            Self::Nobody => "nobody",
        }
    }
}

/// A decision on a call; `place` is where the person answered.
#[derive(Debug, Clone)]
pub(crate) struct Decided {
    pub by: By,
    pub allowed: bool,
    pub scope: Option<&'static str>,
    pub place: Option<Place>,
    pub reason: String,
}

impl Decided {
    pub(crate) fn new(by: By, allowed: bool, reason: impl Into<String>) -> Self {
        Self {
            by,
            allowed,
            scope: None,
            place: None,
            reason: reason.into(),
        }
    }
}

const TARGET_CHARS: usize = 500;
const LIST_MAX: usize = 500;

fn cut(text: &str) -> String {
    text.chars().take(TARGET_CHARS).collect()
}

impl Store {
    /// Records `tool` on `target` in `session`: `outcome` is `done`,
    /// `failed`, `refused`, or `allowed` for a refused call the person let
    /// through afterwards.
    pub(crate) async fn record_operation(
        &self,
        session: SessionId,
        tool: &str,
        target: &str,
        outcome: &'static str,
        decided: Decided,
    ) -> Result<(), ErrorInfo> {
        let (tool, target, reason) = (tool.to_string(), cut(target), cut(&decided.reason));
        let place = match &decided.place {
            Some(place) => Some(
                serde_json::to_string(place)
                    .map_err(|error| ErrorInfo::new("store", error.to_string()))?,
            ),
            None => None,
        };
        self.write(move |db| {
            db.execute(
                "INSERT INTO operations(at, session_id, project, tool, target, outcome,
                                        decided_by, scope, place, reason)
                 SELECT ?1, ?2, (SELECT p.key FROM sessions s JOIN projects p
                                 ON p.id = s.project_id WHERE s.id = ?2),
                        ?3, ?4, ?5, ?6, ?7, ?8, ?9",
                params![
                    chrono::Utc::now().timestamp_millis(),
                    session.0,
                    tool,
                    target,
                    outcome,
                    decided.by.as_str(),
                    decided.scope,
                    place,
                    reason,
                ],
            )
            .map(|_| ())
            .map_err(store_error)
        })
        .await
    }

    /// The recorded operations, newest first.
    async fn operations(
        &self,
        thread: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Value>, ErrorInfo> {
        self.read(Duration::from_secs(30), move |db| {
            let mut statement = db
                .prepare_cached(
                    "SELECT o.id, o.at, o.session_id, s.title, o.project, o.tool, o.target,
                            o.outcome, o.decided_by, o.scope, o.place, o.reason
                     FROM operations o LEFT JOIN sessions s ON s.id = o.session_id
                     WHERE (?1 IS NULL OR o.session_id = ?1) AND (?2 IS NULL OR o.id < ?2)
                     ORDER BY o.id DESC LIMIT ?3",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(params![thread, before, limit as i64], |row| {
                    let place: Option<String> = row.get(10)?;
                    Ok(json!({
                        "id": row.get::<_, i64>(0)?,
                        "at": row.get::<_, i64>(1)?,
                        "thread_id": row.get::<_, i64>(2)?,
                        // A deleted thread has none.
                        "title": row.get::<_, Option<String>>(3)?,
                        "project": row.get::<_, Option<String>>(4)?,
                        "tool": row.get::<_, String>(5)?,
                        "target": row.get::<_, String>(6)?,
                        "outcome": row.get::<_, String>(7)?,
                        "by": row.get::<_, String>(8)?,
                        "scope": row.get::<_, Option<String>>(9)?,
                        "place": place.and_then(|text| serde_json::from_str::<Value>(&text).ok()),
                        "reason": row.get::<_, String>(11)?,
                    }))
                })
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }
}

impl crate::Core {
    /// `operations/list {thread_id?, before?, limit?}`: what was done, newest
    /// first; `before` is the id to go on from.
    pub async fn list_operations(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let number = |name: &str| match params.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value.as_i64().map(Some).ok_or_else(|| {
                ErrorInfo::new("invalid_params", format!("\"{name}\" must be a number"))
            }),
        };
        let limit = number("limit")?.map_or(100, |limit| limit.clamp(1, LIST_MAX as i64));
        let operations = self
            .store()?
            .operations(number("thread_id")?, number("before")?, limit as usize)
            .await?;
        Ok(json!({ "operations": operations }))
    }

    /// Records that the person changed what `thread` may do.
    pub(crate) async fn record_permission(
        &self,
        thread: SessionId,
        setting: &str,
        value: &str,
    ) -> Result<(), ErrorInfo> {
        let decided = Decided {
            place: Some(place()),
            ..Decided::new(By::Person, true, "")
        };
        self.store()?
            .record_operation(thread, setting, value, "done", decided)
            .await
    }
}
