//! The screens' requests (`Command::Rpc`), written against another server's methods, as
//! inocode-server requests, and the answers back in the shape the screens read.

use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// What the translations need to know of the session.
#[derive(Default)]
pub(super) struct Ctx {
    pub titles: HashMap<i64, String>,
    pub projects: HashMap<i64, String>,
    /// The provider and the account's name there, by the id the screens use. The server's names
    /// repeat between providers: the first account of each is `default`.
    pub accounts: HashMap<String, (String, String)>,
    pub default_model: Option<(String, String)>,
}

/// How an answer is turned back into the shape the screens read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Conv {
    Raw,
    /// `messages/resolve` for each quote: an answer that failed is a quote that cannot be opened.
    Quotes,
    /// Only whether it worked.
    Done,
    Threads,
    Projects,
    /// accounts/list and pool/status.
    Accounts,
    ProviderList,
    ModelProviders,
    Models,
    Config,
    Fork,
    Search,
    Turns,
    Queue,
    Terminals,
    Goal,
    Directory,
    File,
    Mcp,
    Hooks,
    Skills,
    Login,
    McpLogin,
    LoginCode,
    Policy,
    RateLimits,
    Remote,
    Steer,
    ModelCount,
    /// thread/jobs/list, then thread/jobs/stop for each running job.
    StopJobs,
    ImportList,
    ImportRun,
    ImportState,
    GoalEvidence,
    /// models/catalog as the picker's prices and benchmark ranks.
    Enrich,
}

