//! The requests of the GUI's side panel, sidebar and settings that take the
//! GUI's own names and shapes (docs/evidence/gui-thread-features.md).

use inocode_core::store::SessionId;
use inocode_core::{Core, ErrorInfo, Request};
use serde_json::{json, Value};

pub(crate) const METHODS: [&str; 15] = [
    "process/spawn",
    "process/writeStdin",
    "process/resizePty",
    "process/kill",
    "thread/readState/update",
    "threadSection/list",
    "threadSection/create",
    "thread/section/move",
    "memory/reset",
    "plugin/list",
    "marketplace/add",
    "marketplace/remove",
    "marketplace/upgrade",
    "thread/goal/set",
    "thread/approveGuardianDeniedActionById",
];

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn field<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    field(params, name)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid(format!("requires a \"{name}\" string")))
}

/// An id the GUI sends as a string and the server's own requests as a
/// number.
fn id(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

/// The thread: `thread_id` as the server's requests name it, or the GUI's
/// `threadId`.
fn thread(params: &Value) -> Result<SessionId, ErrorInfo> {
    field(params, "thread_id")
        .or_else(|| field(params, "threadId"))
        .and_then(id)
        .map(SessionId)
        .ok_or_else(|| invalid("requires a \"threadId\""))
}

/// `size: {rows, cols}`, both 1 to 65535; `default` when absent.
fn size(params: &Value, default: Option<(u16, u16)>) -> Result<(u16, u16), ErrorInfo> {
    let Some(size) = field(params, "size") else {
        return default.ok_or_else(|| invalid("requires a \"size\" with \"rows\" and \"cols\""));
    };
    let part = |name: &str| {
        size.get(name)
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid(format!("\"size.{name}\" must be 1 to 65535")))
    };
    Ok((part("rows")?, part("cols")?))
}

/// The command's words and its environment.
type SpawnArguments = (Vec<String>, Vec<(String, String)>);

fn spawn_arguments(params: &Value) -> Result<SpawnArguments, ErrorInfo> {
    if field(params, "tty").and_then(Value::as_bool) == Some(false) {
        return Err(invalid("only terminals are started: \"tty\" must be true"));
    }
    let argv: Vec<String> = field(params, "command")
        .and_then(Value::as_array)
        .and_then(|words| {
            words
                .iter()
                .map(|word| word.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .filter(|words| {
            words
                .first()
                .is_some_and(|program| !program.trim().is_empty())
        })
        .ok_or_else(|| invalid("requires a \"command\" list of strings naming a program"))?;
    let env = match field(params, "env") {
        None => Vec::new(),
        Some(Value::Object(env)) => env
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|value| (name.clone(), value.to_string()))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| invalid("\"env\" must map names to strings"))?,
        Some(_) => return Err(invalid("\"env\" must map names to strings")),
    };
    Ok((argv, env))
}

pub(crate) async fn gui_request(request: Request, core: &Core) -> Result<Value, ErrorInfo> {
    let params = request.params.clone().unwrap_or_else(|| json!({}));
    let params = &params;
    match request.method.as_str() {
        "process/spawn" => {
            let (argv, env) = spawn_arguments(params)?;
            core.start_terminal(
                text(params, "processHandle")?,
                argv,
                text(params, "cwd")?.into(),
                env,
                size(params, Some((24, 80)))?,
            )
            .await
        }
        "process/writeStdin" => {
            core.write_terminal(text(params, "processHandle")?, text(params, "deltaBase64")?)
                .await
        }
        "process/resizePty" => {
            core.resize_terminal(text(params, "processHandle")?, size(params, None)?)
                .await
        }
        "process/kill" => core.kill_terminal(text(params, "processHandle")?).await,
        "thread/readState/update" => {
            let read = match field(params, "operation")
                .and_then(|operation| operation.get("type"))
                .and_then(Value::as_str)
            {
                Some("read") => true,
                Some("unread") => false,
                _ => {
                    return Err(invalid(
                        "requires an \"operation\" of type \"read\" or \"unread\"",
                    ))
                }
            };
            let expected = match field(params, "expectedRevision") {
                None => None,
                Some(Value::String(revision)) => Some(revision.clone()),
                Some(_) => return Err(invalid("\"expectedRevision\" must be a string")),
            };
            core.mark_read(thread(params)?, read, expected).await
        }
        "threadSection/list" => core.sections().await,
        "threadSection/create" => core.create_section(text(params, "name")?).await,
        "thread/section/move" => {
            let section = match field(params, "sectionId") {
                None => None,
                Some(value) => Some(
                    id(value)
                        .ok_or_else(|| invalid("\"sectionId\" must be a section id or null"))?,
                ),
            };
            core.move_to_section(thread(params)?, section).await
        }
        "memory/reset" => core.reset_memory().await,
        "plugin/list" => core.marketplaces().await,
        "marketplace/add" => core.add_catalog(text(params, "source")?).await,
        "marketplace/remove" => core.remove_catalog(text(params, "marketplaceName")?).await,
        "marketplace/upgrade" => {
            core.upgrade_catalogs(text(params, "marketplaceName").ok())
                .await
        }
        "thread/goal/set" => set_goal(params, core).await,
        "thread/approveGuardianDeniedActionById" => {
            let review = match field(params, "reviewId") {
                None => None,
                Some(value) => {
                    Some(id(value).ok_or_else(|| invalid("\"reviewId\" must be an id"))?)
                }
            };
            core.approve_denied(thread(params)?, review).await
        }
        _ => Err(ErrorInfo::new("method_not_found", "unknown method")),
    }
}

/// `thread/goal/set {threadId, objective?, status?}`: with an objective, a
/// new goal; `status` `paused` sets the goal aside and `active` resumes it.
async fn set_goal(params: &Value, core: &Core) -> Result<Value, ErrorInfo> {
    let thread = thread(params)?;
    let status = match field(params, "status") {
        None => None,
        Some(Value::String(status)) if matches!(status.as_str(), "active" | "paused") => {
            Some(status.as_str())
        }
        Some(_) => return Err(invalid("\"status\" must be \"active\" or \"paused\"")),
    };
    let goal = match field(params, "objective") {
        Some(Value::String(objective)) => {
            let goal = core.set_goal(thread, objective, None, None, None).await?;
            match status {
                Some("paused") => core.pause_goal(thread).await?,
                _ => goal,
            }
        }
        Some(_) => return Err(invalid("\"objective\" must be a string")),
        None => match status {
            Some("paused") => core.pause_goal(thread).await?,
            Some(_) => core.resume_goal(thread).await?,
            None => return Err(invalid("requires an \"objective\" or a \"status\"")),
        },
    };
    Ok(json!({ "goal": core.goal_view(thread, &goal).await? }))
}
