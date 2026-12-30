//! Translating the screen's text into another language with an LLM, and sending a made
//! translation to the inocode repository as a pull request (docs/evidence/gui-languages.md).
//! The screen keeps the files; this side only translates a batch of texts and opens the pull
//! request through the GitHub CLI (`gh`), signed in as the person.

use serde::Deserialize;
use serde_json::{json, Value};

use crate::conversation::{Body, Conversation, Message, Speaker, StopReason};
use crate::{ErrorInfo, JsonOutput, Llm};

/// The most texts one request may carry; the screen sends its texts in batches this size.
pub const BATCH: usize = 120;

/// The repository a translation is proposed to.
const REPOSITORY: &str = "mouseos/inocode";

const INSTRUCTIONS: &str = "You translate the user interface of inocode, a desktop app for \
coding with AI agents, from Japanese into the language the user names. You get a JSON array of \
Japanese interface texts: button labels, menu items, settings, status lines and messages. \
Answer with a JSON object whose `translations` array has exactly one translation for each \
text, in the same order. Keep every placeholder exactly as written: `{}`, `{0}`, `{1}`, \
`{name}`. Keep product and model names, file names, paths, commands, keyboard keys, code, \
URLs, `@` mentions and symbols such as ✓ … → as they are. Keep line breaks. Use the short, \
plain wording interface texts use in that language, the form its desktop software uses for \
buttons and menus, and the same word for the same Japanese term every time. When a text is \
only a symbol, a number or a name, repeat it unchanged.";

#[derive(Deserialize)]
struct Answer {
    translations: Vec<String>,
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "translations": { "type": "array", "items": { "type": "string" } }
        },
        "required": ["translations"],
        "additionalProperties": false
    })
}

/// `texts` (Japanese) in `language` (a name or a code, as the person wrote it), in order.
pub async fn translate(
    llm: &Llm,
    language: &str,
    texts: &[String],
) -> Result<Vec<String>, ErrorInfo> {
    if texts.len() > BATCH {
        return Err(ErrorInfo::new(
            "invalid_params",
            format!("at most {BATCH} texts at once"),
        ));
    }
    let conversation = Conversation {
        system: Some(INSTRUCTIONS.to_string()),
        messages: vec![Message {
            id: "texts".to_string(),
            body: Body::User {
                from: Speaker::Harness("ui-locale".to_string()),
                parts: vec![format!(
                    "Translate into: {language}\n\n{}",
                    serde_json::to_string_pretty(texts).unwrap_or_default()
                )],
                images: Vec::new(),
            },
        }],
    };
    let output = JsonOutput {
        name: "ui_translations".to_string(),
        schema: schema(),
    };
    let mut stream = llm.converse_json(&conversation, &output).await?;
    let mut answer = String::new();
    while let Some(delta) = stream.next().await? {
        answer.push_str(&delta);
    }
    if let Body::Assistant {
        stop: StopReason::Length,
        ..
    } = stream.assistant()
    {
        return Err(ErrorInfo::new("llm", "the answer reached the output limit"));
    }
    let answer: Answer = serde_json::from_str(json_part(&answer)).map_err(|error| {
        ErrorInfo::new("llm", format!("the answer is not the asked JSON: {error}"))
    })?;
    if answer.translations.len() != texts.len() {
        return Err(ErrorInfo::new(
            "llm",
            format!(
                "the answer has {} translations for {} texts",
                answer.translations.len(),
                texts.len()
            ),
        ));
    }
    Ok(texts
        .iter()
        .zip(answer.translations)
        .map(|(text, translated)| {
            if usable(text, &translated) {
                translated
            } else {
                String::new()
            }
        })
        .collect())
}

/// The JSON object in an answer. Anthropic's Messages API gets no schema (core/src/llm.rs), and
/// Claude may put the object in a ```json block or after a sentence.
fn json_part(answer: &str) -> &str {
    match (answer.find('{'), answer.rfind('}')) {
        (Some(start), Some(end)) if start < end => &answer[start..=end],
        _ => answer,
    }
}

/// Whether `translated` can stand for `text`; else the text stays untranslated. A lost or
/// added placeholder would show the wrong value, and the screen takes a text ending in `…` as
/// something still going on (gui/src/client/parse.rs `is_running`).
fn usable(text: &str, translated: &str) -> bool {
    same_placeholders(text, translated) && text.ends_with('…') == translated.ends_with('…')
}