pub(super) enum Translation {
    /// One request.
    Send(&'static str, Value, Conv),
    /// Several requests whose answers are converted together, in this order.
    Gather(Vec<(&'static str, Value)>, Conv),
    Local(Result<Value, String>),
}

pub(super) fn thread_id(params: &Value) -> Option<i64> {
    let v = params.get("threadId").or_else(|| params.get("thread_id"))?;
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

/// `models/catalog` (every provider's models with list prices, benchmark ranks and the speed
/// measured here) in the shape the model picker reads (`models_enrich::parse`).
fn enrich_from_catalog(catalog: &Value) -> Value {
    let mut models = Vec::new();
    let mut use_map: Map<String, Value> = Map::new();
    for provider in catalog
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let gui = gui_provider(s(provider, "id"));
        for m in provider
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let scores: Vec<Value> = m
                .get("scores")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|sc| {
                    let metrics = use_map.entry(s(sc, "use").to_string()).or_insert_with(|| json!([]));
                    if let Some(list) = metrics.as_array_mut() {
                        if !list.iter().any(|x| x == &sc["metric"]) {
                            list.push(sc["metric"].clone());
                        }
                    }
                    json!({
                        "use": sc["use"], "metric": sc["metric"], "value": sc["value"], "unit": sc["unit"],
                        "rank": sc["rank"], "nModelsInMetric": sc["of"],
                    })
                })
                .collect();
            let billing = s(m, "billing");
            let mut price = json!({ "billing": billing });
            if let Some(p) = m.get("price").filter(|p| p.is_object()) {
                price["reference"] =
                    json!({ "kind": "per_token_list", "input": p["input"], "output": p["output"] });
            }
            let mut entry = json!({
                "provider": gui,
                "modelId": m["id"],
                "scores": scores,
                "price": price,
                "contextWindow": m["context_window"],
                "badge": m["badge"],
            });
            if let Some(n) = m.get("theos_per_request").and_then(Value::as_str) {
                entry["theos"] =
                    json!({ "isFree": billing == "free" || n == "0", "theosPerRequest": n });
            }
            if let Some(tps) = m
                .pointer("/measured/tokens_per_second")
                .and_then(Value::as_f64)
            {
                entry["speed"] = json!({ "tokensPerSecond": tps, "source": "inocode_measured" });
            }
            models.push(entry);
        }
    }
    json!({
        "models": models,
        "sources": catalog.get("sources").cloned().unwrap_or_else(|| json!([])),
        "useMap": use_map,
    })
}

/// The provider as the screens name it: the sign-in kinds by their old names.
pub(crate) fn gui_provider(server: &str) -> String {
    match server {
        "gpt-oauth" => "openai",
        "claude-oauth" => "claude",
        "muse-code" => "muse",
        other => other,
    }
    .to_string()
}

/// The provider as the server names it.
pub(crate) fn server_provider(gui: &str) -> String {
    match gui {
        "openai" | "chatgpt" => "gpt-oauth",
        "claude" => "claude-oauth",
        "muse" => "muse-code",
        other => other,
    }
    .to_string()
}

fn text(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
}

fn missing(what: &str) -> Translation {
    Translation::Local(Err(crate::i18n::trf("{}が指定されていません", &[&what])))
}

pub(super) fn not_here(method: &str) -> Translation {
    Translation::Local(Err(crate::i18n::trf(
        "このサーバーがまだ対応していない機能です（{}）",
        &[&method],
    )))
}

/// `{provider, account}` of the account `params.id` names.
fn account(params: &Value, ctx: &Ctx) -> Option<Value> {
    let id = text(params, "id")?;
    let (provider, name) = ctx.accounts.get(&id)?;
    Some(json!({ "provider": provider, "account": name }))
}

pub(super) fn translate(method: &str, params: &Value, ctx: &Ctx) -> Translation {
    use Translation::{Local, Send};
    let thread = || thread_id(params).map(|t| json!({ "thread_id": t }));
    let with_thread = |name: &'static str, extra: Value, conv: Conv| match thread() {
        Some(mut p) => {
            if let Value::Object(more) = extra {
                for (k, v) in more {
                    p[k] = v;
                }
            }
            Send(name, p, conv)
        }
        None => missing(&crate::i18n::tr("スレッド")),
    };
    match method {
        "thread/list" => {
            let archived = params
                .get("archived")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Send(
                "thread/list",
                json!({ "archived": archived }),
                Conv::Threads,
            )
        }
        "project/list" => Send("thread/list", json!({}), Conv::Projects),
        "project/create" => {
            let roots = params.get("roots").cloned().unwrap_or_else(|| json!([]));
            Local(Ok(json!({ "project": { "roots": roots } })))
        }
        "thread/name/set" => with_thread(
            "thread/rename",
            json!({ "title": params.get("name").cloned().unwrap_or(Value::Null) }),
            Conv::Done,
        ),
        "thread/archive" => with_thread("thread/archive", json!({}), Conv::Done),
        "thread/unarchive" => with_thread("thread/unarchive", json!({}), Conv::Done),
        "thread/delete" => with_thread("thread/delete", json!({}), Conv::Done),
        "thread/fork" => match text(params, "nextTurnId").and_then(|s| s.parse::<i64>().ok()) {
            Some(seq) => with_thread("thread/fork", json!({ "before": seq }), Conv::Fork),
            None => with_thread("thread/fork", json!({}), Conv::Fork),
        },
        "thread/btw" => with_thread(
            "thread/btw",
            json!({ "question": params.get("question").cloned().unwrap_or(Value::Null) }),
            Conv::Raw,
        ),
        "debate/say" => with_thread(
            "debate/say",
            json!({ "prompt": params.get("text").cloned().unwrap_or(Value::Null), "reply_to": params.get("replyTo").cloned().unwrap_or(Value::Null) }),
            Conv::Done,
        ),
        "members/add" => {
            let mut p = params.clone();
            if let Some(provider) = text(params, "provider") {
                p["provider"] = json!(server_provider(&provider));
            }
            Send("members/add", p, Conv::Raw)
        }
        "members/list" => Send("members/list", json!({}), Conv::Raw),
        "thread/compact/start" => {
            with_thread("command/run", json!({ "text": "/compact" }), Conv::Done)
        }
        // Files of the thread's project whose path matches the query (the composer's @).
        "fuzzyFileSearch" => match text(params, "query").filter(|q| !q.is_empty()) {
            Some(q) => with_thread(
                "files/search",
                json!({ "query": q, "limit": 30 }),
                Conv::Raw,
            ),
            None => Local(Ok(json!({ "files": [] }))),
        },
        // The quoted messages, each in its own thread (the caller's when the quote names none).
        "inocode/messages/resolveMany" => {
            let caller = params.get("callerThreadId").cloned().unwrap_or(Value::Null);
            let max = params.get("maxChars").cloned().unwrap_or(Value::Null);
            let asks: Vec<(&'static str, Value)> = params
                .get("refs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|quote| {
                    let thread = quote.get("threadId").cloned().unwrap_or(caller.clone());
                    // A quote of part of a message is cut by the screen from the whole text.
                    let max = match quote.get("range") {
                        Some(_) => Value::Null,
                        None => max.clone(),
                    };
                    (
                        "messages/resolve",
                        json!({ "thread_id": thread, "id": quote.get("id"), "maxChars": max }),
                    )
                })
                .collect();
            if asks.is_empty() {
                Local(Ok(json!({ "items": [] })))
            } else {
                Translation::Gather(asks, Conv::Quotes)
            }
        }
        "thread/search" => match text(params, "searchTerm").filter(|q| !q.trim().is_empty()) {
            Some(q) => {
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 100);
                Send(
                    "thread/search",
                    json!({ "query": q, "limit": limit }),
                    Conv::Search,
                )
            }
            None => Local(Ok(json!({ "data": [] }))),
        },
        "thread/read" => with_thread("thread/read", json!({ "limit": 1000 }), Conv::Turns),
        "thread/revert" => match text(params, "beforeTurnId").and_then(|s| s.parse::<i64>().ok()) {
            Some(seq) => with_thread("thread/rewind", json!({ "seq": seq }), Conv::Raw),
            None => missing(&crate::i18n::tr("戻す位置")),
        },
        "thread/queue/list" => with_thread("thread/queue/list", json!({}), Conv::Queue),
        "thread/queue/add" => {
            let prompt = params
                .get("input")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|i| i.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            if prompt.trim().is_empty() {
                return Local(Err(crate::i18n::tr(
                    "キューに追加できるのはテキストのみです",
                )));
            }
            with_thread("thread/queue/add", json!({ "prompt": prompt }), Conv::Done)
        }
        "thread/queue/delete" => {
            match text(params, "queuedSubmissionId").and_then(|s| s.parse::<i64>().ok()) {
                Some(q) => with_thread("thread/queue/delete", json!({ "queue_id": q }), Conv::Done),
                None => missing(&crate::i18n::tr("キューの項目")),
            }
        }
        "thread/queue/start" => with_thread("thread/queue/start", json!({}), Conv::Raw),
        "thread/backgroundTerminals/list" => {
            with_thread("thread/jobs/list", json!({}), Conv::Terminals)
        }
        "thread/backgroundTerminals/terminate" => {
            match text(params, "processId").and_then(|s| s.parse::<u64>().ok()) {
                Some(job) => with_thread("thread/jobs/stop", json!({ "job_id": job }), Conv::Done),
                None => missing(&crate::i18n::tr("ジョブ")),
            }
        }
        "thread/backgroundTerminals/clean" => {
            with_thread("thread/jobs/list", json!({}), Conv::StopJobs)
        }
        "thread/goal/get" => with_thread("goal/read", json!({}), Conv::Goal),
        "thread/goal/clear" => with_thread("goal/stop", json!({}), Conv::Goal),
        "thread/goal/set" => match text(params, "objective").filter(|o| !o.trim().is_empty()) {
            Some(o) => with_thread("goal/set", json!({ "objective": o }), Conv::Goal),
            None => match text(params, "status").as_deref() {
                Some("paused" | "active") => {
                    Send("thread/goal/set", with_thread_number(params), Conv::Raw)
                }
                _ => missing(&crate::i18n::tr("目標")),
            },
        },
        "fs/readDirectory" => match text(params, "path") {
            Some(p) => Send("fs/readDirectory", json!({ "path": p }), Conv::Directory),
            None => missing(&crate::i18n::tr("フォルダー")),
        },
        "fs/readFile" => match text(params, "path") {
            Some(p) => Send(
                "fs/readFile",
                json!({ "path": p, "encoding": "base64" }),
                Conv::File,
            ),
            None => missing(&crate::i18n::tr("ファイル")),
        },
        "plugin/list" => Send("plugin/list", json!({}), Conv::Raw),
        "plugin/install" | "plugin/preview" => {
            let name = text(params, "pluginName").unwrap_or_default();
            let catalog = text(params, "remoteMarketplaceName")
                .or_else(|| text(params, "marketplaceName"))
                .or_else(|| {
                    text(params, "marketplacePath").and_then(|p| {
                        std::path::Path::new(&p)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                    })
                });
            match catalog {
                Some(c) if !name.is_empty() => match method {
                    "plugin/preview" => Send(
                        "plugins/preview",
                        json!({ "plugin": format!("{name}@{c}") }),
                        Conv::Raw,
                    ),
                    _ => Send(
                        "plugins/install",
                        json!({ "plugin": format!("{name}@{c}") }),
                        Conv::Done,
                    ),
                },
                _ => missing(&crate::i18n::tr("プラグイン")),
            }
        }
        "plugin/uninstall" => match text(params, "pluginId") {
            Some(p) => Send("plugins/remove", json!({ "plugin": p }), Conv::Done),
            None => missing(&crate::i18n::tr("プラグイン")),
        },
        "mcpServerStatus/list" => Send(
            "mcp/list",
            match ctx_thread(params) {
                Some(t) => json!({ "thread_id": t }),
                None => json!({}),
            },
            Conv::Mcp,
        ),
        "config/mcpServer/reload" => Send("mcp/restart", json!({}), Conv::Done),
        "mcpServer/oauth/login" => match text(params, "name") {
            Some(n) => Send("mcp/login/start", json!({ "server": n }), Conv::McpLogin),
            None => missing(&crate::i18n::tr("MCP サーバー")),
        },
        "hooks/list" => Send(
            "hooks/list",
            match ctx_thread(params) {
                Some(t) => json!({ "thread_id": t }),
                None => json!({}),
            },
            Conv::Hooks,
        ),
        "skills/list" => Send(
            "commands/list",
            match ctx_thread(params) {
                Some(t) => json!({ "thread_id": t }),
                None => json!({}),
            },
            Conv::Skills,
        ),
        "config/read" => Send("settings/get", json!({}), Conv::Config),
        "config/value/write" => config_write(params),
        "modelProvider/list" | "inocode/providers/list" => Send(
            "providers/list",
            json!({}),
            if method == "modelProvider/list" {
                Conv::ModelProviders
            } else {
                Conv::ProviderList
            },
        ),
        "inocode/models/enrich" => Send("models/catalog", json!({}), Conv::Enrich),
        "model/list" => match text(params, "modelProvider") {
            Some(p) => Send(
                "models/list",
                json!({ "provider": server_provider(&p) }),
                Conv::Models,
            ),
            None => Local(Ok(json!({ "data": [] }))),
        },
        "inocode/models/refresh" => match text(params, "modelProvider") {
            Some(p) => Send(
                "models/list",
                json!({ "provider": server_provider(&p) }),
                Conv::ModelCount,
            ),
            None => match &ctx.default_model {
                Some((p, _)) => Send("models/list", json!({ "provider": p }), Conv::ModelCount),
                None => missing(&crate::i18n::tr("プロバイダー")),
            },
        },
        "account/rateLimits/read" => Send("usage", json!({}), Conv::RateLimits),
        "remoteControl/status/read" => Send("settings/get", json!({}), Conv::Remote),
        "inocode/accounts/list" => Translation::Gather(
            vec![("accounts/list", json!({})), ("pool/status", json!({}))],
            Conv::Accounts,
        ),
        "inocode/accounts/login/start" | "inocode/accounts/reauth" => {
            let provider = match (text(params, "provider"), text(params, "id")) {
                (Some(p), _) => server_provider(&p),
                (None, Some(id)) => match ctx.accounts.get(&id) {
                    Some((p, _)) => p.clone(),
                    None => return missing(&crate::i18n::tr("アカウント")),
                },
                (None, None) => "gpt-oauth".into(),
            };
            let mut p = json!({ "provider": provider });
            match text(params, "method").as_deref() {
                Some("oauthCode") => p["mode"] = json!("code"),
                Some("deviceCode") => p["mode"] = json!("device"),
                _ => {}
            }
            Send("accounts/login/start", p, Conv::Login)
        }
        "inocode/accounts/login/cancel" => match text(params, "loginId") {
            Some(l) => Send(
                "accounts/login/cancel",
                json!({ "login_id": l }),
                Conv::Done,
            ),
            None => missing(&crate::i18n::tr("ログイン")),
        },
        "inocode/accounts/login/complete" => {
            match (text(params, "loginId"), text(params, "code")) {
                (Some(l), Some(c)) => Send(
                    "accounts/login/code",
                    json!({ "login_id": l, "code": c }),
                    Conv::LoginCode,
                ),
                _ => missing(&crate::i18n::tr("ログインのコード")),
            }
        }
        "inocode/accounts/addApiKey" | "account/login/start" => {
            let key = text(params, "apiKey").unwrap_or_default();
            let provider = text(params, "provider")
                .map(|p| server_provider(&p))
                .unwrap_or_else(|| "openai".into());
            let mut p = json!({ "provider": provider, "key": key });
            if let Some(a) = text(params, "alias").filter(|a| !a.trim().is_empty()) {
                p["alias"] = json!(a);
            }
            Send("accounts/add_key", p, Conv::Raw)
        }
        "inocode/accounts/update" => match account(params, ctx) {
            Some(a) => Send(
                "accounts/add_key",
                json!({ "provider": a["provider"], "alias": a["account"], "key": text(params, "apiKey").unwrap_or_default() }),
                Conv::Raw,
            ),
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/use" => match account(params, ctx) {
            Some(a) => Send("accounts/use", a, Conv::Done),
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/setEnabled" => match account(params, ctx) {
            Some(mut a) => {
                a["paused"] = json!(!params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true));
                Send("accounts/pause", a, Conv::Done)
            }
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/rename" => match account(params, ctx) {
            Some(mut a) => {
                a["alias"] = params.get("alias").cloned().unwrap_or(Value::Null);
                Send("accounts/rename", a, Conv::Done)
            }
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/setPriority" => match account(params, ctx) {
            Some(mut a) => {
                let p = params
                    .get("priority")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .clamp(-100, 100);
                a["priority"] = json!(p);
                Send("accounts/priority", a, Conv::Done)
            }
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/remove" => match account(params, ctx) {
            Some(a) => Send("accounts/remove", a, Conv::Done),
            None => missing(&crate::i18n::tr("アカウント")),
        },
        "inocode/accounts/resetCredit/consume" | "inocode/accounts/resetCredit/history" => {
            match account(params, ctx) {
                Some(a) => {
                    let mut p = params.clone();
                    p["id"] = a["account"].clone();
                    let name = method.strip_prefix("inocode/").unwrap_or(method);
                    Send(static_name(name), p, Conv::Raw)
                }
                None => missing(&crate::i18n::tr("アカウント")),
            }
        }
        "inocode/accounts/policy/read" => {
            let provider = text(params, "provider")
                .map(|p| server_provider(&p))
                .or_else(|| ctx.default_model.as_ref().map(|d| d.0.clone()));
            match provider {
                Some(p) => Send("pool/get", json!({ "provider": p }), Conv::Policy),
                None => missing(&crate::i18n::tr("プロバイダー")),
            }
        }
        "inocode/accounts/policy/write" => {
            let provider = text(params, "provider")
                .map(|p| server_provider(&p))
                .or_else(|| ctx.default_model.as_ref().map(|d| d.0.clone()));
            let Some(provider) = provider else {
                return missing(&crate::i18n::tr("プロバイダー"));
            };
            let policy = params.get("policy").cloned().unwrap_or(Value::Null);
            let mut p = json!({ "provider": provider });
            if let Some(t) = policy.get("thresholdPercent").and_then(Value::as_f64) {
                p["auto_switch_threshold"] = json!(t.round().clamp(0.0, 100.0) as u64);
            }
            if let Some(s) = policy.get("selection").and_then(Value::as_str) {
                p["strategy"] = json!(match s {
                    "roundRobin" => "round-robin",
                    "fillFirst" => "fill-first",
                    other => other,
                });
            }
            Send("pool/set", p, Conv::Policy)
        }
        "turn/steer" => Send("turn/steer", params.clone(), Conv::Steer),
        "inocode/import/detect" => Send("import/history/list", json!({}), Conv::ImportList),
        "inocode/import/run" => {
            let path = text(params, "path").unwrap_or_default();
            match path.split_once(':') {
                Some((harness, id)) => Send(
                    "import/history",
                    json!({ "conversations": [{ "harness": harness, "id": id }] }),
                    Conv::ImportRun,
                ),
                None => missing(&crate::i18n::tr("インポートする会話")),
            }
        }
        "inocode/import/state" => {
            with_thread("thread/read", json!({ "limit": 1 }), Conv::ImportState)
        }
        // Draws failures, rules, ways that worked and the overview from an imported thread now,
        // with the model the composer has chosen (the thread's when none is).
        "inocode/import/analyse" => {
            let model = match (text(params, "provider"), text(params, "model")) {
                (Some(p), Some(m)) => json!(format!("{}/{m}", server_provider(&p))),
                (None, Some(m)) => json!(m),
                _ => Value::Null,
            };
            with_thread(
                "thread/extract",
                json!({ "extract": true, "model": model }),
                Conv::Raw,
            )
        }
        "inocode/import/decide" => match text(params, "decision").as_deref() {
            // With the model the person chose on the question bar (the thread's when none is).
            Some("started") => {
                let model = match (text(params, "provider"), text(params, "model")) {
                    (Some(p), Some(m)) => json!(format!("{}/{m}", server_provider(&p))),
                    (None, Some(m)) => json!(m),
                    _ => Value::Null,
                };
                with_thread(
                    "thread/extract",
                    json!({ "extract": true, "model": model }),
                    Conv::Raw,
                )
            }
            Some("declined") => {
                with_thread("thread/extract", json!({ "extract": false }), Conv::Done)
            }
            _ => Local(Ok(json!({}))),
        },
        // The working model cannot change a goal here, so no change waits for approval.
        "inocode/goal/pendingEdit" => Local(Ok(json!({ "request": null }))),
        "inocode/goal/completionEvidence" => {
            with_thread("goal/read", json!({}), Conv::GoalEvidence)
        }
        _ => match method.strip_prefix("inocode/") {
            // The methods built for these screens carry the screens' own names and shapes.
            Some(rest) if SAME_SHAPE.contains(&rest) => {
                Send(static_name(rest), with_thread_number(params), Conv::Raw)
            }
            _ if SAME_SHAPE.contains(&method) => {
                Send(static_name(method), with_thread_number(params), Conv::Raw)
            }
            _ => not_here(method),
        },
    }
}

