//! The turns a model refused, left out of what that model is sent from the
//! next turn on (docs/evidence/refusal-fallback.md).

use std::collections::{BTreeSet, HashSet};

use crate::conversation::{AssistantPart, Body, Message, Origin, Speaker, StopReason};
use crate::store::StoredMessage;

/// Kind of the note that stands for a turn left out.
const KIND: &str = "left-out-turn";

/// A turn `by` refused: its messages, by their stored positions, and the
/// note `by` is given instead.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RefusedTurn {
    by: Origin,
    first: i64,
    last: i64,
    note: String,
}

/// The refused turns of a thread's whole stored history, one entry for each
/// model that refused the turn. A turn runs from the person's message to
/// their next one; a message sent while tools ran belongs to the turn it
/// was sent into.
pub(crate) fn refused_turns(stored: &[StoredMessage]) -> Vec<RefusedTurn> {
    let starts = starts(stored);
    let ends = starts.iter().skip(1).copied().chain([stored.len()]);
    let segments: Vec<&[StoredMessage]> = starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| &stored[start..end])
        .collect();
    let mut turns = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        let mut by: Vec<&Origin> = Vec::new();
        for item in *segment {
            if let Body::Assistant {
                origin,
                stop: StopReason::Refused,
                ..
            } = &item.message.body
            {
                if !by.contains(&origin) {
                    by.push(origin);
                }
            }
        }
        for origin in by {
            let mut messages: Vec<&StoredMessage> = segment.iter().collect();
            for later in &segments[index + 1..] {
                let sent_while_tools_ran = messages
                    .last()
                    .is_some_and(|last| matches!(last.message.body, Body::ToolResult { .. }));
                let answered = later.iter().any(|item| {
                    matches!(&item.message.body, Body::Assistant { origin: other, .. } if other == origin)
                });
                if !sent_while_tools_ran || answered {
                    break;
                }
                messages.extend(later.iter());
            }
            turns.push(RefusedTurn {
                by: origin.clone(),
                first: messages[0].seq,
                last: messages[messages.len() - 1].seq,
                note: note(&messages),
            });
        }
    }
    turns
}

/// Where the person's turns start: at their message, or at the quote of the
/// message it replies to. Messages sent one right after another are one.
pub(crate) fn starts(stored: &[StoredMessage]) -> Vec<usize> {
    let person = |index: usize| {
        matches!(
            &stored[index].message.body,
            Body::User {
                from: Speaker::Person,
                ..
            }
        )
    };
    let quote = |index: usize| {
        matches!(
            &stored[index].message.body,
            Body::User { from: Speaker::Harness(kind), .. } if kind == crate::turn::REPLY_KIND
        )
    };
    (0..stored.len())
        .filter(|&index| person(index) && (index == 0 || !person(index - 1)))
        .map(|index| match index > 0 && quote(index - 1) {
            true => index - 1,
            false => index,
        })
        .collect()
}

/// What stands for a turn left out: who answered it and the files its edit
/// tools changed.
fn note(messages: &[&StoredMessage]) -> String {
    let mut failed = HashSet::new();
    let mut answered_by = None;
    for item in messages {
        match &item.message.body {
            Body::ToolResult {
                call_id,
                is_error: true,
                ..
            } => {
                failed.insert(call_id.as_str());
            }
            Body::Assistant {
                origin,
                stop: StopReason::Completed | StopReason::ToolUse | StopReason::Length,
                ..
            } => answered_by = Some(origin.model.as_str()),
            _ => {}
        }
    }
    let mut tally = crate::estimate::Tally::default();
    for item in messages {
        let Body::Assistant {
            stop: StopReason::Completed | StopReason::ToolUse | StopReason::Length,
            parts,
            ..
        } = &item.message.body
        else {
            continue;
        };
        for part in parts {
            if let AssistantPart::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } = part
            {
                if !failed.contains(call_id.as_str()) {
                    tally.add(name, arguments, std::time::Duration::ZERO);
                }
            }
        }
    }
    let files: BTreeSet<String> = tally.edited;
    let mut note = match answered_by {
        Some(model) => format!(
            "One turn of this thread was handled by another model ({model}); its messages \
             are left out here."
        ),
        None => {
            "One turn of this thread got no answer; its messages are left out here.".to_string()
        }
    };
    if !files.is_empty() {
        let files: Vec<String> = files.into_iter().collect();
        note.push_str(&format!(
            " Files its edit tools changed: {}. Read them again before relying on what you \
             know of them.",
            files.join(", ")
        ));
    }
    note
}

/// Whether one of `turns` was refused by `origin`.
pub(crate) fn any_by(turns: &[RefusedTurn], origin: &Origin) -> bool {
    turns.iter().any(|turn| turn.by == *origin)
}

