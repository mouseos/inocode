//! The person's answers on starting the servers a project's
//! `.inocode/mcp.json` names (docs/evidence/mcp-client.md): kept in
//! `mcp-trust.json` beside `mcp.json`, by project folder, with the SHA-256 of
//! the file they were given for, so a changed file is asked about again.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::store::Store;

/// The project's own MCP settings, in the form of `mcp.json`.
pub(crate) fn file(project: &Path) -> PathBuf {
    project.join(".inocode").join("mcp.json")
}

/// The text of the project's `.inocode/mcp.json` and the servers it names
/// as written; `None` when it names none or cannot be read.
pub(crate) fn servers(project: &Path) -> Option<(String, Map<String, Value>)> {
    let text = std::fs::read_to_string(file(project)).ok()?;
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("MCP: {} is not valid: {error}", file(project).display());
            return None;
        }
    };
    let servers = value.get("mcpServers")?.as_object()?.clone();
    (!servers.is_empty()).then_some((text, servers))
}

/// What the person answered for the project's file as it is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Answered {
    Allowed,
    Declined,
    /// Never asked about this file as it is now.
    Not,
}

/// The file of the answers, beside `mcp.json`.
pub(crate) const KEPT: &str = "mcp-trust.json";

fn kept(store: &Store) -> PathBuf {
    store.files_folder().with_file_name(KEPT)
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn key(project: &Path) -> String {
    std::fs::canonicalize(project)
        .unwrap_or_else(|_| project.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn read(kept: &Path) -> Map<String, Value> {
    std::fs::read_to_string(kept)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// The person's answer for `text`, the project's file as read.
pub(crate) fn answered(store: &Store, project: &Path, text: &str) -> Answered {
    answered_in(&kept(store), project, text)
}

/// [`answered`], with the answers kept in `kept`.
pub(crate) fn answered_in(kept: &Path, project: &Path, text: &str) -> Answered {
    let answers = read(kept);
    let Some(answer) = answers.get(&key(project)) else {
        return Answered::Not;
    };
    if answer["sha256"].as_str() != Some(digest(text).as_str()) {
        return Answered::Not;
    }
    match answer["allowed"].as_bool() {
        Some(true) => Answered::Allowed,
        _ => Answered::Declined,
    }
}

/// Keeps the person's answer for `text`.
pub(crate) fn answer(
    store: &Store,
    project: &Path,
    text: &str,
    allowed: bool,
) -> Result<(), String> {
    answer_in(&kept(store), project, text, allowed)
}

/// [`answer`], with the answers kept in `kept`.
pub(crate) fn answer_in(
    kept: &Path,
    project: &Path,
    text: &str,
    allowed: bool,
) -> Result<(), String> {
    let mut answers = read(kept);
    answers.insert(
        key(project),
        json!({ "sha256": digest(text), "allowed": allowed }),
    );
    let written =
        serde_json::to_string_pretty(&Value::Object(answers)).map_err(|error| error.to_string())?;
    std::fs::write(kept, written)
        .map_err(|error| format!("cannot write {}: {error}", kept.display()))
}

/// Whether the servers of the project's file, as it is now, may start.
pub(crate) fn allowed(store: &Store, project: &Path) -> bool {
    servers(project).is_some_and(|(text, _)| answered(store, project, &text) == Answered::Allowed)
}