/// Methods inocode-server answers in the screens' shapes, under the screens' names (without
/// `inocode/`).
pub(super) const SAME_SHAPE: &[&str] = &[
    "kb/project/get",
    "kb/overview/read",
    "kb/overview/write",
    "kb/index/get",
    "kb/failure/list",
    "kb/candidate/list",
    "kb/candidate/approve",
    "kb/candidate/reject",
    "kb/reject",
    "kb/prohibition/list",
    "kb/prohibition/write",
    "kb/prohibition/retract",
    "kb/relaxation/add",
    "kb/relaxation/revoke",
    "kb/page/list",
    "kb/page/read",
    "kb/page/write",
    "kb/page/delete",
    "kb/tag/list",
    "kb/checklist/list",
    "kb/checklist/setDone",
    "kb/checklist/write",
    "stats/summary",
    "stats/hourly",
    "stats/daily",
    "stats/turns",
    "stats/estimate",
    "stats/seedFromCodexHistory",
    "metrics/summary",
    "metrics/history",
    "metrics/markFalsePositive",
    "advisor/events",
    "toolOutput/list",
    "toolOutput/read",
    "messages/list",
    "messages/resolve",
    "compaction/state",
    "team/status",
    "fs/remove",
    "fs/writeFile",
    "process/spawn",
    "process/writeStdin",
    "process/resizePty",
    "process/kill",
    "thread/readState/update",
    "thread/settings",
    "threadSection/list",
    "threadSection/create",
    "thread/section/move",
    "memory/reset",
    "marketplace/add",
    "marketplace/remove",
    "marketplace/upgrade",
    "thread/approveGuardianDeniedActionById",
    "skills/config/write",
    "account/logout",
    "accounts/resetCredit/consume",
    "accounts/resetCredit/history",
    "flags/read",
    "flags/write",
    "params/read",
    "params/write",
    "settings/get",
    "settings/set",
    "providers/add",
    "providers/update",
    "providers/remove",
    "models/list",
    "models/enabled",
    "combos/list",
    "combos/set",
    "combos/remove",
    "combos/suggest",
    "app/update",
    "github/status",
    "github/login",
    "github/logout",
    "github/settings",
    "github/passphrase",
    "github/backup",
    "github/restore",
    "github/register",
    "github/machines",
    "github/machines/password",
    "operations/list",
    "schedule/list",
    "schedule/add",
    "schedule/update",
    "schedule/enable",
    "schedule/run",
    "schedule/remove",
    "store/backup",
    "locale/translate",
    "locale/pullRequest",
    "plugins/details",
    "plugins/icon",
    "plugins/settings/get",
    "plugins/settings/set",
    "plugins/waiting",
    "plugins/approve",
    "connectors/list",
    "connectors/set",
];