/// `messages`, stored at `seqs`, as `origin` is sent them: each turn it
/// refused is replaced by its note. A message past the end of `seqs` is not
/// stored and stays, as does a compaction's summary. The note takes the
/// turn's last position, so that a compaction which replaces it covers the
/// whole turn.
pub(crate) fn without(
    turns: &[RefusedTurn],
    origin: &Origin,
    messages: &[Message],
    seqs: &[i64],
) -> Vec<(i64, Message)> {
    let mut noted = HashSet::new();
    let mut sent = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        let Some(&seq) = seqs.get(index) else {
            sent.push((i64::MAX, message.clone()));
            continue;
        };
        let turn = turns
            .iter()
            .find(|turn| turn.by == *origin && (turn.first..=turn.last).contains(&seq))
            .filter(|_| crate::compaction::replaced_up_to(message).is_none());
        match turn {
            None => sent.push((seq, message.clone())),
            Some(turn) if noted.insert(turn.first) => sent.push((
                turn.last,
                Message {
                    id: format!("left-out-{}", turn.first),
                    body: Body::User {
                        from: Speaker::Harness(KIND.to_string()),
                        parts: vec![turn.note.clone()],
                        images: Vec::new(),
                    },
                },
            )),
            Some(_) => {}
        }
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderKind;

    fn origin(model: &str) -> Origin {
        Origin {
            format: ProviderKind::OpenAi,
            model: model.to_string(),
        }
    }

    fn user(from: Speaker, text: &str) -> Body {
        Body::User {
            from,
            parts: vec![text.to_string()],
            images: Vec::new(),
        }
    }

    fn person(text: &str) -> Body {
        user(Speaker::Person, text)
    }

    fn answer(model: &str, stop: StopReason, text: &str) -> Body {
        Body::Assistant {
            origin: origin(model),
            stop,
            parts: vec![AssistantPart::Text {
                text: text.to_string(),
            }],
        }
    }

    fn write(model: &str, call_id: &str, path: &str, is_error: bool) -> [Body; 2] {
        [
            Body::Assistant {
                origin: origin(model),
                stop: StopReason::ToolUse,
                parts: vec![AssistantPart::ToolCall {
                    call_id: call_id.to_string(),
                    name: crate::edit::WRITE.to_string(),
                    arguments: serde_json::json!({"path": path, "content": "x"}).to_string(),
                    replay: None,
                }],
            },
            Body::ToolResult {
                call_id: call_id.to_string(),
                name: crate::edit::WRITE.to_string(),
                content: "written".to_string(),
                is_error,
                images: Vec::new(),
            },
        ]
    }

    fn stored(bodies: Vec<Body>) -> Vec<StoredMessage> {
        bodies
            .into_iter()
            .zip(1..)
            .map(|(body, seq)| StoredMessage {
                seq,
                created: 0,
                message: Message {
                    id: seq.to_string(),
                    body,
                },
            })
            .collect()
    }

    /// What `model` is sent of `stored`: positions and texts.
    fn sent(model: &str, stored: &[StoredMessage]) -> Vec<(i64, String)> {
        let (seqs, messages): (Vec<i64>, Vec<Message>) =
            crate::compaction::assemble(stored.to_vec())
                .into_iter()
                .unzip();
        without(&refused_turns(stored), &origin(model), &messages, &seqs)
            .into_iter()
            .map(|(seq, message)| (seq, serde_json::to_string(&message.body).unwrap()))
            .collect()
    }

    #[test]
    fn a_model_gets_a_note_for_the_turn_it_refused_and_others_get_it_whole() {
        let mut bodies = vec![
            person("first"),
            answer("main", StopReason::Completed, "done"),
            user(Speaker::Harness(crate::turn::REPLY_KIND.into()), "> quoted"),
            person("trigger"),
            answer("main", StopReason::Refused, "no"),
        ];
        bodies.extend(write("other", "c1", "src/a.rs", false));
        bodies.extend(write("other", "c2", "src/b.rs", true));
        // Sent while the other model's tools ran: the same turn.
        bodies.push(person("also this"));
        bodies.push(answer("other", StopReason::Completed, "written"));
        bodies.push(person("next"));
        let stored = stored(bodies);

        let main = sent("main", &stored);
        let seqs: Vec<i64> = main.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(seqs, [1, 2, 11, 12]);
        let note = &main[2].1;
        assert!(note.contains("another model (other)"), "{note}");
        assert!(
            note.contains("src/a.rs") && !note.contains("src/b.rs"),
            "{note}"
        );
        assert_eq!(sent("other", &stored).len(), stored.len());
    }

    #[test]
    fn a_turn_stopped_at_its_tools_does_not_take_the_next_one_along() {
        let mut bodies = vec![person("trigger"), answer("main", StopReason::Refused, "")];
        bodies.extend(write("other", "c1", "a", false));
        bodies.push(person("next"));
        bodies.push(answer("main", StopReason::Completed, "fine"));
        let main = sent("main", &stored(bodies));
        let seqs: Vec<i64> = main.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(seqs, [4, 5, 6]);
    }

    #[test]
    fn a_refused_turn_stays_left_out_after_a_compaction() {
        let main = sent(
            "main",
            &stored(vec![
                person("trigger"),
                answer("main", StopReason::Refused, "no"),
                answer("other", StopReason::Completed, "one"),
                person("next"),
                answer("main", StopReason::Completed, "two"),
                user(Speaker::Harness("compaction:3".into()), "summary"),
            ]),
        );
        let seqs: Vec<i64> = main.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(seqs, [3, 6, 4, 5]);
        assert!(
            main.iter().all(|(_, text)| !text.contains("trigger")),
            "{main:?}"
        );
    }
}
