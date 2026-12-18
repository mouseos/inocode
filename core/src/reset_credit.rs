//! Spending the rate-limit reset credits of ChatGPT accounts, and the list
//! of the spends this app asked for (`SCHEMA_V21`;
//! docs/evidence/settings-screen.md).

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::llm::{Llm, WhamError};
use crate::oauth;
use crate::settings::{self, Kind};
use crate::store::{store_error, Store};
use crate::{Core, ErrorInfo};

const BUDGET: Duration = Duration::from_secs(5);
/// Entries of the history unless the request asks for another number.
const HISTORY_LIMIT: u64 = 50;
const HISTORY_MAX: u64 = 500;
/// The codes the backend answers a spend with; once one is recorded, the
/// spend is settled and asking again with its request id repeats it.
const SETTLED: [&str; 4] = ["reset", "already_redeemed", "nothing_to_reset", "no_credit"];

/// A spend this app asked for.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Spend {
    /// The request id sent with it (`redeem_request_id`).
    pub operation: String,
    /// The credential store's name of the account's kind.
    pub kind: String,
    pub account: String,
    pub created_ms: i64,
    /// The backend's code; `None` while what it did is not known.
    pub code: Option<String>,
    /// Why there was no code, when it is known that nothing was spent or
    /// the answer could not be read.
    pub failure: Option<String>,
}

impl Store {
    async fn reset_spend(&self, operation: String) -> Result<Option<Spend>, ErrorInfo> {
        self.read(BUDGET, move |db| {
            db.query_row(
                "SELECT operation, kind, account, created, code, failure FROM reset_credit_spends
                 WHERE operation = ?1",
                [operation],
                spend_row,
            )
            .optional()
            .map_err(store_error)
        })
        .await
    }

