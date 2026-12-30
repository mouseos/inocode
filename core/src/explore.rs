//! The explorer: a helper the model asks where things are in the project.
//! It only reads (`find`, `read`) and answers with places, file paths and
//! line ranges, so what it read does not fill the asking model's context.
//! Design and sources: docs/evidence/explore-subagent.md.

use serde::Deserialize;
use serde_json::json;
use tokio::sync::watch;

use crate::agent_tools::{self, Context};
use crate::conversation::{
    AssistantPart, Body, Conversation, Message, Speaker, StopReason, ToolSpec,
};
use crate::rules::Decision;
use crate::turn::TurnUsage;
use crate::{fetch, find, read, web_search, Llm};

pub(crate) const EXPLORE: &str = "explore";
/// Requests the explorer makes for one question at most.
const ROUNDS: usize = 20;

const INSTRUCTIONS: &str = "You find where things are in a project for another coding \
agent, which will read the places you name itself. Use find and read; you cannot change \
anything. Answer with the places only, one per line: path:first-last, then a few words on \
what is there. Copy paths, names, line numbers, numbers and error text exactly; do not \
quote code. If something was not found, say what you searched. No greetings, politeness, \
preamble or closing.";

const LAST_ROUND: &str = "Stop searching. Answer now with the places found so far, in the \
format asked for.";

pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: EXPLORE.into(),
        description: "Have a helper search the project and read files to find where \
            something is, without what it reads filling your context. It only reads. \
            It answers with file paths and line ranges and a few words on each, not \
            code; read the lines you need yourself. Use it when finding the place takes \
            many searches or reads across files. For one known file or one search, use \
            read or find directly."
            .into(),
        parameters: json!({
            "type": "object",
            "required": ["question"],
            "properties": {
                "question": {
                    "type": "string",
                    "description": "What to find, with the names, errors or behavior you know."
                }
            }
        }),
    }
}

#[derive(Deserialize)]
struct Arguments {
    question: String,
}

/// Has `llm` answer the question in `arguments` with the read-only tools.
pub(crate) async fn run(
    llm: &Llm,
    context: &Context<'_>,
    arguments: &str,
    usage: &mut TurnUsage,
) -> Result<String, String> {
    let Arguments { question } = serde_json::from_str(arguments)
        .map_err(|error| format!("explore needs a question: {error}"))?;
    if question.trim().is_empty() {
        return Err("explore needs a question".into());
    }
    read_only(llm, context, &EXPLORER, question, usage)
        .await
        .map(|(answer, _)| answer)
}

/// A helper that only reads: its instructions, what it is told on its last
/// round, its name in errors, the purpose its requests are logged as, and
/// whether it may also search the web and fetch pages.
pub(crate) struct Helper {
    pub system: &'static str,
    pub last_round: &'static str,
    pub name: &'static str,
    pub purpose: &'static str,
    pub web: bool,
}

const EXPLORER: Helper = Helper {
    system: INSTRUCTIONS,
    last_round: LAST_ROUND,
    name: "the explorer",
    purpose: EXPLORE,
    web: false,
};

/// Has `llm` answer `question` as `helper`, with `find` and `read` only.
/// Returns the answer and how many reads the helper made.
pub(crate) async fn read_only(
    llm: &Llm,
    context: &Context<'_>,
    helper: &Helper,
    question: String,
    usage: &mut TurnUsage,
) -> Result<(String, usize), String> {
    read_only_in(llm, context, helper, &mut Vec::new(), question, usage).await
}

/// [`read_only`] that goes on with the helper's own earlier conversation in
/// `history`, which gets the question, the helper's steps and its answer.
pub(crate) async fn read_only_in(
    llm: &Llm,
    context: &Context<'_>,
    helper: &Helper,
    history: &mut Vec<Message>,
    question: String,
    usage: &mut TurnUsage,
) -> Result<(String, usize), String> {
    let shown_steps = Steps { context, helper };
    shown_steps
        .send(serde_json::json!({"kind": "started", "question": question}))
        .await;
    history.push(message(Body::User {
        from: Speaker::Person,
        parts: vec![question],
        images: Vec::new(),
    }));
    let mut conversation = Conversation {
        system: Some(helper.system.to_string()),
        messages: std::mem::take(history),
    };
    let answered = read_rounds(llm, context, helper, &mut conversation, usage, &shown_steps).await;
    *history = conversation.messages;
    let ended = match &answered {
        Ok((answer, _)) => serde_json::json!({"kind": "ended", "answer": answer}),
        Err(error) => serde_json::json!({"kind": "ended", "error": error}),
    };
    shown_steps.send(ended).await;
    answered
}

