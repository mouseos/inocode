//! Copying what other harnesses set up into inocode
//! (docs/evidence/harness-import.md): the MCP servers of Claude Code, Codex
//! and Claude Desktop, written once into `mcp.json`, or a project's
//! `.inocode/mcp.json` for the servers Claude Code keeps for that project.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

/// An MCP server another harness names, as inocode's `mcp.json` would list
/// it, with what could not be copied.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// The harness and file it was read from.
    pub source: String,
    pub name: String,
    pub settings: Value,
    /// What of it is not copied or not used as written.
    pub notes: Vec<String>,
}

/// The servers found: those for every thread, those for the `project`
/// asked about, and the files that could not be read.
#[derive(Debug, Default)]
pub struct Servers {
    pub everywhere: Vec<Found>,
    pub project: Vec<Found>,
    pub problems: Vec<String>,
}

/// The MCP servers of Claude Code (`~/.claude.json`, and for `project` its
/// `.mcp.json` and its entry in `~/.claude.json`), Codex
/// (`~/.codex/config.toml`) and Claude Desktop, under `home`.
pub fn mcp_servers(home: &Path, project: Option<&Path>) -> Servers {
    let mut servers = Servers::default();
    let claude_json = home.join(".claude.json");
    let claude = read_json(&claude_json, &mut servers.problems);
    if let Some(claude) = &claude {
        servers.everywhere.extend(claude_listed(
            "Claude Code",
            &claude_json,
            claude.get("mcpServers"),
        ));
    }
    let codex = home.join(".codex").join("config.toml");
    servers
        .everywhere
        .extend(codex_listed(&codex, &mut servers.problems));
    let desktop = desktop_config(home);
    if let Some(desktop_settings) = read_json(&desktop, &mut servers.problems) {
        servers.everywhere.extend(claude_listed(
            "Claude Desktop",
            &desktop,
            desktop_settings.get("mcpServers"),
        ));
    }
    if let Some(project) = project {
        let shared = project.join(".mcp.json");
        if let Some(shared_settings) = read_json(&shared, &mut servers.problems) {
            servers.project.extend(claude_listed(
                "Claude Code",
                &shared,
                shared_settings.get("mcpServers"),
            ));
        }
        let own = claude
            .as_ref()
            .and_then(|claude| claude.get("projects"))
            .and_then(Value::as_object)
            .and_then(|projects| {
                projects
                    .iter()
                    .find(|(folder, _)| same_folder(Path::new(folder), project))
                    .map(|(_, entry)| entry)
            })
            .and_then(|entry| entry.get("mcpServers"));
        servers
            .project
            .extend(claude_listed("Claude Code", &claude_json, own));
    }
    servers
}

/// Where Claude Desktop keeps its settings on this system.
fn desktop_config(home: &Path) -> PathBuf {
    let folder = if cfg!(windows) {
        home.join("AppData").join("Roaming").join("Claude")
    } else if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Claude")
    } else {
        home.join(".config").join("Claude")
    };
    folder.join("claude_desktop_config.json")
}

/// Whether two folder names name one folder, as Claude Code writes them
/// (with `/` on Windows too).
fn same_folder(a: &Path, b: &Path) -> bool {
    let plain = |path: &Path| {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = path.to_string_lossy().replace('\\', "/");
        let text = text.strip_prefix("//?/").unwrap_or(&text);
        let text = text.trim_end_matches('/').to_string();
        match cfg!(windows) {
            true => text.to_lowercase(),
            false => text,
        }
    };
    plain(a) == plain(b)
}

fn read_json(path: &Path, problems: &mut Vec<String>) -> Option<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            problems.push(format!("cannot read {}: {error}", path.display()));
            return None;
        }
    };
    match serde_json::from_str(&text) {
        Ok(value) => Some(value),
        Err(error) => {
            problems.push(format!("{} is not valid JSON: {error}", path.display()));
            None
        }
    }
}

/// The fields of `mcp.json` the other harnesses share with it.
const SHARED: [&str; 5] = ["command", "args", "env", "url", "headers"];

/// The servers of a `mcpServers` object of Claude Code or Claude Desktop.
fn claude_listed(harness: &str, file: &Path, listed: Option<&Value>) -> Vec<Found> {
    let Some(listed) = listed.and_then(Value::as_object) else {
        return Vec::new();
    };
    listed
        .iter()
        .filter_map(|(name, written)| {
            let written = written.as_object()?;
            let mut settings = Map::new();
            let mut notes = Vec::new();
            for (key, value) in written {
                match key.as_str() {
                    key if SHARED.contains(&key) => {
                        settings.insert(key.to_string(), value.clone());
                    }
                    // `stdio`, `http` and `sse` follow from command or url.
                    "type" => {}
                    other => notes.push(format!("\"{other}\" is not copied")),
                }
            }
            if Value::Object(settings.clone()).to_string().contains("${") {
                notes.push(
                    "it names variables as ${NAME}, which inocode does not fill in; write \
                     their values instead"
                        .to_string(),
                );
            }
            Some(Found {
                source: format!("{harness} ({})", file.display()),
                name: name.clone(),
                settings: Value::Object(settings),
                notes,
            })
        })
        .collect()
}

