//! Requests that give a screen, in a fixed form, what the slash commands
//! and the command line give as text (docs/evidence/gui-protocol.md): the
//! candidate lessons and rules, the MCP servers, copying another harness's
//! MCP servers and plugins, and a thread's plan and promises.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::store::{NoteId, SessionId};
use crate::{Core, ErrorInfo};

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn field<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    field(params, name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("requires a \"{name}\" string")))
}

/// The folder `params` names as `project`, which must exist.
fn project(params: &Value) -> Result<Option<PathBuf>, ErrorInfo> {
    match field(params, "project") {
        None => Ok(None),
        Some(Value::String(folder)) => {
            let folder = PathBuf::from(folder);
            match folder.is_dir() {
                true => Ok(Some(folder)),
                false => Err(invalid(format!("{} is not a folder", folder.display()))),
            }
        }
        Some(_) => Err(invalid("\"project\" must be a folder")),
    }
}

fn home() -> Result<PathBuf, ErrorInfo> {
    crate::plugins::home().ok_or_else(|| ErrorInfo::new("import_failed", "no home folder"))
}

impl Core {
    /// `notes/candidates {limit?}`: the lessons, procedures and rules a
    /// model proposed that wait for the person, newest first.
    pub async fn note_candidates(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let limit = field(params, "limit")
            .map(|limit| {
                limit
                    .as_u64()
                    .filter(|limit| (1..=500).contains(limit))
                    .ok_or_else(|| invalid("\"limit\" must be 1 to 500"))
            })
            .transpose()?
            .unwrap_or(100) as usize;
        let notes = self.store()?.candidates(limit).await?;
        let notes: Vec<Value> = notes
            .iter()
            .map(|note| {
                json!({
                    "id": note.id.0,
                    "kind": note.kind.as_str(),
                    "title": note.title,
                    "body": note.body,
                    "condition": note.condition,
                    "summary": note.summary,
                    "project_id": note.project.map(|project| project.0),
                    "source": note.source,
                    "created": note.created,
                })
            })
            .collect();
        Ok(json!({ "notes": notes }))
    }

    /// `notes/approve {id}` and `notes/reject {id}`: a candidate is used
    /// from now on, or retired.
    pub async fn decide_candidate(
        &self,
        params: &Value,
        approve: bool,
    ) -> Result<Value, ErrorInfo> {
        let id = field(params, "id")
            .and_then(Value::as_i64)
            .map(NoteId)
            .ok_or_else(|| invalid("requires the note's \"id\""))?;
        let store = self.store()?;
        let note = store
            .note(id)
            .await?
            .ok_or_else(|| invalid(format!("no note {}", id.0)))?;
        if note.status != "candidate" {
            return Err(invalid(format!(
                "note {} is {}, not a candidate",
                id.0, note.status
            )));
        }
        let status = match approve {
            true => "active",
            false => "retired",
        };
        store.set_status(id, status).await?;
        Ok(json!({ "id": id.0, "status": status }))
    }

