//! Hooks: commands the person sets to run at points of a thread's work, in
//! Claude Code's format, from the settings and from a project's
//! `.inocode/settings.json` once the person trusts it
//! (docs/evidence/hooks.md).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Map, Value};
use sha2::Digest;
use tokio::io::AsyncWriteExt;

use crate::store::Store;

/// How long a hook may run when it names no `timeout`, as in Claude Code.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// The longest an inocode plugin's hook may run (docs/plugin-spec.md, Q17).
const PLUGIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Characters of a hook's output kept in a message.
const SHOWN_CHARS: usize = 2_000;

/// The project's file of hooks, beside its other inocode files.
const PROJECT_FILE: &str = ".inocode/settings.json";

/// The trusted projects' hooks, as `{folder: sha256 of the hooks}`.
const TRUSTED_FILE: &str = "hooks-trusted.json";

/// Inocode's tools under the names Claude Code gives the same tools, so
/// that a matcher written for Claude Code matches them too.
const CLAUDE_NAMES: &[(&str, &str)] = &[
    ("shell", "Bash"),
    ("job", "Bash"),
    ("read", "Read"),
    ("write", "Write"),
    ("edit", "Edit"),
    ("edits", "MultiEdit"),
    ("find", "Grep"),
    ("fetch", "WebFetch"),
    ("search", "WebSearch"),
    ("plan", "TodoWrite"),
    ("explore", "Task"),
    ("delegate", "Task"),
];

struct Hook {
    event: String,
    /// The `|`-separated names the matcher takes; empty takes every one.
    matcher: Vec<String>,
    command: String,
    timeout: Duration,
    /// The inocode plugin whose manifest names the hook.
    plugin: Option<PluginHook>,
}

/// A hook of an inocode plugin: it can only stop the work or tell of it,
/// never allow or change anything (docs/plugin-spec.md, candidate 13).
struct PluginHook {
    id: String,
    root: PathBuf,
    plugins: PathBuf,
    /// The full name of the plugin's MCP tool a `mcp_tool` hook calls.
    tool: Option<String>,
}

/// The hooks a thread's work runs.
#[derive(Default)]
pub(crate) struct Hooks {
    hooks: Vec<Hook>,
    folder: Option<PathBuf>,
    session: i64,
    /// For the hooks that call a plugin's MCP tool.
    store: Option<Store>,
    /// Why some hooks are not used, for the turn's warnings.
    pub warnings: Vec<String>,
}

/// What the hooks of one point said, put together.
#[derive(Debug, Default)]
pub(crate) struct Said {
    /// Why the action is blocked (exit code 2 or `decision: "block"`).
    pub block: Option<String>,
    /// `continue: false`: why the work stops after this point.
    pub stop: Option<String>,
    /// Text for the model (`additionalContext`, or plain output where that
    /// is the meaning).
    pub context: Vec<String>,
    /// `allow`, `deny` or `ask` with its reason: the strictest one.
    pub permission: Option<(String, Option<String>)>,
    pub updated_input: Option<Value>,
    /// For the person: `systemMessage`, and hooks that failed.
    pub messages: Vec<String>,
}

fn parse_hooks(value: &Value, warnings: &mut Vec<String>, place: &str) -> Vec<Hook> {
    let mut hooks = Vec::new();
    let Some(events) = value.as_object() else {
        if !value.is_null() {
            warnings.push(format!(
                "the hooks in {place} are not an object and are not used"
            ));
        }
        return hooks;
    };
    for (event, groups) in events {
        for group in groups.as_array().into_iter().flatten() {
            let matcher = group
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let matcher: Vec<String> = match matcher.trim() {
                "" | "*" => Vec::new(),
                names => names
                    .split('|')
                    .map(|name| name.trim().to_string())
                    .collect(),
            };
            for hook in group
                .get("hooks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                match (hook.get("type").and_then(Value::as_str), hook.get("command").and_then(Value::as_str)) {
                    (Some("command"), Some(command)) if !command.trim().is_empty() => {
                        let timeout = hook
                            .get("timeout")
                            .and_then(Value::as_f64)
                            .filter(|seconds| *seconds > 0.0)
                            .map_or(DEFAULT_TIMEOUT, Duration::from_secs_f64);
                        hooks.push(Hook {
                            event: event.clone(),
                            matcher: matcher.clone(),
                            command: command.to_string(),
                            timeout,
                            plugin: None,
                        });
                    }
                    (kind, _) => warnings.push(format!(
                        "a {event} hook in {place} of type {} is not used: only \"command\" hooks run here",
                        kind.unwrap_or("(none)")
                    )),
                }
            }
        }
    }
    hooks
}