/// Shows the screens a step of `helper` that `read_only` does not send itself.
pub(crate) async fn show(context: &Context<'_>, helper: &Helper, step: serde_json::Value) {
    Steps { context, helper }.send(step).await;
}

/// Characters of a helper's tool result shown to the screens; the helper
/// itself gets it whole.
const SHOWN_RESULT_CHARS: usize = 2_000;

/// Where a helper's steps are shown, when the turn reports.
struct Steps<'a, 'b> {
    context: &'a Context<'b>,
    helper: &'a Helper,
}

impl Steps<'_, '_> {
    async fn send(&self, step: serde_json::Value) {
        if let Some(events) = self.context.events {
            let step = crate::turn::HelperStep {
                call_id: self.context.call_id.map(str::to_string),
                helper: self.helper.purpose,
                step,
            };
            let _ = events.send(crate::turn::TurnEvent::Helper(step)).await;
        }
    }
}

async fn read_rounds(
    llm: &Llm,
    context: &Context<'_>,
    helper: &Helper,
    conversation: &mut Conversation,
    usage: &mut TurnUsage,
    steps: &Steps<'_, '_>,
) -> Result<(String, usize), String> {
    let mut reads = 0;
    let mut tools = vec![find::spec(), read::spec()];
    if helper.web {
        tools.extend([web_search::spec(), fetch::spec()]);
    }
    let allowed = |name: &str| {
        name == find::FIND
            || name == read::READ
            || (helper.web && (name == web_search::SEARCH || name == fetch::FETCH))
    };
    let mut cancel = context.cancel.clone();
    for round in 0..=ROUNDS {
        if round == ROUNDS {
            conversation.messages.push(message(Body::User {
                from: Speaker::Harness(helper.purpose.into()),
                parts: vec![helper.last_round.into()],
                images: Vec::new(),
            }));
        }
        let body = request(llm, helper, conversation, &tools, &mut cancel, usage).await?;
        let Body::Assistant { stop, parts, .. } = &body else {
            unreachable!("a stream assembles an assistant turn");
        };
        let calls: Vec<(String, String, String)> = parts
            .iter()
            .filter_map(|part| match part {
                AssistantPart::ToolCall {
                    call_id,
                    name,
                    arguments,
                    ..
                } => Some((call_id.clone(), name.clone(), arguments.clone())),
                _ => None,
            })
            .collect();
        if calls.is_empty() || round == ROUNDS {
            let text: String = parts
                .iter()
                .filter_map(|part| match part {
                    AssistantPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let text = text.trim().to_string();
            conversation.messages.push(message(body));
            return if text.is_empty() {
                Err(format!("{} gave no answer", helper.name))
            } else {
                Ok((text, reads))
            };
        }
        let stop = *stop;
        for part in parts {
            match part {
                AssistantPart::Text { text } if !text.trim().is_empty() => {
                    steps
                        .send(serde_json::json!({"kind": "text", "text": text}))
                        .await;
                }
                AssistantPart::ToolCall {
                    call_id,
                    name,
                    arguments,
                    ..
                } => {
                    steps
                        .send(serde_json::json!({
                            "kind": "call", "call_id": call_id, "name": name,
                            "arguments": arguments,
                        }))
                        .await;
                }
                _ => {}
            }
        }
        conversation.messages.push(message(body));
        for (call_id, name, arguments) in calls {
            let (content, is_error) = if stop == StopReason::Length {
                (
                    "Not run: the call was cut off at the output limit.".to_string(),
                    true,
                )
            } else if !allowed(&name) {
                let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
                let (last, rest) = names.split_last().expect("a helper has tools");
                (
                    format!(
                        "Not run: only {} and {last} are available, not {name}.",
                        rest.join(", ")
                    ),
                    true,
                )
            } else if let Err(refusal) = permitted(context, &name, &arguments).await {
                (refusal, true)
            } else {
                reads += 1;
                let answer = agent_tools::run(context, &name, &arguments)
                    .await
                    .unwrap_or_else(|| (format!("no tool named {name}"), true));
                // Images read here are not shown to the helper, nor kept
                // for the asking model.
                let mut shown = context.shown.lock().expect("shown lock");
                match shown.is_empty() {
                    true => answer,
                    false => {
                        shown.clear();
                        (
                            format!("{} (the image is not shown to {})", answer.0, helper.name),
                            answer.1,
                        )
                    }
                }
            };
            let shown: String = content.chars().take(SHOWN_RESULT_CHARS).collect();
            steps
                .send(serde_json::json!({
                    "kind": "result", "call_id": call_id, "content": shown,
                    "is_error": is_error,
                    "truncated": shown.len() < content.len(),
                }))
                .await;
            conversation.messages.push(message(Body::ToolResult {
                call_id,
                name,
                content,
                is_error,
                images: Vec::new(),
            }));
        }
    }
    unreachable!("the last round always answers")
}

/// Whether a helper's call may run: only when the project's must rules let
/// it run without asking, since a helper cannot ask the person, and only
/// inside the project and the thread's own files, and no file of secrets.
async fn permitted(context: &Context<'_>, name: &str, arguments: &str) -> Result<(), String> {
    let checked = match context.tuning.guard {
        true => {
            context
                .store
                .check(context.project, name, arguments, None)
                .await
        }
        false => Ok(Decision::Allow),
    };
    match checked {
        Ok(Decision::Allow) => {}
        Ok(Decision::Block(_)) => return Err("Blocked by a project rule.".into()),
        Ok(Decision::Ask(_)) => {
            return Err("Not run: a project rule asks the person first.".into());
        }
        Err(error) => {
            return Err(format!(
                "Not run: the rule check failed ({}).",
                error.message
            ));
        }
    }
    let secrets = agent_tools::access::secrets_read(name, arguments, context.folder);
    if !secrets.is_empty() {
        return Err(format!(
            "Not run: {} holds secrets, which only the person may let a model read.",
            secrets.join(", ")
        ));
    }
    let places = agent_tools::access::Places::of(context.store, context.session, context.folder);
    match agent_tools::access::outside(name, arguments, &places) {
        Some(outside) => Err(format!(
            "Not run: {}; only the project is searched here.",
            outside.describe()
        )),
        None => Ok(()),
    }
}

/// One request: the assistant turn it produced, or why there is none. A
/// debater's answer that breaks off after it started is asked once more, so
/// that one broken answer does not end the whole debate
/// (docs/evidence/debate.md).
async fn request(
    llm: &Llm,
    helper: &Helper,
    conversation: &Conversation,
    tools: &[ToolSpec],
    cancel: &mut watch::Receiver<bool>,
    usage: &mut TurnUsage,
) -> Result<Body, String> {
    let mut again = helper.purpose == crate::company::DEBATE;
    loop {
        let started = tokio::select! {
            started = llm.converse(conversation, tools) => started,
            () = crate::turn::cancelled(cancel) => return Err(stopped(helper)),
        };
        let mut stream =
            started.map_err(|error| format!("{} failed: {}", helper.name, error.message))?;
        let broken = loop {
            tokio::select! {
                next = stream.next() => match next {
                    Ok(Some(_)) => {}
                    Ok(None) => break None,
                    Err(error) => break Some(error.message),
                },
                () = crate::turn::cancelled(cancel) => {
                    usage.add_stream(&stream, helper.purpose);
                    return Err(stopped(helper));
                }
            }
        };
        usage.add_stream(&stream, helper.purpose);
        match broken {
            None => return Ok(stream.assistant()),
            Some(_) if again => again = false,
            Some(message) => return Err(format!("{} failed: {}", helper.name, message)),
        }
    }
}

fn stopped(helper: &Helper) -> String {
    format!("{} was stopped with the turn", helper.name)
}

fn message(body: Body) -> Message {
    Message {
        id: String::new(),
        body,
    }
}
