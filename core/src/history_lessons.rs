//! Lessons and rules drawn from a thread imported from another harness,
//! when the person chooses it (docs/evidence/harness-import.md). A model
//! reads the conversation in parts and proposes what went wrong and what
//! the person asked to keep to; each lesson and each rule waits as a
//! candidate, as a lesson the model proposes during work does. A rule is
//! kept only as words the person wrote, found in their messages.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::conversation::{AssistantPart, Body, Conversation, Message, Speaker, StopReason};
use crate::store::{NewNote, NoteKind, ProjectId, SessionId, Source, Store};
use crate::{ErrorInfo, JsonOutput, Llm};

/// Characters of the conversation a request holds at most.
const PART_CHARS: usize = 60_000;
/// Characters of a call's result shown in the conversation.
const RESULT_CHARS: usize = 1_000;

const INSTRUCTIONS: &str = "The text below is part of a conversation between a person and a \
coding agent of another tool. Find two things in it.
- lessons: where something failed or went wrong and what avoided it, as the situation (when), \
what to do (do) and the cause (because). Leave out a failure whose cause the error message \
itself states, and never turn a failure into a general ban: name the condition under which the \
action fails. Only what holds for later work, not one-off steps of this task.
- rules: what the person told the agent to always or never do, as standing instructions for \
later work, not requests for this task only. Give each as the person's exact words (quote), \
copied from a PERSON message, and the rule in a short sentence (rule).
Return empty lists when there is nothing of the kind.";

/// What was drawn from a thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drawn {
    pub lessons: usize,
    pub rules: usize,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    lessons: Vec<Lesson>,
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
struct Lesson {
    when: String,
    #[serde(rename = "do")]
    action: String,
    because: String,
}

#[derive(Deserialize)]
struct Rule {
    quote: String,
}

fn schema() -> Value {
    let text = json!({"type": "string"});
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["lessons", "rules"],
        "properties": {
            "lessons": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["when", "do", "because"],
                "properties": {"when": text, "do": text, "because": text}
            }},
            "rules": {"type": "array", "items": {
                "type": "object", "additionalProperties": false,
                "required": ["rule", "quote"],
                "properties": {"rule": text, "quote": text}
            }}
        }
    })
}

/// The conversation of `bodies` as text, in parts of at most
/// [`PART_CHARS`], and the person's messages together.
fn transcript(bodies: &[Body]) -> (Vec<String>, String) {
    let mut parts = vec![String::new()];
    let mut person = String::new();
    for body in bodies {
        let line = match body {
            Body::User {
                from: Speaker::Person,
                parts,
                ..
            } => {
                let text = parts.join("\n");
                person.push_str(&text);
                person.push('\n');
                format!("PERSON: {text}")
            }
            Body::User { .. } => continue,
            Body::Assistant { parts, .. } => {
                let shown: Vec<String> = parts
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::Text { text } => Some(text.clone()),
                        AssistantPart::ToolCall {
                            name, arguments, ..
                        } => Some(format!(
                            "(calls {name} {})",
                            crate::shell::cut(arguments, RESULT_CHARS)
                        )),
                        AssistantPart::Reasoning { .. } => None,
                    })
                    .collect();
                format!("AGENT: {}", shown.join("\n"))
            }
            Body::ToolResult {
                name,
                content,
                is_error,
                ..
            } => format!(
                "RESULT of {name}{}: {}",
                if *is_error { " (failed)" } else { "" },
                crate::shell::cut(content, RESULT_CHARS)
            ),
        };
        let last = parts.last_mut().expect("a part");
        if !last.is_empty() && last.len() + line.len() > PART_CHARS {
            parts.push(String::new());
        }
        let last = parts.last_mut().expect("a part");
        last.push_str(&crate::shell::cut(&line, PART_CHARS));
        last.push('\n');
    }
    parts.retain(|part| !part.is_empty());
    (parts, person)
}