/// The server's notices and the screens' names for them; their content is the event's `params`.
pub(super) const NOTICES: &[(&str, &str)] = &[
    ("kb_changed", "inocode/kb/changed"),
    ("stats_seedProgress", "inocode/stats/seedProgress"),
    ("guard_fired", "inocode/guard/fired"),
    ("advisor_event", "inocode/advisor/event"),
    ("compaction_event", "inocode/compaction/event"),
    ("messages_appended", "inocode/messages/appended"),
    ("team_updated", "inocode/team/updated"),
    ("process_outputDelta", "process/outputDelta"),
    ("process_exited", "process/exited"),
    ("thread_readState_changed", "thread/readState/changed"),
    ("thread_section_changed", "thread/section/changed"),
    (
        "item_autoApprovalReview_completed",
        "item/autoApprovalReview/completed",
    ),
];

fn static_name(name: &str) -> &'static str {
    SAME_SHAPE
        .iter()
        .find(|n| **n == name)
        .copied()
        .unwrap_or("")
}

/// `params` with `thread_id` as a number when the screen sent `threadId`.
fn with_thread_number(params: &Value) -> Value {
    let mut p = if params.is_object() {
        params.clone()
    } else {
        json!({})
    };
    if let Some(t) = thread_id(params) {
        p["thread_id"] = json!(t);
    }
    p
}

fn ctx_thread(params: &Value) -> Option<i64> {
    thread_id(params)
}

/// `config/value/write {keyPath, value}`: the keys the server keeps.
fn config_write(params: &Value) -> Translation {
    use Translation::Send;
    let key = text(params, "keyPath").unwrap_or_default();
    let value = params.get("value").cloned().unwrap_or(Value::Null);
    let unquote = |s: &str| s.trim_matches('"').to_string();
    if key == "model_provider" {
        let v = value
            .as_str()
            .map(server_provider)
            .map(Value::from)
            .unwrap_or(Value::Null);
        return Send(
            "settings/set",
            json!({ "default": { "provider": v } }),
            Conv::Done,
        );
    }
    if key == "model" {
        return Send(
            "settings/set",
            json!({ "default": { "model": value } }),
            Conv::Done,
        );
    }
    if key == "model_reasoning_summary" {
        return Send(
            "settings/set",
            json!({ "default": { "summary": value } }),
            Conv::Done,
        );
    }
    if key == "sandbox_mode" {
        let on = value
            .as_str()
            .map(|m| m != "danger-full-access")
            .map(Value::from)
            .unwrap_or(Value::Null);
        return Send(
            "settings/set",
            json!({ "server": { "sandbox": on } }),
            Conv::Done,
        );
    }
    if let Some(rest) = key.strip_prefix("plugins.") {
        if let Some(id) = rest.strip_suffix(".enabled") {
            let on = value.as_bool().unwrap_or(true);
            return Send(
                if on {
                    "plugins/enable"
                } else {
                    "plugins/disable"
                },
                json!({ "plugin": unquote(id) }),
                Conv::Done,
            );
        }
    }
    if let Some(rest) = key.strip_prefix("projects.") {
        if let Some(folder) = rest.strip_suffix(".trust_level") {
            let trusted = value.as_str() == Some("trusted");
            return Send(
                "folders/trust",
                json!({ "folder": unquote(folder), "trusted": trusted }),
                Conv::Done,
            );
        }
    }
    match SETTING_KEYS
        .iter()
        .find(|k| key == **k || key.starts_with(&format!("{k}.")))
    {
        Some(_) => Send("config/value/write", params.clone(), Conv::Done),
        None => not_here(&format!("config/value/write {key}")),
    }
}

/// `config/value/write` keys inocode-server keeps under that method itself.
pub(super) const SETTING_KEYS: &[&str] = &["mcp_servers"];

