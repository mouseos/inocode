//! A debate of the open thread as the engine runs it: the `helper` events of its `debate` tool
//! call (who speaks, then what they answered) become one debate card in the chat, updated as the
//! speeches come. What the person writes to it goes to the engine with `debate/say`.

use crate::{AppState, AppWindow, Debate, DebateDesign, DebateState, DebateTurn, Message};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Shown while a debater has not answered yet ("考え中…").
const THINKING: i32 = 3;

struct Live {
    title: String,
    speakers: Vec<String>,
    turns: Rc<VecModel<DebateTurn>>,
    agreed: String,
    /// Debaters that said in a row that more talk will not bring agreement.
    stuck: usize,
}

thread_local! {
    static LIVE: RefCell<HashMap<String, Live>> = RefCell::new(HashMap::new());
}

/// One step of a debate (`debate/step`: the call's id and the helper's step).
pub(crate) fn on_step(app: &AppWindow, params: &Value) {
    let call = params
        .get("callId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let step = params.get("step").unwrap_or(&Value::Null);
    let text = |k: &str| {
        step.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let debate = LIVE.with(|live| {
        let mut live = live.borrow_mut();
        let d = live.entry(call.clone()).or_insert_with(|| Live {
            title: String::new(),
            speakers: Vec::new(),
            turns: Rc::new(VecModel::default()),
            agreed: String::new(),
            stuck: 0,
        });
        match text("kind").as_str() {
            "speaker" => {
                let name = text("name");
                if !d.speakers.contains(&name) {
                    d.speakers.push(name.clone());
                }
                let number = step
                    .get("line")
                    .and_then(Value::as_i64)
                    .map(|l| l as i32)
                    .unwrap_or(d.turns.row_count() as i32 + 1);
                d.turns.push(DebateTurn {
                    number,
                    speaker: name.into(),
                    verdict: THINKING,
                    ..Default::default()
                });
            }
            "started" if d.title.is_empty() => d.title = question(&text("question")),
            "ended" => {
                let at = (0..d.turns.row_count()).rev().find(|i| {
                    d.turns
                        .row_data(*i)
                        .is_some_and(|t| !t.mine && t.verdict == THINKING)
                });
                if let Some(at) = at {
                    let mut t = d.turns.row_data(at).unwrap_or_default();
                    let first = (0..at).all(|i| d.turns.row_data(i).is_some_and(|t| t.mine));
                    match step.get("error").and_then(Value::as_str) {
                        Some(error) => {
                            t.said = crate::i18n::trf("回答できませんでした: {}", &[&error]).into();
                            t.verdict = 5;
                        }
                        None => {
                            let speech = parse(&text("answer"));
                            t.verdict = if first { 0 } else { speech.verdict };
                            t.said = speech.said.into();
                            t.asked = speech.asked.into();
                            t.design = speech.design.into();
                            d.stuck = if speech.verdict == 5 { d.stuck + 1 } else { 0 };
                            if speech.verdict == 2 {
                                d.agreed = last_design(&d.turns, at);
                            }
                        }
                    }
                    d.turns.set_row_data(at, t);
                }
            }
            _ => {}
        }
        debate_of(d)
    });
    show(app, &call, debate);
}

/// What the person wrote to the debate open on its screen: a line of it at once, and the engine
/// reads it before the next speech.
pub(crate) fn on_send(app: &AppWindow, text: &str, reply_to: i32) {
    let state = app.global::<DebateState>();
    let turns = state.get_shown().turns;
    if let Some(v) = turns.as_any().downcast_ref::<VecModel<DebateTurn>>() {
        let at = v.row_count().saturating_sub(1);
        let number = v.row_data(at).map_or(1, |t| t.number);
        let quote: String = if reply_to > 0 {
            state.get_reply_quote().chars().take(30).collect()
        } else {
            String::new()
        };
        v.insert(
            at,
            DebateTurn {
                number,
                speaker: "あなた".into(),
                verdict: 1,
                said: text.into(),
                mine: true,
                reply_to,
                quote: quote.into(),
                ..Default::default()
            },
        );
    }
    let thread = crate::state::STATE.with(|s| s.borrow().active.clone());
    let reply = if reply_to > 0 {
        serde_json::json!(reply_to)
    } else {
        Value::Null
    };
    crate::settings_page::rpc(
        "debate.say",
        "debate/say",
        serde_json::json!({ "threadId": thread, "text": text, "replyTo": reply }),
    );
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag == "debate.say" {
        if let Err(e) = result {
            app.global::<AppState>()
                .set_status(crate::i18n::trf("議論に送信できませんでした: {}", &[&e]).into());
            app.global::<AppState>().set_status_level(2);
        }
    }
}

/// The question of the debate, from the first debater's prompt.
fn question(prompt: &str) -> String {
    let rest = prompt
        .split_once("Question to design for:")
        .map_or(prompt, |(_, q)| q);
    rest.trim()
        .split("\n\n")
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

struct Speech {
    verdict: i32,
    said: String,
    asked: String,
    design: String,
}

/// A debater's answer: its talk, then optional `Requests:` and `Design:` parts, and the verdict
/// on its last line (company.rs, DEBATE_INSTRUCTIONS).
fn parse(answer: &str) -> Speech {
    let mut body = answer.trim().to_string();
    let mut verdict = 1;
    if let Some((rest, last)) = body
        .rsplit_once('\n')
        .map(|(r, l)| (r.to_string(), l.trim().to_string()))
        .or_else(|| Some((String::new(), body.clone())))
    {
        let found = match last.as_str() {
            "VERDICT: AGREE" => Some(2),
            "VERDICT: CHANGES" => Some(1),
            "VERDICT: STUCK" => Some(5),
            _ => None,
        };
        if let Some(v) = found {
            verdict = v;
            body = rest;
        }
    }
    let (talk, design) = match body.find("Design:") {
        Some(at) => (
            body[..at].to_string(),
            body[at + "Design:".len()..].trim().to_string(),
        ),
        None => (body.clone(), String::new()),
    };
    let (said, asked) = match talk.find("Requests:") {
        Some(at) => (
            talk[..at].to_string(),
            talk[at + "Requests:".len()..].trim().to_string(),
        ),
        None => (talk, String::new()),
    };
    let said = said
        .trim()
        .trim_start_matches("Problems:")
        .trim()
        .to_string();
    Speech {
        verdict,
        said,
        asked,
        design,
    }
}

/// The latest design said before line `at`: the one an agreement accepts.
fn last_design(turns: &VecModel<DebateTurn>, at: usize) -> String {
    (0..at)
        .rev()
        .filter_map(|i| turns.row_data(i))
        .find(|t| !t.design.is_empty())
        .map(|t| t.design.to_string())
        .unwrap_or_default()
}

fn debate_of(d: &Live) -> Debate {
    let spoken = (0..d.turns.row_count())
        .filter(|i| {
            d.turns
                .row_data(*i)
                .is_some_and(|t| !t.mine && t.verdict != THINKING)
        })
        .count();
    let stopped = d.stuck >= 2;
    let designs = if stopped {
        d.speakers
            .iter()
            .filter_map(|s| {
                let design = (0..d.turns.row_count())
                    .rev()
                    .filter_map(|i| d.turns.row_data(i))
                    .find(|t| t.speaker.as_str() == s && !t.design.is_empty())?;
                Some(DebateDesign {
                    by: s.as_str().into(),
                    design: design.design,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    Debate {
        title: if d.title.is_empty() {
            crate::i18n::tr("議論").into()
        } else {
            d.title.as_str().into()
        },
        pair: d.speakers.join(" ⇄ ").into(),
        progress: if !d.agreed.is_empty() {
            crate::i18n::tr("合意").into()
        } else if stopped {
            crate::i18n::trf("発言 #{} で終了", &[&spoken]).into()
        } else {
            crate::i18n::trf("{} 番目", &[&spoken]).into()
        },
        turns: ModelRc::from(d.turns.clone()),
        agreed: d.agreed.as_str().into(),
        halt: if stopped { 2 } else { 0 },
        halt_note: if stopped {
            crate::i18n::tr("2 人とも続けて「これ以上議論しても合意できない」と判断しました。メイン担当が 2 人の設計から選ぶか、あなたに確認します。").into()
        } else {
            "".into()
        },
        designs: ModelRc::from(Rc::new(VecModel::from(designs))),
    }
}

/// Puts the debate in the chat (one card per debate call), and on its screen when it is open.
fn show(app: &AppWindow, call: &str, debate: Debate) {
    let id = format!("debate-{call}");
    crate::view::messages_with(app, |m| {
        match (0..m.row_count()).find(|i| m.row_data(*i).is_some_and(|r| r.id.as_str() == id)) {
            Some(i) => {
                if let Some(mut row) = m.row_data(i) {
                    row.debate = debate.clone();
                    m.set_row_data(i, row);
                }
            }
            None => m.push(Message {
                id: id.as_str().into(),
                role: "debate".into(),
                debate: debate.clone(),
                ..Default::default()
            }),
        }
    });
    let state = app.global::<DebateState>();
    if state.get_open() && state.get_shown().turns == debate.turns {
        state.set_shown(debate);
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    LIVE.with(|l| l.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_speech_is_split_into_talk_requests_design_and_verdict() {
        let s = parse("Problems: the token never expires.\nRequests:\nrun cargo test\nDesign:\nExpire in 15 minutes.\nVERDICT: CHANGES");
        assert_eq!(
            (
                s.verdict,
                s.said.as_str(),
                s.asked.as_str(),
                s.design.as_str()
            ),
            (
                1,
                "the token never expires.",
                "run cargo test",
                "Expire in 15 minutes."
            )
        );
        assert_eq!(parse("Fine as it is.\nVERDICT: AGREE").verdict, 2);
        assert_eq!(parse("VERDICT: STUCK").verdict, 5);
        assert_eq!(
            question(
                "Question to design for:\nHow to expire tokens?\n\nYou write the first design."
            ),
            "How to expire tokens?"
        );
    }
}