async fn ask(llm: &Llm, part: &str) -> Result<Answer, String> {
    let conversation = Conversation {
        system: Some(INSTRUCTIONS.to_string()),
        messages: vec![Message {
            id: "conversation".to_string(),
            body: Body::User {
                from: Speaker::Harness("history-lessons".to_string()),
                parts: vec![format!(
                    "----- CONVERSATION START -----\n{part}----- CONVERSATION END -----"
                )],
                images: Vec::new(),
            },
        }],
    };
    let output = JsonOutput {
        name: "history_lessons".to_string(),
        schema: schema(),
    };
    let mut stream = llm
        .converse_json(&conversation, &output)
        .await
        .map_err(|error| error.message)?;
    let mut answer = String::new();
    while let Some(delta) = stream.next().await.map_err(|error| error.message)? {
        answer.push_str(&delta);
    }
    if let Body::Assistant {
        stop: StopReason::Length,
        ..
    } = stream.assistant()
    {
        return Err("the answer reached the output limit".to_string());
    }
    serde_json::from_str(&answer)
        .map_err(|error| format!("the answer is not the asked JSON: {error}"))
}

/// Draws lessons and rules from the thread `session` with `llm`, storing
/// each as a candidate in `project`.
pub async fn draw(
    store: &Store,
    session: SessionId,
    project: Option<ProjectId>,
    llm: &Llm,
) -> Result<Drawn, ErrorInfo> {
    let stored = store.since(session, 0, usize::MAX).await?;
    let bodies: Vec<Body> = stored
        .into_iter()
        .map(|stored| stored.message.body)
        .collect();
    let (parts, person) = transcript(&bodies);
    let mut drawn = Drawn::default();
    for part in parts {
        let answer = ask(llm, &part)
            .await
            .map_err(|error| ErrorInfo::new("extraction_failed", error))?;
        for lesson in answer.lessons {
            let (when, action, because) = (
                lesson.when.trim(),
                lesson.action.trim(),
                lesson.because.trim(),
            );
            if when.is_empty() || action.is_empty() || because.is_empty() {
                continue;
            }
            store
                .add_note(NewNote {
                    project,
                    kind: NoteKind::Lesson,
                    title: crate::agent_tools::cut_title(action),
                    summary: because.to_string(),
                    keywords: format!("{when} {action}"),
                    condition: when.to_string(),
                    body: format!("When: {when}\nDo: {action}\nBecause: {because}"),
                    source: Source::Model,
                    tags: Vec::new(),
                })
                .await?;
            drawn.lessons += 1;
        }
        for rule in answer.rules {
            let quote = rule.quote.trim();
            if !crate::rules_import::quotes(&person, quote) {
                continue;
            }
            store.propose_rule(project, quote).await?;
            drawn.rules += 1;
        }
    }
    Ok(drawn)
}

/// The person's answer on drawing lessons and rules from an imported
/// thread: whether to, and the model to do it with (`provider/model`, or a
/// model of the thread's provider) instead of the thread's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub extract: bool,
    pub model: Option<String>,
}

impl crate::Core {
    /// Where the thread was imported from and whether lessons and rules
    /// were drawn from it, for `thread/read`; `null` for a thread made here.
    pub async fn thread_import(&self, thread: SessionId) -> Result<Value, ErrorInfo> {
        Ok(match self.store()?.import_of(thread).await? {
            Some(imported) => json!({
                "source": imported.source,
                "origin": imported.origin,
                "extraction": imported.extraction.as_str(),
            }),
            None => Value::Null,
        })
    }

    /// The model that draws from `thread`: `model` when given, else the
    /// thread's.
    async fn drawing_model(
        &self,
        thread: SessionId,
        model: Option<&str>,
    ) -> Result<std::sync::Arc<Llm>, ErrorInfo> {
        let settings = self.settings().await?;
        let chosen = crate::Choice::of(&self.thread_choice(thread).await?, &settings.default);
        let choice = match model {
            None => chosen,
            Some(model) => {
                let (provider, model) = match model.split_once('/') {
                    Some((provider, model)) => (Some(provider.to_string()), model.to_string()),
                    None => (None, model.to_string()),
                };
                chosen.role(&crate::settings::Role {
                    provider,
                    model: Some(model),
                    effort: None,
                })
            }
        };
        self.client(&settings, &choice)
    }