/// The servers of Codex's `[mcp_servers]` (its `config.toml`); one turned
/// off there is left out.
fn codex_listed(file: &Path, problems: &mut Vec<String>) -> Vec<Found> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            problems.push(format!("cannot read {}: {error}", file.display()));
            return Vec::new();
        }
    };
    let document = match text.parse::<toml_edit::DocumentMut>() {
        Ok(document) => document,
        Err(error) => {
            problems.push(format!("{} is not valid TOML: {error}", file.display()));
            return Vec::new();
        }
    };
    let Some(listed) = document.get("mcp_servers").and_then(toml_json) else {
        return Vec::new();
    };
    let Some(listed) = listed.as_object() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (name, written) in listed {
        let Some(written) = written.as_object() else {
            continue;
        };
        if written.get("enabled") == Some(&Value::Bool(false)) {
            problems.push(format!(
                "Codex's server {name} is turned off there, so it is not copied"
            ));
            continue;
        }
        let mut settings = Map::new();
        let mut notes = Vec::new();
        for (key, value) in written {
            match key.as_str() {
                "command" | "args" | "env" | "url" | "startup_timeout_sec" => {
                    settings.insert(key.to_string(), value.clone());
                }
                "http_headers" => {
                    settings.insert("headers".to_string(), value.clone());
                }
                "enabled" => {}
                "bearer_token_env_var" => notes.push(format!(
                    "Codex sends the token of the variable {} as a bearer token; add an \
                     \"Authorization\" header with it",
                    value.as_str().unwrap_or("?")
                )),
                other => notes.push(format!("\"{other}\" is not copied")),
            }
        }
        found.push(Found {
            source: format!("Codex ({})", file.display()),
            name: name.clone(),
            settings: Value::Object(settings),
            notes,
        });
    }
    found
}

/// A TOML item as JSON; dates become their text.
fn toml_json(item: &toml_edit::Item) -> Option<Value> {
    match item {
        toml_edit::Item::None => None,
        toml_edit::Item::Value(value) => Some(toml_value(value)),
        toml_edit::Item::Table(table) => Some(Value::Object(
            table
                .iter()
                .filter_map(|(key, item)| Some((key.to_string(), toml_json(item)?)))
                .collect(),
        )),
        toml_edit::Item::ArrayOfTables(tables) => Some(Value::Array(
            tables
                .iter()
                .map(|table| {
                    Value::Object(
                        table
                            .iter()
                            .filter_map(|(key, item)| Some((key.to_string(), toml_json(item)?)))
                            .collect(),
                    )
                })
                .collect(),
        )),
    }
}

fn toml_value(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(text) => json!(text.value()),
        toml_edit::Value::Integer(number) => json!(number.value()),
        toml_edit::Value::Float(number) => json!(number.value()),
        toml_edit::Value::Boolean(on) => json!(on.value()),
        toml_edit::Value::Datetime(date) => json!(date.value().to_string()),
        toml_edit::Value::Array(items) => Value::Array(items.iter().map(toml_value).collect()),
        toml_edit::Value::InlineTable(table) => Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.to_string(), toml_value(value)))
                .collect(),
        ),
    }
}

/// The servers `mcp.json` at `path` lists now, by name.
pub fn listed(path: &Path) -> Result<Map<String, Value>, String> {
    Ok(written(path)?
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default())
}

fn written(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|error| format!("{} is not valid JSON: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Writes `servers` into the `mcpServers` of `mcp.json` at `path`, in the
/// place of any of the same name, keeping the rest of the file; the file
/// as written.
pub fn write(path: &Path, servers: &[(String, Value)]) -> Result<String, String> {
    let mut file = written(path)?;
    let object = file
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    let listed = object
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("\"mcpServers\" of {} is not an object", path.display()))?;
    for (name, settings) in servers {
        listed.insert(name.clone(), settings.clone());
    }
    let text = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    }
    std::fs::write(path, &text)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(text)
}

/// `project`'s own `.inocode/mcp.json`.
pub fn project_file(project: &Path) -> PathBuf {
    crate::mcp::trust::file(project)
}