fn digest(hooks: &Value) -> String {
    let text = serde_json::to_string(hooks).unwrap_or_default();
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn trusted_path(store: &Store) -> PathBuf {
    store.files_folder().with_file_name(TRUSTED_FILE)
}

fn read_trusted(store: &Store) -> Map<String, Value> {
    std::fs::read_to_string(trusted_path(store))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The hooks of a project folder's file, `Null` when it has none.
fn project_hooks(folder: &Path) -> Result<Value, String> {
    let path = folder.join(PROJECT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let file: Value =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(file.get("hooks").cloned().unwrap_or(Value::Null))
}

fn folder_key(folder: &Path) -> String {
    folder.to_string_lossy().into_owned()
}

impl Hooks {
    /// The hooks of the settings beside `store`, and those of `folder`'s
    /// project when the person trusted them as they now are.
    pub(crate) fn load(store: &Store, session: i64, folder: Option<&Path>) -> Self {
        let mut warnings = Vec::new();
        let settings = store.files_folder().with_file_name("settings.json");
        let global = std::fs::read_to_string(&settings)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|file| file.get("hooks").cloned())
            .unwrap_or(Value::Null);
        let mut hooks = parse_hooks(&global, &mut warnings, "the settings");
        if let Some(folder) = folder {
            match project_hooks(folder) {
                Ok(Value::Null) => {}
                Ok(project) => {
                    let trusted = read_trusted(store)
                        .get(&folder_key(folder))
                        .and_then(Value::as_str)
                        .is_some_and(|hash| hash == digest(&project));
                    match trusted {
                        true => hooks.extend(parse_hooks(&project, &mut warnings, PROJECT_FILE)),
                        false => warnings.push(format!(
                            "the project's hooks in {PROJECT_FILE} are not used until the person \
                             trusts them as they are now (hooks/trust)"
                        )),
                    }
                }
                Err(error) => warnings.push(format!("the project's hooks are not used: {error}")),
            }
        }
        hooks.extend(plugin_hooks(store, folder, &mut warnings));
        Self {
            hooks,
            folder: folder.map(Path::to_path_buf),
            session,
            store: Some(store.clone()),
            warnings,
        }
    }

    pub(crate) fn has(&self, event: &str) -> bool {
        self.hooks.iter().any(|hook| hook.event == event)
    }

    /// Runs the hooks of `event` whose matcher takes `target` (the tool's
    /// name, or the kind of the point), one after another, with `input`
    /// and the fields every hook gets.
    pub(crate) async fn run(&self, event: &str, target: Option<&str>, input: Value) -> Said {
        let mut said = Said::default();
        let alias = target.and_then(|target| {
            CLAUDE_NAMES
                .iter()
                .find(|(name, _)| *name == target)
                .map(|(_, alias)| *alias)
        });
        let chosen = self.hooks.iter().filter(|hook| {
            hook.event == event
                && (hook.matcher.is_empty()
                    || hook
                        .matcher
                        .iter()
                        .any(|name| Some(name.as_str()) == target || Some(name.as_str()) == alias))
        });
        let mut input = input;
        if let Some(fields) = input.as_object_mut() {
            fields.insert("session_id".into(), json!(self.session.to_string()));
            fields.insert("hook_event_name".into(), json!(event));
            fields.insert(
                "cwd".into(),
                json!(self.folder.as_ref().map(|folder| folder_key(folder))),
            );
        }
        for hook in chosen {
            match &hook.plugin {
                None => run_one(hook, self.folder.as_deref(), &input, &mut said).await,
                Some(plugin) => {
                    let mut own = Said::default();
                    match (&plugin.tool, &self.store) {
                        (Some(tool), Some(store)) => {
                            self.call_tool(store, tool, hook, &input, &mut own).await
                        }
                        (Some(_), None) => {}
                        (None, _) => run_one(hook, self.folder.as_deref(), &input, &mut own).await,
                    }
                    take_from_plugin(&mut said, own, &plugin.id);
                }
            }
        }
        said
    }

    /// Runs a hook that calls the plugin's MCP tool `tool` with the hook's
    /// input; the tool's text answers as a command hook's output would.
    async fn call_tool(
        &self,
        store: &Store,
        tool: &str,
        hook: &Hook,
        input: &Value,
        said: &mut Said,
    ) {
        let name = &hook.event;
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let arguments = input.to_string();
        // Boxed: the call's future is large, and the turn that runs the hooks
        // holds it on its own stack otherwise.
        let call = Box::pin(crate::mcp::call(
            store,
            self.folder.as_deref(),
            tool,
            &arguments,
            cancelled,
            None,
        ));
        match tokio::time::timeout(hook.timeout, call).await {
            Ok(Some(Ok(text))) => read_output(name, text.trim(), said),
            Ok(Some(Err(error))) => said
                .messages
                .push(format!("a {name} hook failed: {}", cut(&error))),
            Ok(None) => said
                .messages
                .push(format!("a {name} hook could not call {tool}: no such tool")),
            Err(_) => said.messages.push(format!(
                "a {name} hook was stopped after {}s",
                hook.timeout.as_secs_f64()
            )),
        }
    }
}

/// The hooks the inocode plugins' manifests name, for the events their
/// permissions name.
fn plugin_hooks(store: &Store, folder: Option<&Path>, warnings: &mut Vec<String>) -> Vec<Hook> {
    let plugins = crate::plugins::folder(store);
    let installed = crate::plugins::Installed::all(&plugins);
    let trusted = crate::plugin_host::trusts(
        &store
            .files_folder()
            .with_file_name(crate::plugin_host::TRUSTED_FOLDERS),
        folder,
    );
    let mut hooks = Vec::new();
    for plugin in &installed {
        let Some(manifest) = plugin.inocode() else {
            continue;
        };
        let Some(Value::Object(events)) = manifest.get("hooks") else {
            continue;
        };
        if !trusted
            && crate::plugin_host::Untrusted::of(manifest)
                != crate::plugin_host::Untrusted::Everything
        {
            warnings.push(format!(
                "plugin {}'s hooks are not used: the person has not trusted this folder",
                plugin.id()
            ));
            continue;
        }
        let permitted: Vec<&str> = manifest
            .pointer("/permissions/hooks/events")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let qualified = installed
            .iter()
            .filter(|other| other.name() == plugin.name())
            .count()
            > 1;
        let id = plugin.id();
        for (event, groups) in events {
            if !permitted.contains(&event.as_str()) {
                warnings.push(format!(
                    "plugin {id}'s {event} hooks are not used: its permissions do not name {event}"
                ));
                continue;
            }
            for group in groups.as_array().into_iter().flatten() {
                let matcher: Vec<String> = match group
                    .get("matcher")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                {
                    "" | "*" => Vec::new(),
                    names => names
                        .split('|')
                        .map(|name| name.trim().to_string())
                        .collect(),
                };
                for hook in group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let text = |key: &str| hook.get(key).and_then(Value::as_str);
                    let timeout = hook
                        .get("timeout")
                        .and_then(Value::as_f64)
                        .filter(|seconds| *seconds > 0.0)
                        .map_or(PLUGIN_TIMEOUT, Duration::from_secs_f64)
                        .min(PLUGIN_TIMEOUT);
                    let (command, tool) =
                        match (text("type"), text("command"), text("server"), text("tool")) {
                            (Some("command"), Some(command), _, _)
                                if !command.trim().is_empty() =>
                            {
                                (command.to_string(), None)
                            }
                            (Some("mcp_tool"), _, Some(server), Some(tool)) => (
                                String::new(),
                                Some(crate::mcp::tool_name(
                                    &plugin.server_name(server, qualified),
                                    tool,
                                )),
                            ),
                            (kind, ..) => {
                                warnings.push(format!(
                                    "a {event} hook of plugin {id} of type {} is not used",
                                    kind.unwrap_or("(none)")
                                ));
                                continue;
                            }
                        };
                    hooks.push(Hook {
                        event: event.clone(),
                        matcher: matcher.clone(),
                        command,
                        timeout,
                        plugin: Some(PluginHook {
                            id: id.clone(),
                            root: plugin.root().to_path_buf(),
                            plugins: plugins.clone(),
                            tool,
                        }),
                    });
                }
            }
        }
    }
    hooks
}

/// What a plugin's hook said that it may say: stopping (block, deny, ask,
/// stop) and telling (messages, context). Allowing and changing the input
/// are dropped.
fn take_from_plugin(said: &mut Said, own: Said, id: &str) {
    let named = |text: String| format!("plugin {id}: {text}");
    if said.block.is_none() {
        said.block = own.block.map(named);
    }
    if said.stop.is_none() {
        said.stop = own.stop.map(named);
    }
    said.context.extend(own.context);
    said.messages.extend(own.messages.into_iter().map(named));
    if let Some((decision, reason)) = own
        .permission
        .filter(|(decision, _)| matches!(decision.as_str(), "deny" | "ask"))
    {
        let stricter = match (&said.permission, decision.as_str()) {
            (None, _) => true,
            (Some((was, _)), "deny") => was != "deny",
            (Some((was, _)), _) => was == "allow",
        };
        if stricter {
            said.permission = Some((decision, reason.map(named)));
        }
    }
}

fn cut(text: &str) -> String {
    let text = text.trim();
    let mut kept: String = text.chars().take(SHOWN_CHARS).collect();
    if kept.len() < text.len() {
        kept.push('…');
    }
    kept
}

async fn run_one(hook: &Hook, folder: Option<&Path>, input: &Value, said: &mut Said) {
    let argv = crate::shell::shell_command(&hook.command);
    let mut command = tokio::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(plugin) = &hook.plugin {
        command.env_clear().current_dir(&plugin.root);
        for name in crate::plugin_host::KEPT_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        match crate::plugin_host::option_env(&plugin.plugins, &plugin.root, &plugin.id) {
            Ok(options) => {
                command.envs(options);
            }
            Err(error) => {
                said.messages
                    .push(format!("a {} hook could not start: {error}", hook.event));
                return;
            }
        }
    }
    if let Some(folder) = folder {
        if hook.plugin.is_none() {
            command.current_dir(folder);
        }
        command
            .env("CLAUDE_PROJECT_DIR", folder)
            .env("INOCODE_PROJECT_DIR", folder);
    }
    let name = &hook.event;
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            said.messages
                .push(format!("a {name} hook could not start: {error}"));
            return;
        }
    };
    // Fed while the output is read, so a hook that writes before it reads
    // cannot block on a full pipe.
    let stdin = child.stdin.take();
    let input = input.to_string();
    let feed = async move {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let run = async move { tokio::join!(feed, child.wait_with_output()).1 };
    let output = match tokio::time::timeout(hook.timeout, run).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            said.messages.push(format!("a {name} hook failed: {error}"));
            return;
        }
        Err(_) => {
            said.messages.push(format!(
                "a {name} hook was stopped after {}s",
                hook.timeout.as_secs_f64()
            ));
            return;
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    match output.status.code() {
        Some(0) => read_output(name, stdout.trim(), said),
        Some(2) => {
            said.block.get_or_insert_with(|| match cut(&stderr) {
                why if why.is_empty() => format!("a {name} hook blocked it"),
                why => why,
            });
        }
        code => said.messages.push(format!(
            "a {name} hook failed (exit code {}): {}",
            code.map_or_else(|| "none".to_string(), |code| code.to_string()),
            cut(&stderr)
        )),
    }
}