    /// Records `spend` unless its request id is already recorded.
    async fn record_reset_spend(&self, spend: Spend) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "INSERT OR IGNORE INTO reset_credit_spends
                 (operation, kind, account, created, code, failure)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    spend.operation,
                    spend.kind,
                    spend.account,
                    spend.created_ms,
                    spend.code,
                    spend.failure
                ],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }

    async fn settle_reset_spend(
        &self,
        operation: String,
        code: Option<String>,
        failure: Option<String>,
    ) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "UPDATE reset_credit_spends SET code = ?2, failure = ?3 WHERE operation = ?1",
                params![operation, code, failure],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }

    /// The spends of `account` of the store `kind`, newest first.
    async fn reset_spends(
        &self,
        kind: String,
        account: String,
        limit: u64,
    ) -> Result<Vec<Spend>, ErrorInfo> {
        self.read(BUDGET, move |db| {
            let mut statement = db
                .prepare(
                    "SELECT operation, kind, account, created, code, failure
                     FROM reset_credit_spends WHERE kind = ?1 AND account = ?2
                     ORDER BY created DESC, rowid DESC LIMIT ?3",
                )
                .map_err(store_error)?;
            let rows = statement
                .query_map(params![kind, account, limit as i64], spend_row)
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }
}

fn spend_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Spend> {
    Ok(Spend {
        operation: row.get(0)?,
        kind: row.get(1)?,
        account: row.get(2)?,
        created_ms: row.get(3)?,
        code: row.get(4)?,
        failure: row.get(5)?,
    })
}

/// The account a reset-credit request names, and whether it can have them.
enum Named {
    /// A ChatGPT sign-in: its account id.
    Gpt(String),
    /// An account of another kind: the failure's `detail`.
    Other(&'static str),
}

/// A consume result as the account screen reads it.
fn outcome(
    code: Option<&str>,
    replayed: bool,
    operation: &str,
    grant: Option<&str>,
    failure: Option<(&str, Value, bool)>,
) -> Value {
    json!({
        "ok": failure.is_none(),
        "code": code,
        "replayed": replayed,
        "operationId": operation,
        "grantId": grant,
        "failure": failure.map(|(reason, detail, retryable)| json!({
            "reason": reason, "detail": detail, "retryable": retryable,
        })),
        "usage": null,
        "resetCredit": null,
    })
}

/// The result of a settled spend's `code`.
fn settled(code: &str, replayed: bool, operation: &str, grant: Option<&str>) -> Value {
    let failure = match code {
        "reset" | "already_redeemed" => None,
        other => Some(("notUsable", json!(other), false)),
    };
    outcome(Some(code), replayed, operation, grant, failure)
}

/// A request id like Codex's: a version 4 UUID.
fn new_operation() -> String {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).expect("OS random numbers");
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// An id the person's screen may send back to repeat a spend.
fn operation_of(params: &Value) -> Result<Option<String>, ErrorInfo> {
    match params.get("operationId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(id))
            if (1..=100).contains(&id.len())
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') =>
        {
            Ok(Some(id.clone()))
        }
        Some(_) => Err(ErrorInfo::new(
            "invalid_params",
            "\"operationId\" is 1 to 100 letters, digits, - and _",
        )),
    }
}

/// Seconds since the epoch of an RFC 3339 time.
fn seconds(text: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.timestamp())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Core {
    /// The account `params` names by `id` (or `account`), among the
    /// accounts of `provider` when it is given.
    async fn reset_named(&self, params: &Value) -> Result<Named, ErrorInfo> {
        let id = ["id", "account"]
            .iter()
            .find_map(|name| params.get(*name).and_then(Value::as_str))
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| ErrorInfo::new("invalid_params", "requires an \"id\" string"))?
            .trim()
            .to_string();
        let settings = self.settings().await?;
        let store = oauth::Store::load(self.credentials_path()?)
            .map_err(|error| ErrorInfo::new("provider_config", error))?;
        let gpt = Kind::GptOauth.auth().store_name();
        let has = |name: &str| store.accounts(name).iter().any(|account| account.id == id);
        if let Some(provider) = params.get("provider").and_then(Value::as_str) {
            let kind = settings
                .provider(provider)
                .map(|configured| configured.kind)
                .ok_or_else(|| {
                    ErrorInfo::new("invalid_params", format!("unknown provider {provider}"))
                })?;
            if !has(&settings::account_store(provider, kind)) {
                return Err(unknown_account(&id));
            }
            return Ok(match kind {
                Kind::GptOauth => Named::Gpt(id),
                kind if kind.uses_api_key() => Named::Other("api_key"),
                kind => Named::Other(kind.name()),
            });
        }
        if has(gpt) {
            return Ok(Named::Gpt(id));
        }
        let api_key = settings
            .providers
            .iter()
            .flatten()
            .filter(|(_, configured)| configured.kind.uses_api_key())
            .any(|(provider, configured)| has(&settings::account_store(provider, configured.kind)));
        if api_key {
            return Ok(Named::Other("api_key"));
        }
        Kind::ALL
            .into_iter()
            .filter(|kind| !kind.uses_api_key())
            .find(|kind| has(kind.auth().store_name()))
            .map(|kind| Named::Other(kind.name()))
            .ok_or_else(|| unknown_account(&id))
    }

    /// The client of the settings' `gpt-oauth` provider `params.provider`
    /// names, else of the first one turned on, and that provider's id.
    async fn reset_client(&self, params: &Value) -> Result<(String, Arc<Llm>), ErrorInfo> {
        let settings = self.settings().await?;
        let asked = params.get("provider").and_then(Value::as_str);
        let provider = settings
            .providers
            .iter()
            .flatten()
            .filter(|(id, configured)| {
                configured.kind == Kind::GptOauth
                    && !configured.disabled
                    && asked.is_none_or(|asked| asked == id.as_str())
            })
            .map(|(id, _)| id.clone())
            .next()
            .ok_or_else(|| {
                ErrorInfo::new(
                    "provider_unconfigured",
                    "no provider of the settings that is turned on signs in with gpt-oauth",
                )
            })?;
        let choice = crate::Choice {
            provider: Some(provider.clone()),
            // The credit is the account's, not a model's.
            model: Some(String::new()),
            effort: None,
            summary: None,
            ..Default::default()
        };
        Ok((provider.clone(), self.client(&settings, &choice)?))
    }

    /// `accounts/resetCredit/consume {id, provider?, operationId?, grantId?}`:
    /// spends one rate-limit reset credit of the ChatGPT account `id`. A
    /// spend that cannot be made is a result with `ok: false` and a
    /// `failure`; one whose outcome is not known is `retryable` with the
    /// same `operationId`, which the backend takes once only.
    pub async fn reset_credit_consume(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let grant = params.get("grantId").and_then(Value::as_str);
        let asked = operation_of(params)?;
        let account = match self.reset_named(params).await? {
            Named::Gpt(account) => account,
            Named::Other(detail) => {
                let operation = asked.unwrap_or_else(new_operation);
                return Ok(outcome(
                    None,
                    false,
                    &operation,
                    grant,
                    Some(("unsupported", json!(detail), false)),
                ));
            }
        };
        let kind = Kind::GptOauth.auth().store_name().to_string();
        let store = self.store()?;
        let operation = match asked {
            Some(operation) => {
                if let Some(earlier) = store.reset_spend(operation.clone()).await? {
                    if earlier.kind != kind || earlier.account != account {
                        return Err(ErrorInfo::new(
                            "invalid_params",
                            "this operationId belongs to another account",
                        ));
                    }
                    if let Some(code) = earlier.code.as_deref().filter(|c| SETTLED.contains(c)) {
                        return Ok(settled(code, true, &operation, grant));
                    }
                }
                operation
            }
            None => new_operation(),
        };
        let (provider, client) = self.reset_client(params).await?;
        if let Err(error) = store
            .record_reset_spend(Spend {
                operation: operation.clone(),
                kind,
                account: account.clone(),
                created_ms: now_ms(),
                code: None,
                failure: None,
            })
            .await
        {
            return Ok(outcome(
                None,
                false,
                &operation,
                grant,
                Some(("journalError", json!(error.message), false)),
            ));
        }
        let answer = client.reset_credits(&account, Some(&operation)).await;
        let code = answer
            .as_ref()
            .ok()
            .and_then(|answer| answer.get("code"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let (result, failure) = match (&answer, code.as_deref()) {
            (Ok(_), Some(code)) if SETTLED.contains(&code) => {
                (settled(code, false, &operation, grant), None)
            }
            (Ok(_), code) => (
                outcome(
                    code,
                    false,
                    &operation,
                    grant,
                    Some((
                        "unknownOutcome",
                        json!(format!("the backend answered the code {code:?}")),
                        true,
                    )),
                ),
                Some(format!("code {code:?}")),
            ),
            (Err(WhamError::Unsent(error)), _) => (
                outcome(
                    None,
                    false,
                    &operation,
                    grant,
                    Some(("authFailed", json!(error.message), false)),
                ),
                Some(format!("not sent: {}", error.message)),
            ),
            (Err(WhamError::Status(status)), _) => {
                let (reason, detail, retryable) = match status {
                    401 | 403 => ("authFailed", format!("HTTP {status}"), false),
                    429 => ("rateLimited", format!("HTTP {status}"), true),
                    500.. => ("networkError", "unknown_outcome".to_string(), true),
                    _ => ("rejected", format!("HTTP {status}"), false),
                };
                (
                    outcome(
                        None,
                        false,
                        &operation,
                        grant,
                        Some((reason, json!(detail), retryable)),
                    ),
                    Some(format!("HTTP {status}")),
                )
            }
            (Err(WhamError::Unknown(why)), _) => (
                outcome(
                    None,
                    false,
                    &operation,
                    grant,
                    Some(("networkError", json!("unknown_outcome"), true)),
                ),
                Some(why.clone()),
            ),
        };
        let recorded = code.filter(|code| SETTLED.contains(&code.as_str()));
        let spent = recorded.as_deref() == Some("reset");
        store
            .settle_reset_spend(operation, recorded, failure)
            .await?;
        if spent {
            // The account's windows were reset: the pool may use it again.
            let _ = self
                .clear_account_cooldown(&json!({ "provider": provider, "account": account }))
                .await;
        }
        Ok(result)
    }

    /// `accounts/resetCredit/history {id, provider?, limit?}`: newest first,
    /// the spends this app asked for (`source: "journal"`) and the credits
    /// the backend lists now (`source: "endpoint"`, `kind: "granted"`, or
    /// an `error` entry when they could not be read). Accounts of other
    /// kinds have none.
    pub async fn reset_credit_history(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let limit = match params.get("limit") {
            None | Some(Value::Null) => HISTORY_LIMIT,
            Some(limit) => limit
                .as_u64()
                .filter(|limit| (1..=HISTORY_MAX).contains(limit))
                .ok_or_else(|| {
                    ErrorInfo::new(
                        "invalid_params",
                        format!("\"limit\" must be 1 to {HISTORY_MAX}"),
                    )
                })?,
        };
        let Named::Gpt(account) = self.reset_named(params).await? else {
            return Ok(json!({ "entries": [] }));
        };
        let kind = Kind::GptOauth.auth().store_name().to_string();
        let spends = self
            .store()?
            .reset_spends(kind, account.clone(), limit)
            .await?;
        let mut entries: Vec<Value> = spends.iter().map(spend_entry).collect();
        let listed = match self.reset_client(params).await {
            Ok((_, client)) => client.reset_credits(&account, None).await,
            Err(error) => Err(WhamError::Unsent(error)),
        };
        match listed {
            Ok(answer) => {
                for credit in answer["credits"].as_array().into_iter().flatten() {
                    let granted = credit["granted_at"].as_str().and_then(seconds);
                    let expires = credit["expires_at"].as_str().unwrap_or_default();
                    entries.push(json!({
                        "ts": granted,
                        "kind": "granted",
                        "detail": match expires.is_empty() {
                            true => "付与されています(期限は不明)".to_string(),
                            false => format!("付与されています。有効期限 {expires}"),
                        },
                        "source": "endpoint",
                    }));
                }
            }
            Err(error) => {
                let why = match error {
                    WhamError::Unsent(error) => error.message,
                    WhamError::Status(status) => format!("HTTP {status}"),
                    WhamError::Unknown(why) => why,
                };
                entries.push(json!({
                    "ts": now_ms() / 1000,
                    "kind": "error",
                    "detail": format!("券の情報を取得できませんでした({why})"),
                    "source": "endpoint",
                }));
            }
        }
        entries.sort_by_key(|entry| std::cmp::Reverse(entry["ts"].as_i64().unwrap_or(0)));
        entries.truncate(limit as usize);
        Ok(json!({ "entries": entries }))
    }
}

fn unknown_account(id: &str) -> ErrorInfo {
    ErrorInfo::new(
        "account_unknown",
        format!("no account is {id}; accounts/list shows them"),
    )
}

/// A spend as a history entry.
fn spend_entry(spend: &Spend) -> Value {
    let (kind, detail, ok) = match (spend.code.as_deref(), spend.failure.as_deref()) {
        (Some("reset"), _) => (
            "used",
            "このアプリから使いました: リセットされました".to_string(),
            json!(true),
        ),
        (Some("already_redeemed"), _) => (
            "used",
            "このアプリから使いました: この操作ではすでに使われていました".to_string(),
            json!(true),
        ),
        (Some("nothing_to_reset"), _) => (
            "used",
            "このアプリから使おうとしましたが、リセットする枠がありませんでした".to_string(),
            json!(false),
        ),
        (Some(_), _) => (
            "used",
            "このアプリから使おうとしましたが、使える券がありませんでした".to_string(),
            json!(false),
        ),
        (None, Some(failure))
            if failure.starts_with("not sent") || failure.starts_with("HTTP 4") =>
        {
            (
                "error",
                format!("このアプリから使おうとしましたが、送れませんでした({failure})"),
                json!(false),
            )
        }
        (None, _) => ("used", String::new(), Value::Null),
    };
    json!({
        "ts": spend.created_ms / 1000,
        "kind": kind,
        "detail": detail,
        "ok": ok,
        "result": match ok { Value::Null => "unknown", _ => "settled" },
        "operationId": spend.operation,
        "source": "journal",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_operation_is_a_version_4_uuid() {
        let id = new_operation();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
        assert_ne!(id, new_operation());
    }

    #[test]
    fn a_spend_without_an_answer_reads_as_unknown() {
        let spend = Spend {
            operation: "op".into(),
            kind: "gpt".into(),
            account: "a".into(),
            created_ms: 5_000,
            code: None,
            failure: Some("request failed".into()),
        };
        let entry = spend_entry(&spend);
        assert_eq!(entry["kind"], "used");
        assert_eq!(entry["result"], "unknown");
        assert_eq!(entry["ts"], 5);
        let refused = spend_entry(&Spend {
            failure: Some("HTTP 401".into()),
            ..spend.clone()
        });
        assert_eq!(refused["kind"], "error");
        let reset = spend_entry(&Spend {
            code: Some("reset".into()),
            ..spend
        });
        assert_eq!(reset["ok"], true);
    }
}