/// Whether both texts have the same `{…}` placeholders, in any order.
fn same_placeholders(a: &str, b: &str) -> bool {
    fn of(text: &str) -> Vec<&str> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            if let Some(escaped) = after.strip_prefix('{') {
                rest = escaped;
                continue;
            }
            match after.find('}') {
                Some(close) => {
                    found.push(&after[..close]);
                    rest = &after[close + 1..];
                }
                None => break,
            }
        }
        found.sort_unstable();
        found
    }
    of(a) == of(b)
}

/// Proposes the translation `po` (the `.po` file's text) for the language `code` to the
/// inocode repository: forks it to the person's account when needed, puts the file on a new
/// branch there and opens a pull request. Uses the GitHub CLI signed in as the person. Returns
/// the pull request's address.
pub async fn pull_request(code: &str, name: &str, po: &str) -> Result<String, ErrorInfo> {
    if code.is_empty()
        || !code
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ErrorInfo::new(
            "invalid_params",
            "the language code may have only letters, digits, - and _",
        ));
    }
    let user = gh(&["api", "user", "--jq", ".login"]).await?;
    let user = user.trim().to_string();
    gh(&["repo", "fork", REPOSITORY, "--clone=false"]).await?;
    let fork = format!("{user}/inocode");
    let base = gh(&[
        "api",
        &format!("repos/{REPOSITORY}"),
        "--jq",
        ".default_branch",
    ])
    .await?;
    let base = base.trim().to_string();
    let head = gh(&[
        "api",
        &format!("repos/{REPOSITORY}/git/ref/heads/{base}"),
        "--jq",
        ".object.sha",
    ])
    .await?;
    let branch = format!(
        "locale-{code}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    );
    gh(&[
        "api",
        &format!("repos/{fork}/git/refs"),
        "-f",
        &format!("ref=refs/heads/{branch}"),
        "-f",
        &format!("sha={}", head.trim()),
    ])
    .await?;
    let path = format!("gui/locales/{code}.po");
    let existing = gh(&[
        "api",
        &format!("repos/{fork}/contents/{path}?ref={branch}"),
        "--jq",
        ".sha",
    ])
    .await
    .ok();
    let content = base64(po.as_bytes());
    let message = format!("Add the {name} ({code}) translation of the screen");
    let mut put = vec![
        "api".to_string(),
        "-X".to_string(),
        "PUT".to_string(),
        format!("repos/{fork}/contents/{path}"),
        "-f".to_string(),
        format!("message={message}"),
        "-f".to_string(),
        format!("content={content}"),
        "-f".to_string(),
        format!("branch={branch}"),
    ];
    if let Some(sha) = existing
        .map(|sha| sha.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        put.push("-f".to_string());
        put.push(format!("sha={sha}"));
    }
    gh(&put.iter().map(String::as_str).collect::<Vec<_>>()).await?;
    let body = format!(
        "The {name} ({code}) translation of the screen's text, made in inocode with an LLM \
         (the model is named in the file's `X-Translated-By`). It has not been reviewed by a \
         person who reads {name} yet.\n\nNew languages are added to `BUILT_IN` in \
         `gui/src/i18n.rs` by a maintainer."
    );
    let url = gh(&[
        "pr",
        "create",
        "--repo",
        REPOSITORY,
        "--base",
        &base,
        "--head",
        &format!("{user}:{branch}"),
        "--title",
        &message,
        "--body",
        &body,
    ])
    .await?;
    Ok(url.trim().to_string())
}

/// The `msgid`s of a `.po` file (the header left out), in order.
pub fn po_messages(po: &str) -> Vec<String> {
    let mut messages = Vec::new();
    let mut current: Option<String> = None;
    for line in po.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("msgid ") {
            current = Some(po_unquote(rest));
        } else if line.starts_with('"') {
            if let Some(id) = current.as_mut() {
                id.push_str(&po_unquote(line));
            }
        } else if line.starts_with("msgstr ") {
            if let Some(id) = current.take().filter(|id| !id.is_empty()) {
                messages.push(id);
            }
        }
    }
    messages
}