fn threads_of(result: &Value) -> Vec<&Value> {
    result
        .get("threads")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn ms_to_s(v: Option<&Value>) -> Value {
    v.and_then(Value::as_i64)
        .map(|ms| json!(ms / 1000))
        .unwrap_or(Value::Null)
}

/// The answers of a translated request (one, or each of a `Gather`) in the screens' shape.
pub(super) fn convert(conv: Conv, mut results: Vec<Value>, ctx: &mut Ctx) -> Result<Value, String> {
    let result = results.first().cloned().unwrap_or(Value::Null);
    Ok(match conv {
        Conv::Raw | Conv::StopJobs => result,
        Conv::Quotes => json!({
            "items": results
                .iter()
                .map(|answer| match answer.get("text") {
                    Some(text) => json!({ "state": "ok", "text": text, "role": answer.get("role") }),
                    None => json!({ "state": "cannotOpen" }),
                })
                .collect::<Vec<Value>>(),
        }),
        Conv::Done => json!({}),
        Conv::Threads => {
            let data: Vec<Value> = threads_of(&result)
                .into_iter()
                .map(|t| {
                    let id = t.get("thread_id").and_then(Value::as_i64).unwrap_or(0);
                    let title = s(t, "title");
                    ctx.titles.insert(id, title.to_string());
                    if let Some(p) = t.get("project").and_then(Value::as_str) {
                        ctx.projects.insert(id, p.to_string());
                    }
                    let status = s(t, "status");
                    let section = t.get("section").filter(|v| v.is_object()).map(|v| {
                        json!({ "id": v.get("section_id").map(|i| i.to_string().trim_matches('"').to_string()), "name": v.get("name") })
                    });
                    json!({
                        "section": section,
                        "id": id.to_string(),
                        "name": title,
                        "preview": title,
                        "cwd": t.get("project").cloned().unwrap_or(Value::Null),
                        "createdAt": ms_to_s(t.get("created")),
                        "updatedAt": ms_to_s(t.get("last_activity")),
                        "status": match status {
                            "waiting" => json!({ "type": "active", "activeFlags": ["waitingOnApproval"] }),
                            "running" => json!({ "type": "active", "activeFlags": [] }),
                            _ => json!({ "type": "idle" }),
                        },
                    })
                })
                .collect();
            let read: serde_json::Map<String, Value> = threads_of(&result)
                .into_iter()
                .map(|t| {
                    let id = t.get("thread_id").and_then(Value::as_i64).unwrap_or(0).to_string();
                    let unread = t.get("unread").and_then(Value::as_bool).unwrap_or(false);
                    (id, json!({ "firstUnread": if unread { json!(true) } else { Value::Null }, "revision": t.get("read_revision") }))
                })
                .collect();
            json!({ "data": data, "nextCursor": null, "readStates": read })
        }
        Conv::Projects => {
            let mut seen: Vec<String> = Vec::new();
            for t in threads_of(&result) {
                if let Some(p) = t.get("project").and_then(Value::as_str) {
                    if !seen.iter().any(|s| s == p) {
                        seen.push(p.to_string());
                    }
                }
            }
            json!({ "data": seen.iter().map(|p| json!({ "roots": [{ "path": p }] })).collect::<Vec<_>>() })
        }
        Conv::Accounts => {
            let pool = results.get(1).cloned().unwrap_or(Value::Null);
            accounts(&result, &pool, ctx)
        }
        Conv::ProviderList => {
            let list: Vec<Value> = result
                .get("providers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| !p.get("disabled").and_then(Value::as_bool).unwrap_or(false))
                .map(|p| {
                    let auth: &[&str] = match s(p, "kind") {
                        "gpt-oauth" => &["chatgpt"],
                        "claude-oauth" => &["claudeOauth"],
                        "deepai" | "muse-code" => &[],
                        _ => &["apiKey"],
                    };
                    let id = gui_provider(s(p, "id"));
                    json!({ "id": id, "name": id, "authKinds": auth })
                })
                .collect();
            json!({ "providers": list })
        }
        Conv::ModelProviders => {
            let list: Vec<Value> = result
                .get("providers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| !p.get("disabled").and_then(Value::as_bool).unwrap_or(false))
                .map(|p| {
                    let id = gui_provider(s(p, "id"));
                    json!({ "id": id, "name": id, "baseUrl": p.get("effective_base_url").cloned().unwrap_or(Value::Null) })
                })
                .collect();
            let default = result.pointer("/default/provider").and_then(Value::as_str).map(gui_provider);
            json!({ "data": list, "defaultProviderId": default })
        }
        Conv::Models => models_in_codex_shape(&result, ctx.default_model.as_ref()),
        Conv::Enrich => enrich_from_catalog(&result),
        Conv::ModelCount => json!({ "models": result.get("models").cloned().unwrap_or_else(|| json!([])) }),
        Conv::Config => {
            let model = result.pointer("/default/model").cloned().unwrap_or(Value::Null);
            let provider = result.pointer("/default/provider").and_then(Value::as_str).map(gui_provider);
            let summary = result.pointer("/default/summary").cloned().unwrap_or(Value::Null);
            let mut config = json!({ "model": model, "model_provider": provider, "model_reasoning_summary": summary });
            if let Some(on) = result.pointer("/effective/sandbox").and_then(Value::as_bool) {
                config["sandbox_mode"] = json!(if on { "workspace-write" } else { "danger-full-access" });
            }
            if let Some(Value::Object(extra)) = result.get("config") {
                for (k, v) in extra {
                    config[k] = v.clone();
                }
            }
            json!({ "config": config })
        }
        Conv::Remote => {
            let on = result.pointer("/effective/remote").and_then(Value::as_bool).unwrap_or(false);
            json!({ "status": if on { "connected" } else { "disabled" } })
        }
        Conv::Fork => {
            let id = result.get("thread_id").map(|v| v.to_string()).unwrap_or_default();
            json!({ "thread": { "id": id } })
        }
        Conv::Search => {
            let mut seen = Vec::new();
            let mut data = Vec::new();
            for hit in result.get("hits").and_then(Value::as_array).into_iter().flatten() {
                let Some(id) = hit.get("thread_id").and_then(Value::as_i64) else { continue };
                if seen.contains(&id) {
                    continue;
                }
                seen.push(id);
                let title = ctx.titles.get(&id).cloned().unwrap_or_default();
                let cwd = ctx.projects.get(&id).cloned().unwrap_or_default();
                data.push(json!({
                    "thread": { "id": id.to_string(), "name": title, "preview": title, "cwd": cwd, "status": { "type": "idle" } },
                    "snippet": hit.get("snippet").cloned().unwrap_or(Value::Null),
                }));
            }
            json!({ "data": data })
        }
        Conv::Turns => {
            let turns: Vec<Value> = result
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|m| {
                    let b = m.pointer("/message/body").unwrap_or(&Value::Null);
                    s(b, "role") == "user" && s(b, "from") == "person"
                })
                .filter_map(|m| m.get("seq").and_then(Value::as_i64))
                .map(|seq| json!({ "id": seq.to_string(), "items": [] }))
                .collect();
            json!({ "thread": { "turns": turns } })
        }
        Conv::Queue => {
            let data: Vec<Value> = result
                .get("queue")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|q| {
                    json!({
                        "id": q.get("queue_id").map(|v| v.to_string()).unwrap_or_default(),
                        "input": [{ "type": "text", "text": s(q, "prompt") }],
                    })
                })
                .collect();
            json!({ "data": data })
        }
        Conv::Terminals => {
            let data: Vec<Value> = result
                .get("jobs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|j| j.get("running").and_then(Value::as_bool).unwrap_or(false))
                .map(|j| json!({ "processId": j.get("id").map(|v| v.to_string()).unwrap_or_default(), "command": s(j, "command") }))
                .collect();
            json!({ "data": data })
        }
        Conv::Goal => {
            let goal = result.get("goal").cloned().unwrap_or(Value::Null);
            if goal.is_null() {
                json!({ "goal": null })
            } else {
                let status = match s(&goal, "state") {
                    "achieved" => "complete",
                    "impossible" => "budgetLimited",
                    other => other,
                };
                json!({ "goal": {
                    "objective": goal.get("objective").cloned().unwrap_or(Value::Null),
                    "status": status,
                    "tokensUsed": goal.get("tokens").cloned().unwrap_or(json!(0)),
                    "tokenBudget": goal.get("token_budget").cloned().unwrap_or(Value::Null),
                    "timeUsedSeconds": goal.get("seconds").cloned().unwrap_or(json!(0)),
                    "rounds": goal.get("rounds").cloned().unwrap_or(json!(0)),
                    "reason": goal.get("reason").cloned().unwrap_or(Value::Null),
                } })
            }
        }
        Conv::Directory => {
            let entries: Vec<Value> = result
                .get("entries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|e| json!({ "fileName": s(e, "name"), "isDirectory": s(e, "kind") == "directory" }))
                .collect();
            json!({ "entries": entries })
        }
        Conv::File => json!({ "dataBase64": result.get("data").cloned().unwrap_or_else(|| json!("")) }),
        Conv::Mcp => mcp(&result),
        Conv::Hooks => hooks(&result),
        Conv::Skills => {
            let skills: Vec<Value> = result
                .get("commands")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|c| s(c, "kind") == "skill")
                .map(|c| {
                    json!({
                        "name": s(c, "name"),
                        "description": s(c, "description"),
                        "path": s(c, "path"),
                        "enabled": c.get("enabled").and_then(Value::as_bool).unwrap_or_else(|| c.get("available").and_then(Value::as_bool).unwrap_or(true)),
                    })
                })
                .collect();
            json!({ "data": [{ "skills": skills }] })
        }
        Conv::Login | Conv::McpLogin => {
            let mode = s(&result, "mode");
            let url = result.get("url").cloned().unwrap_or(Value::Null);
            json!({
                "loginId": result.get("login_id").cloned().unwrap_or(Value::Null),
                "authUrl": if mode == "device" { Value::Null } else { url.clone() },
                "authorizationUrl": url.clone(),
                "verificationUrl": if mode == "device" { url } else { Value::Null },
                "userCode": result.get("user_code").cloned().unwrap_or(Value::Null),
                "codeEntry": mode == "code",
            })
        }
        Conv::LoginCode => {
            if s(&result, "status") == "failed" {
                return Err(result.get("error").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| crate::i18n::tr("ログインできませんでした")));
            }
            result
        }
        Conv::Policy => {
            let e = result.get("effective").cloned().unwrap_or(Value::Null);
            let selection = match s(&e, "strategy") {
                "round-robin" => "roundRobin",
                "fill-first" => "fillFirst",
                other => other,
            };
            json!({ "policy": {
                "thresholdPercent": e.get("auto_switch_threshold").cloned().unwrap_or(Value::Null),
                "selection": selection,
                "autoSwitch": e.get("auto_switch_threshold").map(|v| !v.is_null()).unwrap_or(false),
            } })
        }
        Conv::RateLimits => {
            let windows = result.get("windows").and_then(Value::as_array).cloned().unwrap_or_default();
            let window = |w: Option<&Value>| match w {
                Some(w) => json!({
                    "usedPercent": w.get("used_percent").and_then(Value::as_f64).map(|p| p.round() as i64),
                    "windowDurationMins": w.get("window_seconds").and_then(Value::as_i64).map(|s| s / 60),
                }),
                None => Value::Null,
            };
            json!({ "rateLimits": { "primary": window(windows.first()), "secondary": window(windows.get(1)) } })
        }
        Conv::ImportList => {
            let sessions: Vec<Value> = result
                .get("conversations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|c| {
                    let harness = s(c, "harness");
                    let mut v = json!({
                        "path": format!("{harness}:{}", s(c, "id")),
                        "source": if harness == "claude-code" { "claude" } else { harness },
                        "cwd": c.get("folder").cloned().unwrap_or(Value::Null),
                        "title": s(c, "first").lines().next().unwrap_or("").chars().take(120).collect::<String>(),
                        "modified": c.get("started").and_then(Value::as_str).and_then(iso_seconds).unwrap_or(0),
                        "sizeBytes": c.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
                    });
                    if c.get("imported").and_then(Value::as_bool).unwrap_or(false) {
                        v["threadId"] = c.get("thread_id").map(|t| json!(t.to_string())).unwrap_or_else(|| json!(""));
                    }
                    v
                })
                .collect();
            json!({ "sessions": sessions, "memories": [] })
        }
        Conv::ImportRun => {
            let first = result.pointer("/conversations/0").cloned().unwrap_or(Value::Null);
            if let Some(e) = first.get("error").and_then(Value::as_str) {
                return Err(e.to_string());
            }
            json!({ "threadId": first.get("thread_id").map(|t| t.to_string()).unwrap_or_default() })
        }
        Conv::ImportState => {
            let imported = result.get("imported").cloned().unwrap_or(Value::Null);
            json!({
                "ask": s(&imported, "extraction") == "undecided",
                "source": if s(&imported, "source") == "claude-code" { "claude" } else { s(&imported, "source") },
                "model": imported.get("model").cloned().unwrap_or(Value::Null),
                "contextTokens": 0,
            })
        }
        Conv::GoalEvidence => {
            let goal = result.get("goal").cloned().unwrap_or(Value::Null);
            let state = s(&goal, "state");
            if !matches!(state, "achieved" | "impossible") {
                return Ok(json!({ "evidence": null }));
            }
            let claim = if state == "achieved" { "met" } else { "unmet" };
            let requirements: Vec<Value> = goal
                .get("points")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|p| json!({ "requirement": p, "claim": claim, "evidence": [] }))
                .collect();
            let mut facts = Vec::new();
            if let Some(reason) = goal.get("reason").and_then(Value::as_str) {
                facts.push(json!({ "kind": "checker", "detail": reason, "outcome": state, "success": state == "achieved" }));
            }
            json!({ "evidence": {
                "goalId": goal.get("from_seq").map(|v| v.to_string()).unwrap_or_default(),
                "recordedAt": goal.get("rounds").cloned().unwrap_or(json!(0)),
                "objective": goal.get("objective").cloned().unwrap_or(Value::Null),
                "requirements": requirements,
                "hostFacts": facts,
            } })
        }
        Conv::Steer => {
            if result.get("accepted").and_then(Value::as_bool) == Some(false) {
                return Err(crate::i18n::tr("実行中のターンがありません"));
            }
            result
        }
    })
    .inspect(|_v| {
        results.clear();
    })
}

