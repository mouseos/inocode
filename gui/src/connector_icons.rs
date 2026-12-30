//! The pictures of the account connectors (`icon_file` of connectors/list), for the chat's rows of
//! their tools.

use crate::view::messages_with;
use crate::AppWindow;
use serde_json::{json, Value};
use slint::{Image, Model};
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const LIST: &str = "conn.icons";
/// How soon connectors/list is asked again for tools it did not name.
const AGAIN: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Icons {
    /// claude.ai's: every tool of the server starts with its prefix.
    by_prefix: Vec<(String, Image)>,
    /// ChatGPT's apps: their tools by full name.
    by_tool: HashMap<String, Image>,
    asked: Option<Instant>,
}

thread_local! {
    static I: RefCell<Icons> = RefCell::new(Icons::default());
}

/// The picture kept at `file` (none when it cannot be read).
pub(crate) fn load(file: &str) -> Image {
    if file.is_empty() {
        return Image::default();
    }
    Image::load_from_path(std::path::Path::new(file)).unwrap_or_default()
}

/// Takes the pictures of connectors/list's `connectors`.
pub(crate) fn learn(connectors: &[Value]) {
    let mut icons = Icons::default();
    for c in connectors {
        let picture = load(c["icon_file"].as_str().unwrap_or_default());
        if picture.size().width == 0 {
            continue;
        }
        if let Some(prefix) = c["tool_prefix"].as_str().filter(|p| !p.is_empty()) {
            icons.by_prefix.push((prefix.to_string(), picture.clone()));
        }
        for tool in c["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            icons.by_tool.insert(tool.to_string(), picture.clone());
        }
    }
    I.with(|i| {
        let mut i = i.borrow_mut();
        icons.asked = i.asked;
        *i = icons;
    });
}

/// The MCP tool a tool row names ("mcp__server__tool — 完了").
fn tool_of(text: &str) -> Option<&str> {
    text.split(" — ")
        .next()
        .map(str::trim)
        .filter(|name| name.starts_with("mcp__"))
}

fn picture_of(tool: &str) -> Option<Image> {
    I.with(|i| {
        let i = i.borrow();
        i.by_tool.get(tool).cloned().or_else(|| {
            i.by_prefix
                .iter()
                .find(|(prefix, _)| tool.starts_with(prefix.as_str()))
                .map(|(_, picture)| picture.clone())
        })
    })
}

/// Gives the chat's tool rows of connectors their pictures; asks connectors/list (at most once a
/// minute) when a row names an MCP tool no connector was known to have.
pub(crate) fn apply(app: &AppWindow) {
    let unknown = messages_with(app, |model| {
        let mut unknown = false;
        for index in 0..model.row_count() {
            let Some(mut row) = model.row_data(index) else {
                continue;
            };
            if row.role != "tool" || row.icon.size().width > 0 {
                continue;
            }
            let Some(tool) = tool_of(&row.text) else {
                continue;
            };
            match picture_of(tool) {
                Some(picture) => {
                    row.icon = picture;
                    model.set_row_data(index, row);
                }
                None => unknown = true,
            }
        }
        unknown
    })
    .unwrap_or(false);
    let due = I.with(|i| i.borrow().asked.is_none_or(|at| at.elapsed() >= AGAIN));
    if unknown && due {
        I.with(|i| i.borrow_mut().asked = Some(Instant::now()));
        crate::settings_page::rpc(LIST, "connectors/list", json!({}));
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) {
    if tag != LIST {
        return;
    }
    if let Ok(v) = result {
        learn(
            v["connectors"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        apply(app);
    }
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed() {
    I.with(|i| *i.borrow_mut() = Icons::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_row_names_its_mcp_tool() {
        assert_eq!(
            tool_of("mcp__claude_ai_Slack__slack_send_message — 完了"),
            Some("mcp__claude_ai_Slack__slack_send_message")
        );
        assert_eq!(tool_of("実行: ls — 完了"), None);
    }
}