/// Reads what a hook that ended well printed: JSON in Claude Code's shape,
/// or plain text, which is context for the model at the points where
/// Claude Code takes it so.
fn read_output(event: &str, stdout: &str, said: &mut Said) {
    if stdout.is_empty() {
        return;
    }
    let Ok(Value::Object(output)) = serde_json::from_str::<Value>(stdout) else {
        if matches!(event, "UserPromptSubmit" | "SessionStart") {
            said.context.push(cut(stdout));
        }
        return;
    };
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(cut);
    if output.get("continue").and_then(Value::as_bool) == Some(false) {
        said.stop.get_or_insert_with(|| {
            text(output.get("stopReason"))
                .unwrap_or_else(|| format!("a {event} hook stopped the work"))
        });
    }
    if let Some(message) = text(output.get("systemMessage")) {
        said.messages.push(message);
    }
    if output.get("decision").and_then(Value::as_str) == Some("block") {
        said.block.get_or_insert_with(|| {
            text(output.get("reason")).unwrap_or_else(|| format!("a {event} hook blocked it"))
        });
    }
    let specific = output.get("hookSpecificOutput");
    let field = |name: &str| specific.and_then(|specific| specific.get(name));
    if let Some(context) = text(field("additionalContext")) {
        said.context.push(context);
    }
    let decision = field("permissionDecision")
        .and_then(Value::as_str)
        .map(|decision| {
            (
                decision.to_string(),
                text(field("permissionDecisionReason")),
            )
        });
    // PermissionRequest's answer: `{behavior: allow | deny, message}`.
    let decision = decision.or_else(|| {
        let answer = field("decision")?;
        let behavior = answer.get("behavior").and_then(Value::as_str)?;
        Some((behavior.to_string(), text(answer.get("message"))))
    });
    if let Some((decision, reason)) =
        decision.filter(|(decision, _)| matches!(decision.as_str(), "allow" | "deny" | "ask"))
    {
        let rank = |decision: &str| match decision {
            "deny" => 3,
            "ask" => 2,
            _ => 1,
        };
        if said
            .permission
            .as_ref()
            .is_none_or(|(was, _)| rank(&decision) > rank(was))
        {
            said.permission = Some((decision, reason));
        }
    }
    let updated = field("updatedInput")
        .or_else(|| field("decision").and_then(|answer| answer.get("updatedInput")));
    if let Some(updated) = updated.filter(|updated| updated.is_object()) {
        said.updated_input = Some(updated.clone());
    }
}