    /// `mcp/list {thread_id?}`: what `/mcp` shows, with the servers of the
    /// thread's project.
    pub async fn mcp_list(&self, thread: Option<SessionId>) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        let folder = match thread {
            Some(thread) => store
                .session_project(thread)
                .await?
                .map(|(_, folder)| PathBuf::from(folder)),
            None => None,
        };
        Ok(crate::mcp::listed(store, folder.as_deref()).await)
    }

    /// `config/value/write {keyPath, value}` for the servers of `mcp.json`:
    /// `mcp_servers.<name>` with the server's settings in the place of any
    /// of that name, or `null` to remove it; `mcp_servers.<name>.enabled`
    /// with `true` or `false`. The other settings have their own requests.
    /// The servers start anew at their next use, as after any change of
    /// `mcp.json`.
    pub async fn config_value_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let key = text(params, "keyPath")?;
        let value = params.get("value").cloned().unwrap_or(Value::Null);
        let rest = key.strip_prefix("mcp_servers.").ok_or_else(|| {
            invalid(format!(
                "{key} cannot be written here; config/value/write takes mcp_servers.<name> \
                 and mcp_servers.<name>.enabled"
            ))
        })?;
        let (name, enabled) = match rest.strip_suffix(".enabled") {
            Some(name) => (name, true),
            None => (rest, false),
        };
        if name.is_empty() || name.contains('.') {
            return Err(invalid(format!("{key} names no server")));
        }
        let store = self.store()?;
        let path = crate::plugins::data_folder(store).join("mcp.json");
        let failed = |error: String| ErrorInfo::new("mcp_config", error);
        if enabled {
            let on = value
                .as_bool()
                .ok_or_else(|| invalid(format!("{key} is true or false")))?;
            let listed = crate::import::listed(&path).map_err(failed)?;
            let Some(mut settings) = listed.get(name).cloned() else {
                return Err(invalid(match crate::mcp::plugin_of_server(store, name) {
                    Some(plugin) => format!(
                        "the server {name} comes with the plugin {plugin}; turn the plugin off \
                         instead"
                    ),
                    None => format!("mcp.json names no server {name}"),
                }));
            };
            let fields = settings
                .as_object_mut()
                .ok_or_else(|| failed(format!("the server {name} of mcp.json is not an object")))?;
            match on {
                true => fields.remove("enabled"),
                false => fields.insert("enabled".to_string(), json!(false)),
            };
            crate::import::write(&path, &[(name.to_string(), settings)]).map_err(failed)?;
        } else if value.is_null() {
            if !crate::import::remove(&path, name).map_err(failed)? {
                return Err(invalid(format!("mcp.json names no server {name}")));
            }
        } else {
            if let Some(why) = crate::mcp::unwritable(&value) {
                return Err(invalid(why));
            }
            crate::import::write(&path, &[(name.to_string(), value)]).map_err(failed)?;
        }
        let written = crate::import::listed(&path).map_err(failed)?;
        Ok(json!({ "server": name, "settings": written.get(name) }))
    }

    /// `skills/config/write {path, enabled}`: turns the skill of the
    /// `SKILL.md` at `path` on or off. One turned off is not offered to the
    /// model and its command cannot be run; it stays listed.
    pub async fn skills_config_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let path = PathBuf::from(text(params, "path")?);
        let enabled = field(params, "enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| invalid("requires \"enabled\", true or false"))?;
        if path.file_name().and_then(|name| name.to_str()) != Some("SKILL.md") {
            return Err(invalid(format!(
                "{} is not a skill's SKILL.md",
                path.display()
            )));
        }
        let data = crate::plugins::data_folder(self.store()?);
        let changed = crate::plugins::set_skill_enabled(&data, &path, enabled)
            .map_err(|error| ErrorInfo::new("skills_config", error))?;
        Ok(json!({ "path": path, "enabled": enabled, "changed": changed }))
    }

    /// `mcp/restart`: every MCP server starts again at its next use.
    pub async fn mcp_restart(&self) -> Result<Value, ErrorInfo> {
        self.store()?.forget_mcp().await;
        Ok(json!({ "restarted": true }))
    }

    /// `mcp/project/allow {project, allowed}`: the person's answer on
    /// starting the servers of the project's `.inocode/mcp.json` as it is
    /// now; taking it back stops them at their next use.
    pub async fn mcp_project_allow(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let folder = project(params)?.ok_or_else(|| invalid("requires a \"project\" folder"))?;
        let allowed = field(params, "allowed")
            .and_then(Value::as_bool)
            .ok_or_else(|| invalid("requires \"allowed\", true or false"))?;
        let store = self.store()?;
        let (text, _) = crate::mcp::trust::servers(&folder).ok_or_else(|| {
            invalid(format!(
                "{} names no MCP servers",
                crate::mcp::trust::file(&folder).display()
            ))
        })?;
        crate::mcp::trust::answer(store, &folder, &text, allowed)
            .map_err(|error| ErrorInfo::new("store", error))?;
        if !allowed {
            store.mcp_projects().lock().await.remove(&folder);
        }
        Ok(json!({ "project": folder.to_string_lossy(), "allowed": allowed }))
    }

    /// `import/mcp/list {project?}`: the MCP servers of Claude Code, Codex
    /// and Claude Desktop, each with where it would be written and whether
    /// that file has one of its name already (`same` or `different`).
    pub async fn import_mcp_list(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let folder = project(params)?;
        let data = crate::plugins::data_folder(self.store()?);
        let found = crate::import::mcp_servers(&home()?, folder.as_deref());
        let everywhere = data.join("mcp.json");
        let mut servers = Vec::new();
        for (target, list, path) in [
            ("everywhere", &found.everywhere, everywhere),
            (
                "project",
                &found.project,
                folder
                    .as_deref()
                    .map(crate::import::project_file)
                    .unwrap_or_default(),
            ),
        ] {
            let existing = match list.is_empty() {
                true => Default::default(),
                false => crate::import::listed(&path)
                    .map_err(|error| ErrorInfo::new("import_failed", error))?,
            };
            for server in list {
                let existing = match existing.get(&server.name) {
                    Some(settings) if *settings == server.settings => "same",
                    Some(_) => "different",
                    None => "none",
                };
                servers.push(json!({
                    "source": server.source,
                    "name": server.name,
                    "settings": server.settings,
                    "notes": server.notes,
                    "target": target,
                    "existing": existing,
                }));
            }
        }
        Ok(json!({ "servers": servers, "problems": found.problems }))
    }

    /// `import/mcp {project?, servers: [{source, name, replace?}]}`: writes
    /// the servers chosen; one whose name the file has with other settings
    /// only with `replace`.
    pub async fn import_mcp(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let folder = project(params)?;
        let data = crate::plugins::data_folder(self.store()?);
        let chosen = field(params, "servers")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("requires \"servers\", a list of {source, name, replace?}"))?;
        let found = crate::import::mcp_servers(&home()?, folder.as_deref());
        let targets = [
            ("everywhere", &found.everywhere, data.join("mcp.json")),
            (
                "project",
                &found.project,
                folder
                    .as_deref()
                    .map(crate::import::project_file)
                    .unwrap_or_default(),
            ),
        ];
        let mut results = Vec::new();
        let mut written: [Vec<(String, Value)>; 2] = [Vec::new(), Vec::new()];
        for wanted in chosen {
            let source = text(wanted, "source")?;
            let name = text(wanted, "name")?;
            let replace = field(wanted, "replace").and_then(Value::as_bool) == Some(true);
            let place = targets
                .iter()
                .enumerate()
                .find_map(|(index, (target, list, path))| {
                    list.iter()
                        .find(|server| server.source == source && server.name == name)
                        .map(|server| (index, *target, server, path))
                });
            let Some((index, target, server, path)) = place else {
                results.push(json!({ "source": source, "name": name, "error": "not found" }));
                continue;
            };
            let existing = crate::import::listed(path)
                .map_err(|error| ErrorInfo::new("import_failed", error))?;
            let differs = existing
                .get(name)
                .is_some_and(|settings| *settings != server.settings);
            if differs && !replace {
                results.push(json!({ "source": source, "name": name, "target": target,
                                     "error": "a server of this name has other settings" }));
                continue;
            }
            written[index].retain(|(other, _)| other != name);
            written[index].push((name.to_string(), server.settings.clone()));
            results
                .push(json!({ "source": source, "name": name, "target": target, "written": true }));
        }
        if !written[0].is_empty() {
            crate::import::write(&targets[0].2, &written[0])
                .map_err(|error| ErrorInfo::new("import_failed", error))?;
        }
        if let (Some(folder), false) = (&folder, written[1].is_empty()) {
            crate::import::write_project(&data, folder, &written[1])
                .map_err(|error| ErrorInfo::new("import_failed", error))?;
        }
        Ok(json!({ "servers": results }))
    }

    /// `import/plugins/list`: the plugins Claude Code and Codex installed,
    /// each with the version inocode has of it, if any.
    pub async fn import_plugins_list(&self) -> Result<Value, ErrorInfo> {
        let root = crate::plugins::folder(self.store()?);
        let (found, notes) = crate::import::plugins(&home()?);
        let plugins: Vec<Value> = found
            .iter()
            .map(|plugin| {
                let installed =
                    crate::import::installed_version(&root, &plugin.catalog, &plugin.name);
                json!({
                    "source": plugin.source,
                    "catalog": plugin.catalog,
                    "name": plugin.name,
                    "version": plugin.version,
                    "enabled": plugin.enabled,
                    "installed": installed.is_some(),
                    "installed_version": installed.flatten(),
                })
            })
            .collect();
        Ok(json!({ "plugins": plugins, "notes": notes }))
    }

    /// `import/plugins {plugins: [{source, catalog, name, replace?}]}`:
    /// installs the plugins chosen, on or off as they were; one inocode
    /// has at another version only with `replace`.
    pub async fn import_plugins(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        let root = crate::plugins::folder(store);
        let chosen = field(params, "plugins")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                invalid("requires \"plugins\", a list of {source, catalog, name, replace?}")
            })?;
        let (found, _) = crate::import::plugins(&home()?);
        let mut results = Vec::new();
        let mut changed = false;
        for wanted in chosen {
            let (source, catalog, name) = (
                text(wanted, "source")?,
                text(wanted, "catalog")?,
                text(wanted, "name")?,
            );
            let replace = field(wanted, "replace").and_then(Value::as_bool) == Some(true);
            let id = json!({ "source": source, "catalog": catalog, "name": name });
            let Some(plugin) = found.iter().find(|plugin| {
                plugin.source == source && plugin.catalog == catalog && plugin.name == name
            }) else {
                results.push(json!({ "plugin": id, "error": "not found" }));
                continue;
            };
            match crate::import::installed_version(&root, catalog, name) {
                Some(version) if version.is_some() && version == plugin.version => {
                    results.push(json!({ "plugin": id, "error": "installed at this version" }));
                    continue;
                }
                Some(_) if !replace => {
                    results.push(json!({ "plugin": id, "error": "installed at another version" }));
                    continue;
                }
                _ => {}
            }
            match crate::import::install(&root, plugin) {
                Ok(()) => {
                    changed = true;
                    results.push(
                        json!({ "plugin": id, "installed": true, "enabled": plugin.enabled }),
                    );
                }
                Err(error) => results.push(json!({ "plugin": id, "error": error })),
            }
        }
        if changed {
            store.forget_mcp().await;
        }
        Ok(json!({ "plugins": results }))
    }

    /// `thread/plan {thread_id}`: the thread's plan as the plan tool keeps
    /// it; `null` when it has none.
    pub async fn thread_plan(&self, thread: SessionId) -> Result<Value, ErrorInfo> {
        let plan = self.store()?.plan(thread).await?;
        Ok(json!({ "plan": parsed(plan.as_deref()) }))
    }

    /// `thread/promises {thread_id}`: the thread's promises as kept, and the
    /// message they were made at; `null` when it has none.
    pub async fn thread_promises(&self, thread: SessionId) -> Result<Value, ErrorInfo> {
        Ok(match self.store()?.promises(thread).await? {
            Some((items, seq)) => json!({ "promises": parsed(Some(&items)), "seq": seq }),
            None => json!({ "promises": Value::Null, "seq": Value::Null }),
        })
    }
}

/// Stored JSON as a value; kept as text when it is not JSON.
fn parsed(text: Option<&str>) -> Value {
    match text {
        Some(text) => serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
        None => Value::Null,
    }
}