    /// `thread/extract {thread_id, extract, model?}`: keeps the person's
    /// answer for the imported `thread` and, when they chose it, draws its
    /// lessons and rules now.
    pub async fn extract_imported(
        &self,
        thread: SessionId,
        choice: &Choice,
    ) -> Result<Value, ErrorInfo> {
        use crate::store_imports::Extraction;
        let store = self.store()?;
        if store.import_of(thread).await?.is_none() {
            return Err(ErrorInfo::new(
                "invalid_params",
                "the thread was not imported from another harness",
            ));
        }
        if !choice.extract {
            store.set_extraction(thread, Extraction::Declined).await?;
            return Ok(json!({ "extraction": "declined" }));
        }
        let llm = self.drawing_model(thread, choice.model.as_deref()).await?;
        let project = store.session_project(thread).await?.map(|(id, _)| id);
        let drawn = draw(store, thread, project, &llm).await?;
        store.set_extraction(thread, Extraction::Done).await?;
        Ok(json!({ "extraction": "done", "lessons": drawn.lessons, "rules": drawn.rules }))
    }

    /// The answer a turn heard on the imported `thread`: kept, and when it
    /// is to draw, drawn after the turn without holding the thread up; a
    /// failure leaves it to be asked again.
    pub(crate) async fn after_extraction_answer(
        &self,
        thread: SessionId,
        choice: &Choice,
        warnings: &mut Vec<String>,
    ) {
        use crate::store_imports::Extraction;
        let Ok(store) = self.store() else {
            return;
        };
        if !choice.extract {
            if let Err(error) = store.set_extraction(thread, Extraction::Declined).await {
                warnings.push(format!(
                    "the answer on drawing lessons was not kept: {}",
                    error.message
                ));
            }
            return;
        }
        let llm = match self.drawing_model(thread, choice.model.as_deref()).await {
            Ok(llm) => llm,
            Err(error) => {
                warnings.push(format!(
                    "lessons and rules were not drawn: {}",
                    error.message
                ));
                return;
            }
        };
        let project = match store.session_project(thread).await {
            Ok(project) => project.map(|(id, _)| id),
            Err(error) => {
                warnings.push(format!(
                    "lessons and rules were not drawn: {}",
                    error.message
                ));
                return;
            }
        };
        if let Err(error) = store.set_extraction(thread, Extraction::Done).await {
            warnings.push(format!(
                "lessons and rules were not drawn: {}",
                error.message
            ));
            return;
        }
        let store = store.clone();
        let activity = self.activity.clone();
        tokio::spawn(async move {
            let told = match draw(&store, thread, project, &llm).await {
                Ok(drawn) => json!({
                    "kind": "extraction", "state": "done",
                    "lessons": drawn.lessons, "rules": drawn.rules,
                }),
                Err(error) => {
                    eprintln!(
                        "inocode: lessons and rules of thread {} were not drawn: {}",
                        thread.0, error.message
                    );
                    let _ = store.set_extraction(thread, Extraction::Undecided).await;
                    json!({ "kind": "extraction", "state": "failed", "error": error.message })
                }
            };
            let _ = activity.send((thread, crate::Activity::Background(told)));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_conversation_is_shown_in_parts_with_the_persons_words_apart() {
        let origin = crate::conversation::Origin {
            format: crate::ProviderKind::OpenAi,
            model: "m".to_string(),
        };
        let bodies = vec![
            Body::User {
                from: Speaker::Person,
                parts: vec!["Always run the tests.".to_string()],
                images: Vec::new(),
            },
            Body::Assistant {
                origin: origin.clone(),
                stop: StopReason::ToolUse,
                parts: vec![AssistantPart::ToolCall {
                    call_id: "c".to_string(),
                    name: "shell".to_string(),
                    arguments: "{\"command\":\"cargo test\"}".to_string(),
                    replay: None,
                }],
            },
            Body::ToolResult {
                call_id: "c".to_string(),
                name: "shell".to_string(),
                content: "x".repeat(PART_CHARS),
                is_error: true,
                images: Vec::new(),
            },
            Body::User {
                from: Speaker::Harness("state".to_string()),
                parts: vec!["hidden".to_string()],
                images: Vec::new(),
            },
        ];
        let (parts, person) = transcript(&bodies);
        assert_eq!(person, "Always run the tests.\n");
        let all = parts.join("");
        assert!(all.contains("PERSON: Always run the tests."));
        assert!(all.contains("AGENT: (calls shell {\"command\":\"cargo test\"})"));
        assert!(all.contains("RESULT of shell (failed): "));
        assert!(!all.contains("hidden"));
        assert!(all.len() < PART_CHARS);
    }
}