/// Seconds since 1970 of an RFC 3339 time such as `2026-12-11T05:30:00.123Z`.
fn iso_seconds(text: &str) -> Option<i64> {
    let n = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (hh, mm, ss) = (
        n(11..13).unwrap_or(0),
        n(14..16).unwrap_or(0),
        n(17..19).unwrap_or(0),
    );
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn accounts(list: &Value, pool: &Value, ctx: &mut Ctx) -> Value {
    let mut usage: HashMap<(String, String), Value> = HashMap::new();
    for p in pool
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let provider = s(p, "provider").to_string();
        for a in p
            .get("accounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            usage.insert((provider.clone(), s(a, "id").to_string()), a.clone());
        }
    }
    ctx.accounts.clear();
    let out: Vec<Value> = list
        .get("accounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| {
            let name = s(a, "id").to_string();
            let kind = s(a, "kind");
            let server = a
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or(kind)
                .to_string();
            let id = format!("{server}/{name}");
            ctx.accounts
                .insert(id.clone(), (server.clone(), name.clone()));
            let pooled = usage.get(&(server.clone(), name.clone()));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let cooldown = pooled
                .and_then(|p| p.get("cooldown_until"))
                .and_then(Value::as_i64)
                .filter(|t| *t > now);
            let paused = a.get("paused").and_then(Value::as_bool).unwrap_or(false);
            let state = if paused {
                "disabled"
            } else if cooldown.is_some() {
                "cooldown"
            } else {
                "active"
            };
            let u = pooled
                .and_then(|p| p.get("usage"))
                .filter(|u| u.is_object());
            let window = |pct: &str, at: &str| {
                u.and_then(|u| u.get(pct)).and_then(Value::as_f64).map(
                    |p| json!({ "usedPercent": p, "resetsAt": ms_to_s(u.and_then(|u| u.get(at))) }),
                )
            };
            let mut usage = Map::new();
            if let Some(w) = window("short_percent", "short_resets_at") {
                usage.insert("fiveHour".into(), w);
            }
            if let Some(w) = window("weekly_percent", "weekly_resets_at") {
                usage.insert("weekly".into(), w);
            }
            let gui_kind = match kind {
                "claude-oauth" => "claudeOauth",
                "gpt-oauth" => "chatgpt",
                "openai" | "anthropic" | "responses" => "apiKey",
                other => other,
            };
            let mut view = json!({
                "id": id,
                "account": name,
                "alias": a.get("alias").cloned().unwrap_or(Value::Null),
                "email": a.get("email").cloned().unwrap_or(Value::Null),
                "provider": gui_provider(&server),
                "kind": gui_kind,
                "plan": a.get("plan").cloned().unwrap_or(Value::Null),
                "state": state,
                "inUse": a.get("active").and_then(Value::as_bool).unwrap_or(false),
                "isDefault": false,
                "priority": a.get("priority").cloned().unwrap_or(json!(0)),
                "cooldownUntil": cooldown.map(|c| json!(c / 1000)).unwrap_or(Value::Null),
                "needsReauth": a.get("needs_reauth").cloned().unwrap_or(json!(false)),
            });
            if !usage.is_empty() {
                view["usage"] = Value::Object(usage);
            }
            for extra in ["resetCredit", "deepai"] {
                if let Some(v) = a.get(extra) {
                    view[extra] = v.clone();
                }
            }
            view
        })
        .collect();
    json!({ "accounts": out })
}