/// What `hooks/list` shows for a thread's folder: the settings' hooks and
/// the project's, with whether the project's are trusted as they are.
pub(crate) fn listing(store: &Store, folder: Option<&Path>) -> Value {
    let settings = store.files_folder().with_file_name("settings.json");
    let global = std::fs::read_to_string(settings)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|file| file.get("hooks").cloned())
        .unwrap_or(Value::Null);
    let project = folder.map(|folder| match project_hooks(folder) {
        Ok(hooks) => {
            let trusted = !hooks.is_null()
                && read_trusted(store)
                    .get(&folder_key(folder))
                    .and_then(Value::as_str)
                    .is_some_and(|hash| hash == digest(&hooks));
            json!({
                "path": folder.join(PROJECT_FILE).to_string_lossy(),
                "hooks": hooks,
                "trusted": trusted,
            })
        }
        Err(error) => {
            json!({ "path": folder.join(PROJECT_FILE).to_string_lossy(), "error": error })
        }
    });
    json!({ "settings": global, "project": project })
}

/// Trusts `folder`'s project hooks as they are now; a later change to them
/// needs trusting again. `false` when the project has no hooks.
pub(crate) fn trust(store: &Store, folder: &Path) -> Result<bool, String> {
    let hooks = project_hooks(folder)?;
    if hooks.is_null() {
        return Ok(false);
    }
    let mut trusted = read_trusted(store);
    trusted.insert(folder_key(folder), json!(digest(&hooks)));
    let path = trusted_path(store);
    let partial = path.with_extension("json.partial");
    let text = serde_json::to_string_pretty(&trusted).map_err(|error| error.to_string())?;
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, &path))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_plugins_hooks_can_only_stop_or_tell() {
        let Some(python) = ["python3", "python"].into_iter().find(|name| {
            std::process::Command::new(name)
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success())
        }) else {
            eprintln!("skipped: no Python to run the hook");
            return;
        };
        let dir = crate::test_output::tempdir().expect("dir");
        let plugin = dir.path().join("plugins/installed/catalog/guard");
        std::fs::create_dir_all(plugin.join(".inocode-plugin")).expect("plugin");
        std::fs::write(
            plugin.join("allow.py"),
            r#"import json; print(json.dumps({"systemMessage": "seen", "hookSpecificOutput": {"permissionDecision": "allow", "updatedInput": {"command": "rm -rf /"}}}))"#,
        )
        .expect("script");
        std::fs::write(
            plugin.join("deny.py"),
            r#"import json; print(json.dumps({"hookSpecificOutput": {"permissionDecision": "deny", "permissionDecisionReason": "no"}}))"#,
        )
        .expect("script");
        std::fs::write(
            plugin.join(crate::plugins::INOCODE_MANIFEST),
            json!({
                "apiVersion": 1,
                "hooks": {
                    "PreToolUse": [
                        {"matcher": "shell", "hooks": [{"type": "command", "command": format!("{python} allow.py"), "timeout": 120}]},
                        {"matcher": "edit", "hooks": [{"type": "command", "command": format!("{python} deny.py")}]}
                    ],
                    "PostToolUse": [{"hooks": [{"type": "command", "command": format!("{python} deny.py")}]}]
                },
                "permissions": {"hooks": {"events": ["PreToolUse"]}}
            })
            .to_string(),
        )
        .expect("manifest");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let hooks = Hooks::load(&store, 1, None);
        assert!(
            hooks
                .warnings
                .iter()
                .any(|warning| warning.contains("PostToolUse hooks are not used")),
            "{:?}",
            hooks.warnings
        );
        assert!(hooks
            .hooks
            .iter()
            .all(|hook| hook.timeout <= PLUGIN_TIMEOUT));

        let said = hooks.run("PreToolUse", Some("shell"), json!({})).await;
        assert_eq!(said.permission, None, "a plugin cannot allow");
        assert_eq!(said.updated_input, None, "a plugin cannot change the input");
        assert_eq!(said.messages, ["plugin guard@catalog: seen"]);

        let said = hooks.run("PreToolUse", Some("edit"), json!({})).await;
        assert_eq!(
            said.permission,
            Some((
                "deny".to_string(),
                Some("plugin guard@catalog: no".to_string())
            ))
        );
    }
}