/// [`write`] for `project`'s `.inocode/mcp.json`, recorded as allowed by
/// the person in `data` (`~/.inocode`), since they asked for it.
pub fn write_project(
    data: &Path,
    project: &Path,
    servers: &[(String, Value)],
) -> Result<(), String> {
    let path = crate::mcp::trust::file(project);
    let text = write(&path, servers)?;
    crate::mcp::trust::answer_in(&data.join(crate::mcp::trust::KEPT), project, &text, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_of_claude_code_codex_and_claude_desktop_are_found_and_written() {
        let home = tempfile::tempdir().expect("home");
        let project = home.path().join("work");
        std::fs::create_dir_all(&project).expect("project");
        let project_key = project.to_string_lossy().replace('\\', "/");
        std::fs::write(
            home.path().join(".claude.json"),
            json!({
                "mcpServers": {
                    "files": {"type": "stdio", "command": "files-mcp", "args": ["--ro"],
                              "env": {"MODE": "1"}},
                    "web": {"type": "http", "url": "https://example.com/mcp",
                            "headers": {"Authorization": "Bearer ${TOKEN}"}, "oauth": {}}
                },
                "projects": {project_key: {"mcpServers": {
                    "local": {"command": "local-mcp"}
                }}}
            })
            .to_string(),
        )
        .expect("claude");
        std::fs::write(
            project.join(".mcp.json"),
            json!({"mcpServers": {"shared": {"command": "shared-mcp"}}}).to_string(),
        )
        .expect("project");
        std::fs::create_dir_all(home.path().join(".codex")).expect("codex");
        std::fs::write(
            home.path().join(".codex").join("config.toml"),
            "model = \"x\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\nargs = ['a', \"b\"]\n\
             startup_timeout_sec = 20\n\n[mcp_servers.docs.env]\nKEY = \"v\"\n\n\
             [mcp_servers.docs.tools.search]\napproval_mode = \"approve\"\n\n\
             [mcp_servers.remote]\nurl = \"https://example.org/mcp\"\n\
             bearer_token_env_var = \"REMOTE_TOKEN\"\nhttp_headers = { X-Team = \"t\" }\n\n\
             [mcp_servers.off]\ncommand = \"off-mcp\"\nenabled = false\n",
        )
        .expect("codex config");
        let desktop = desktop_config(home.path());
        std::fs::create_dir_all(desktop.parent().unwrap()).expect("desktop");
        std::fs::write(
            &desktop,
            json!({"mcpServers": {"notes": {"command": "notes-mcp"}}}).to_string(),
        )
        .expect("desktop config");

        let found = mcp_servers(home.path(), Some(&project));
        let by = |list: &[Found], name: &str| {
            list.iter()
                .find(|found| found.name == name)
                .cloned()
                .unwrap_or_else(|| panic!("no {name} in {list:?}"))
        };
        let files = by(&found.everywhere, "files");
        assert_eq!(
            files.settings,
            json!({"command": "files-mcp", "args": ["--ro"], "env": {"MODE": "1"}})
        );
        assert!(files.source.starts_with("Claude Code ("));
        let web = by(&found.everywhere, "web");
        assert_eq!(web.settings["url"], "https://example.com/mcp");
        assert!(web.notes.iter().any(|note| note.contains("\"oauth\"")));
        assert!(web.notes.iter().any(|note| note.contains("${NAME}")));
        let docs = by(&found.everywhere, "docs");
        assert_eq!(
            docs.settings,
            json!({"command": "docs-mcp", "args": ["a", "b"], "startup_timeout_sec": 20,
                   "env": {"KEY": "v"}})
        );
        assert!(docs.notes.iter().any(|note| note.contains("\"tools\"")));
        let remote = by(&found.everywhere, "remote");
        assert_eq!(remote.settings["headers"], json!({"X-Team": "t"}));
        assert!(remote
            .notes
            .iter()
            .any(|note| note.contains("REMOTE_TOKEN")));
        assert!(found.everywhere.iter().all(|found| found.name != "off"));
        assert!(found.problems.iter().any(|problem| problem.contains("off")));
        assert!(by(&found.everywhere, "notes")
            .source
            .starts_with("Claude Desktop ("));
        let mut project_names: Vec<&str> = found
            .project
            .iter()
            .map(|found| found.name.as_str())
            .collect();
        project_names.sort();
        assert_eq!(project_names, ["local", "shared"]);

        // Written beside what the file holds; a project's file is allowed.
        let data = home.path().join(".inocode");
        let path = data.join("mcp.json");
        std::fs::create_dir_all(&data).expect("data");
        std::fs::write(
            &path,
            r#"{"connectors": {}, "mcpServers": {"kept": {"command": "k"}}}"#,
        )
        .expect("existing");
        write(&path, &[("files".to_string(), files.settings.clone())]).expect("written");
        let now = listed(&path).expect("listed");
        assert_eq!(now.len(), 2);
        assert_eq!(now["files"], files.settings);
        assert!(written(&path).unwrap().get("connectors").is_some());
        let local = by(&found.project, "local");
        write_project(
            &data,
            &project,
            &[(local.name.clone(), local.settings.clone())],
        )
        .expect("project written");
        let text = std::fs::read_to_string(crate::mcp::trust::file(&project)).expect("file");
        assert_eq!(
            crate::mcp::trust::answered_in(&data.join(crate::mcp::trust::KEPT), &project, &text),
            crate::mcp::trust::Answered::Allowed
        );
    }
}