fn mcp(result: &Value) -> Value {
    let started = result
        .get("started")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tools: Vec<&str> = result
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let problems: Vec<&str> = result
        .get("problems")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let data: Vec<Value> = result
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|sv| {
            let name = s(sv, "name");
            let prefix = format!("mcp__{name}__");
            let own: Map<String, Value> = tools
                .iter()
                .filter_map(|t| t.strip_prefix(&prefix))
                .map(|t| (t.to_string(), json!({ "name": t })))
                .collect();
            let problem = problems
                .iter()
                .find(|p| p.contains(name))
                .map(|p| p.to_string());
            let sign_in = s(sv, "sign_in");
            let enabled = sv.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let status = if !enabled {
                "disabled"
            } else if sign_in == "needs_login" {
                "authenticationRequired"
            } else if problem.is_some() {
                "failed"
            } else if !own.is_empty() {
                "connected"
            } else if started {
                "starting"
            } else {
                "notStarted"
            };
            json!({
                "name": name,
                "runtimeStatus": status,
                "authStatus": match sign_in {
                    "needs_login" => "notLoggedIn",
                    "signed_in" => "oauth",
                    "headers" => "bearerToken",
                    _ => "unsupported",
                },
                "tools": Value::Object(own),
                "toolsError": problem,
                "enabled": enabled,
            })
        })
        .collect();
    json!({ "data": data })
}

fn hooks(result: &Value) -> Value {
    let mut rows = Vec::new();
    let mut add = |hooks: &Value, trust: &str| {
        for (event, groups) in hooks.as_object().into_iter().flatten() {
            for g in groups.as_array().into_iter().flatten() {
                for h in g
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    rows.push(json!({
                        "eventName": event,
                        "command": h.get("command").cloned().unwrap_or(Value::Null),
                        "handlerType": h.get("type").cloned().unwrap_or(Value::Null),
                        "trustStatus": trust,
                    }));
                }
            }
        }
    };
    if let Some(h) = result.get("settings").filter(|h| h.is_object()) {
        add(h, "trusted");
    }
    if let Some(p) = result.get("project").filter(|p| p.is_object()) {
        let trust = if p.get("trusted").and_then(Value::as_bool).unwrap_or(false) {
            "trusted"
        } else {
            "untrusted"
        };
        if let Some(h) = p.get("hooks") {
            add(h, trust);
        }
    }
    json!({ "data": [{ "hooks": rows }] })
}