fn po_unquote(quoted: &str) -> String {
    let inner = quoted
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_default();
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn po_quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A `.po` file for `code` with `messages` and their translations (empty: untranslated).
pub fn po_file(
    code: &str,
    name: &str,
    model: &str,
    messages: &[String],
    translations: &[String],
) -> String {
    let mut out = format!(
        "msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\"Language: {code}\\n\"\n\"Language-Name: {name}\\n\"\n\"X-Translated-By: {model}\\n\"\n"
    );
    for (index, message) in messages.iter().enumerate() {
        let translated = translations.get(index).map_or("", String::as_str);
        out.push_str(&format!(
            "\nmsgid {}\nmsgstr {}\n",
            po_quote(message),
            po_quote(translated)
        ));
    }
    out
}

/// Runs the GitHub CLI and returns what it printed.
async fn gh(arguments: &[&str]) -> Result<String, ErrorInfo> {
    let output = tokio::process::Command::new("gh")
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|error| {
            ErrorInfo::new(
                "gh",
                format!("the GitHub CLI (gh) could not be run: {error}. Install it and sign in with `gh auth login`."),
            )
        })?;
    if !output.status.success() {
        return Err(ErrorInfo::new(
            "gh",
            format!(
                "gh {}: {}",
                arguments.first().copied().unwrap_or_default(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

impl crate::Core {
    /// `locale/translate {language, texts, model?}`: `texts` in `language`, with `model`
    /// (`provider/model`, or a model of the default provider) or the default model.
    pub async fn translate_screen(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let language = params
            .get("language")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|language| !language.is_empty())
            .ok_or_else(|| ErrorInfo::new("invalid_params", "\"language\" names the language"))?;
        let texts: Vec<String> = params
            .get("texts")
            .and_then(Value::as_array)
            .ok_or_else(|| ErrorInfo::new("invalid_params", "\"texts\" is a list of texts"))?
            .iter()
            .map(|text| text.as_str().unwrap_or_default().to_string())
            .collect();
        let settings = self.settings().await?;
        let default = crate::Choice::of(&Default::default(), &settings.default);
        let choice = match params
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
        {
            None => default,
            Some(model) => {
                let (provider, model) = match model.split_once('/') {
                    Some((provider, model)) => (Some(provider.to_string()), model.to_string()),
                    None => (None, model.to_string()),
                };
                default.role(&crate::settings::Role {
                    provider,
                    model: Some(model),
                    effort: None,
                })
            }
        };
        let llm = self.client(&settings, &choice)?;
        let translations = translate(&llm, language, &texts).await?;
        Ok(json!({ "translations": translations, "model": llm.model() }))
    }

    /// `locale/pullRequest {code, name, po}`: proposes the translation to the inocode
    /// repository; `{url}` of the pull request.
    pub async fn propose_screen_language(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
        if text("po").is_empty() {
            return Err(ErrorInfo::new(
                "invalid_params",
                "\"po\" is the translation file",
            ));
        }
        let url = pull_request(text("code"), text("name"), text("po")).await?;
        Ok(json!({ "url": url }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_po_file_written_here_gives_back_its_messages() {
        let messages = vec!["保存".to_string(), "二\n\"行\"".to_string()];
        let po = po_file("en", "English", "m", &messages, &["Save".to_string()]);
        assert_eq!(po_messages(&po), messages);
        assert!(po.contains("msgstr \"Save\""), "{po}");
    }

    #[test]
    fn placeholders_must_match() {
        assert!(same_placeholders("{} 件中 {} 件", "{} of {}"));
        assert!(same_placeholders("{0} と {1}", "{1} and {0}"));
        assert!(same_placeholders("{{x}}", "x"));
        assert!(!same_placeholders("{} 件", "items"));
        assert!(!same_placeholders("件", "{} items"));
    }

    #[test]
    fn the_object_is_read_out_of_a_code_block() {
        assert_eq!(
            json_part("```json\n{\"translations\": []}\n```"),
            "{\"translations\": []}"
        );
        assert_eq!(json_part("{\"a\": 1}"), "{\"a\": 1}");
        assert_eq!(json_part("no object"), "no object");
    }

    #[test]
    fn a_text_still_going_on_keeps_its_ellipsis() {
        assert!(usable("思考しています…", "Thinking…"));
        assert!(!usable("思考しています…", "Thinking..."));
        assert!(!usable("完了", "Done…"));
    }
}