pub(super) fn models_in_codex_shape(
    result: &Value,
    default_model: Option<&(String, String)>,
) -> Value {
    let data: Vec<Value> = result
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?;
            let levels: Vec<Value> = m
                .get("reasoning_levels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|l| json!({ "reasoningEffort": l, "description": "" }))
                .collect();
            Some(json!({
                "id": id,
                "model": id,
                "displayName": m.get("display_name").and_then(Value::as_str).unwrap_or(id),
                "description": m.get("owned_by").and_then(Value::as_str).unwrap_or(""),
                "supportedReasoningEfforts": levels,
                "defaultReasoningEffort": m.get("default_reasoning").and_then(Value::as_str).unwrap_or("medium"),
                "isDefault": default_model.is_some_and(|(_, d)| d == id),
                "hidden": false,
                // The fast speed is the one tier the picker's Fast switch asks for.
                "serviceTiers": m.get("speed_tiers").and_then(Value::as_array)
                    .filter(|tiers| tiers.iter().any(|t| t == "fast"))
                    .map(|_| json!([{ "id": "priority", "name": "Fast", "description": "" }]))
                    .unwrap_or_else(|| json!([])),
                "availableAccessPrograms": { "cyber": m.get("access_programs").cloned().unwrap_or(json!([])) },
            }))
        })
        .collect();
    json!({ "data": data })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(t: Translation) -> (&'static str, Value, Conv) {
        match t {
            Translation::Send(name, p, conv) => (name, p, conv),
            _ => panic!("not one request"),
        }
    }

    #[test]
    fn the_catalog_gives_the_picker_prices_ranks_and_theos() {
        let (method, params, conv) = sent(translate(
            "inocode/models/enrich",
            &json!({"models": []}),
            &Ctx::default(),
        ));
        assert_eq!((method, params), ("models/catalog", json!({})));
        let catalog = json!({"providers": [
            {"id": "gpt-oauth", "models": [{"id": "gpt-6", "billing": "plan_included",
                "price": {"input": 2.5, "output": 10.0, "matched": "openai/gpt-6"},
                "scores": [{"use": "coding", "metric": "m1", "value": 60.0, "unit": "points", "rank": 2, "of": 9}],
                "measured": {"requests": 3, "tokens_per_second": 80.0}, "context_window": 400000}]},
            {"id": "deepai", "models": [{"id": "glm-5.3-flash", "billing": "free", "theos_per_request": "0", "scores": []}]}
        ], "sources": [{"attribution": "Benchmark scores from LLMBenchmark"}]});
        let shaped = convert(conv, vec![catalog], &mut Ctx::default()).unwrap();
        let (map, credits, uses) = crate::models_enrich::parse(&shaped);
        let gpt = &map[&("openai".to_string(), "gpt-6".to_string())];
        assert_eq!(gpt.price_text, "参考 $2.5 / $10");
        assert_eq!((gpt.scores[0].rank, gpt.scores[0].n), (2, 9));
        assert_eq!(gpt.speed, Some((80.0, true)));
        assert_eq!(gpt.ctx, Some(400000));
        assert_eq!(
            map[&("deepai".to_string(), "glm-5.3-flash".to_string())].price_text,
            "無料"
        );
        assert_eq!(
            credits,
            vec!["Benchmark scores from LLMBenchmark".to_string()]
        );
        assert_eq!(uses, vec!["coding".to_string()]);
    }

    #[test]
    fn accounts_carry_their_provider_and_pool_usage() {
        let list = json!({"accounts": [
            {"id": "a1", "alias": "仕事", "provider": null, "kind": "claude-oauth", "paused": false, "active": true, "priority": 3},
            {"id": "d1", "provider": "deepai", "kind": "deepai", "paused": true}
        ]});
        let pool = json!({"providers": [{"provider": "claude-oauth", "accounts": [
            {"id": "a1", "usage": {"short_percent": 40.0, "short_resets_at": 7_000_000, "weekly_percent": 10.0, "weekly_resets_at": 9_000_000}}
        ]}]});
        let mut ctx = Ctx::default();
        let shaped = convert(Conv::Accounts, vec![list, pool], &mut ctx).unwrap();
        let a = &shaped["accounts"][0];
        assert_eq!(a["provider"], "claude");
        assert_eq!(a["kind"], "claudeOauth");
        assert_eq!(a["inUse"], true);
        assert_eq!(a["usage"]["fiveHour"]["usedPercent"], 40.0);
        assert_eq!(a["usage"]["fiveHour"]["resetsAt"], 7000);
        assert_eq!(shaped["accounts"][1]["state"], "disabled");
        let (name, p, _) = sent(translate(
            "inocode/accounts/rename",
            &json!({"id": "claude-oauth/a1", "alias": "家"}),
            &ctx,
        ));
        assert_eq!(name, "accounts/rename");
        assert_eq!(
            p,
            json!({"provider": "claude-oauth", "account": "a1", "alias": "家"})
        );
        let (_, p, _) = sent(translate(
            "inocode/accounts/setEnabled",
            &json!({"id": "deepai/d1", "enabled": true}),
            &ctx,
        ));
        assert_eq!(p["paused"], false);
    }

    #[test]
    fn accounts_of_the_same_name_keep_their_own_provider() {
        let kinds = ["claude-oauth", "deepai", "gpt-oauth", "muse-code"];
        let list: Vec<Value> = kinds
            .iter()
            .map(|kind| json!({"id": "default", "provider": null, "kind": kind}))
            .collect();
        let mut ctx = Ctx::default();
        let shaped = convert(
            Conv::Accounts,
            vec![json!({ "accounts": list }), json!({})],
            &mut ctx,
        )
        .unwrap();
        for (kind, shown) in kinds.iter().zip(shaped["accounts"].as_array().unwrap()) {
            let id = json!({ "id": shown["id"] });
            let (name, p, _) = sent(translate("inocode/accounts/reauth", &id, &ctx));
            assert_eq!(name, "accounts/login/start");
            assert_eq!(p["provider"], *kind);
            let (name, p, _) = sent(translate("inocode/accounts/remove", &id, &ctx));
            assert_eq!(name, "accounts/remove");
            assert_eq!(p, json!({"provider": kind, "account": "default"}));
        }
        let (name, p, _) = sent(translate(
            "inocode/accounts/resetCredit/history",
            &json!({"id": "gpt-oauth/default", "limit": 5}),
            &ctx,
        ));
        assert_eq!(name, "accounts/resetCredit/history");
        assert_eq!(p, json!({"id": "default", "limit": 5}));
    }

    #[test]
    fn the_screens_provider_names_map_both_ways() {
        for (gui, server) in [
            ("openai", "gpt-oauth"),
            ("claude", "claude-oauth"),
            ("deepai", "deepai"),
            ("mine", "mine"),
        ] {
            assert_eq!(server_provider(gui), server);
            assert_eq!(gui_provider(server), gui);
        }
        let ctx = Ctx::default();
        let (name, p, _) = sent(translate(
            "model/list",
            &json!({"modelProvider": "claude"}),
            &ctx,
        ));
        assert_eq!(
            (name, p),
            ("models/list", json!({"provider": "claude-oauth"}))
        );
    }

    #[test]
    fn queue_turns_and_files_are_given_in_the_screens_shape() {
        let mut ctx = Ctx::default();
        let q = convert(
            Conv::Queue,
            vec![json!({"queue": [{"queue_id": 4, "prompt": "次に", "created": 1}]})],
            &mut ctx,
        )
        .unwrap();
        assert_eq!(
            q,
            json!({"data": [{"id": "4", "input": [{"type": "text", "text": "次に"}]}]})
        );
        let read = json!({"messages": [
            {"seq": 1, "message": {"body": {"role": "user", "from": "person", "parts": ["a"]}}},
            {"seq": 2, "message": {"body": {"role": "assistant", "parts": []}}},
            {"seq": 3, "message": {"body": {"role": "user", "from": "harness", "parts": []}}},
            {"seq": 5, "message": {"body": {"role": "user", "from": "person", "parts": ["b"]}}}
        ]});
        let turns = convert(Conv::Turns, vec![read], &mut ctx).unwrap();
        assert_eq!(turns["thread"]["turns"][1]["id"], "5");
        let (name, p, _) = sent(translate(
            "thread/revert",
            &json!({"threadId": "7", "beforeTurnId": "5"}),
            &ctx,
        ));
        assert_eq!(
            (name, p),
            ("thread/rewind", json!({"thread_id": 7, "seq": 5}))
        );
        let dir = convert(
            Conv::Directory,
            vec![json!({"entries": [{"name": "src", "kind": "directory"}]})],
            &mut ctx,
        )
        .unwrap();
        assert_eq!(
            dir["entries"][0],
            json!({"fileName": "src", "isDirectory": true})
        );
    }

    #[test]
    fn mcp_servers_get_their_own_tools_and_a_status() {
        let mut ctx = Ctx::default();
        let list = json!({"servers": [{"name": "fs", "sign_in": "not_needed"}, {"name": "gh", "sign_in": "needs_login"}],
            "started": true, "tools": ["mcp__fs__read", "mcp__fs__write"], "problems": null});
        let shaped = convert(Conv::Mcp, vec![list], &mut ctx).unwrap();
        assert_eq!(shaped["data"][0]["runtimeStatus"], "connected");
        assert_eq!(shaped["data"][0]["tools"].as_object().unwrap().len(), 2);
        assert_eq!(shaped["data"][1]["runtimeStatus"], "authenticationRequired");
    }

    #[test]
    fn times_of_imported_conversations_are_read() {
        assert_eq!(iso_seconds("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(iso_seconds("2026-12-11T05:30:00.123Z"), Some(1_796_967_000));
        assert_eq!(iso_seconds("昨日"), None);
    }

    #[test]
    fn the_settings_screens_flags_and_params_are_sent_as_they_are() {
        let ctx = Ctx::default();
        for method in ["flags/read", "flags/write", "params/read", "params/write"] {
            let p = json!({"key": "advisor.repeat_n", "value": 4});
            let (name, sent_p, _) = sent(translate(&format!("inocode/{method}"), &p, &ctx));
            assert_eq!((name, sent_p), (method, p));
        }
    }

    #[test]
    fn a_refused_steer_is_an_error() {
        let mut ctx = Ctx::default();
        assert!(convert(Conv::Steer, vec![json!({"accepted": false})], &mut ctx).is_err());
        assert!(convert(Conv::Steer, vec![json!({"accepted": true})], &mut ctx).is_ok());
    }

    #[test]
    fn imported_conversations_are_listed_with_their_thread_and_analysed_with_the_chosen_model() {
        let ctx = Ctx::default();
        let (name, p, _) = sent(translate(
            "inocode/import/analyse",
            &json!({ "threadId": "29", "provider": "deepai", "model": "glm-5.3-flash" }),
            &ctx,
        ));
        assert_eq!(name, "thread/extract");
        assert_eq!(p["thread_id"].as_i64(), Some(29));
        assert_eq!(
            (p["extract"].as_bool(), p["model"].as_str()),
            (Some(true), Some("deepai/glm-5.3-flash"))
        );
        let (_, p, _) = sent(translate(
            "inocode/import/analyse",
            &json!({ "threadId": "29" }),
            &ctx,
        ));
        assert_eq!(p["model"], Value::Null);
        let (name, p, _) = sent(translate(
            "inocode/import/decide",
            &json!({ "threadId": "29", "decision": "started", "provider": "claude", "model": "claude-opus-5-5" }),
            &ctx,
        ));
        assert_eq!(name, "thread/extract");
        assert_eq!(p["model"].as_str(), Some("claude-oauth/claude-opus-5-5"));

        let listed = json!({ "conversations": [
            { "harness": "codex", "id": "a", "first": "x", "size_bytes": 2048, "imported": true, "thread_id": 29 },
        ]});
        let shaped = convert(Conv::ImportList, vec![listed], &mut Ctx::default()).unwrap();
        assert_eq!(shaped["sessions"][0]["threadId"], "29");
        assert_eq!(shaped["sessions"][0]["sizeBytes"], 2048);
    }

    #[test]
    fn the_composers_file_search_and_the_quotes_reach_the_servers_methods() {
        let ctx = Ctx::default();
        let (name, p, _) = sent(translate(
            "fuzzyFileSearch",
            &json!({ "query": "lib", "threadId": "7" }),
            &ctx,
        ));
        assert_eq!(
            (name, p["thread_id"].as_i64(), p["query"].as_str()),
            ("files/search", Some(7), Some("lib"))
        );

        let quotes = json!({
            "callerThreadId": "7",
            "maxChars": 600,
            "refs": [{ "id": "#1.2" }, { "id": "#3.1", "threadId": "9", "range": [2, 5] }],
        });
        let Translation::Gather(asks, conv) =
            translate("inocode/messages/resolveMany", &quotes, &ctx)
        else {
            panic!("one request for each quote");
        };
        assert_eq!(conv, Conv::Quotes);
        assert_eq!(
            asks[0].1,
            json!({ "thread_id": "7", "id": "#1.2", "maxChars": 600 })
        );
        assert_eq!(
            asks[1].1,
            json!({ "thread_id": "9", "id": "#3.1", "maxChars": null })
        );

        let shaped = convert(
            Conv::Quotes,
            vec![json!({ "text": "WAL", "role": "assistant" }), Value::Null],
            &mut Ctx::default(),
        )
        .unwrap();
        assert_eq!(
            shaped,
            json!({ "items": [
                { "state": "ok", "text": "WAL", "role": "assistant" },
                { "state": "cannotOpen" },
            ] })
        );
    }
}
