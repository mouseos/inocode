//! `inocode-server import` as a process: the MCP servers of Claude Code
//! and Codex copied into `mcp.json`, a project's into its own file, and a
//! server of the same name replaced only when the person says so; the
//! plugins of Claude Code copied on or off, one inocode has at another
//! version replaced only when the person says so
//! (docs/evidence/harness-import.md).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn home(name: &str) -> PathBuf {
    let home =
        crate::support::output().join(format!("inocode-import-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join(".inocode")).expect("home");
    std::fs::create_dir_all(home.join("work")).expect("project");
    home
}

/// Runs `import` with `args` in `home`, answering its questions with
/// `answers`; its standard output.
fn import(home: &Path, args: &[&str], answers: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_inocode-server"))
        .arg("import")
        .args(args)
        .env("USERPROFILE", home)
        .env("HOME", home)
        .env("INOCODE_HOME", home.join(".inocode"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("import");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(answers.as_bytes())
        .expect("answers");
    let output = child.wait_with_output().expect("output");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn servers(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).expect("mcp.json");
    serde_json::from_str::<Value>(&text).expect("json")["mcpServers"].clone()
}

#[test]
fn servers_are_copied_and_one_of_the_same_name_is_replaced_only_when_asked() {
    let home = home("mcp");
    let project = home.join("work");
    std::fs::write(
        home.join(".claude.json"),
        json!({
            "mcpServers": {"files": {"type": "stdio", "command": "files-mcp"}},
            "projects": {project.to_string_lossy().replace('\\', "/"): {
                "mcpServers": {"local": {"command": "local-mcp"}}
            }}
        })
        .to_string(),
    )
    .expect("claude");
    std::fs::create_dir_all(home.join(".codex")).expect("codex");
    std::fs::write(
        home.join(".codex").join("config.toml"),
        "[mcp_servers.files]\ncommand = \"other-files-mcp\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\n",
    )
    .expect("codex config");
    let target = home.join(".inocode").join("mcp.json");
    std::fs::write(
        &target,
        json!({"mcpServers": {"docs": {"command": "my-docs"}}}).to_string(),
    )
    .expect("mcp.json");

    // Codex's files differs from Claude Code's and docs from the file's:
    // replace the first, keep the second.
    let said = import(
        &home,
        &["mcp", "--project", &project.to_string_lossy()],
        "y\nn\n",
    );
    assert!(said.contains("Replace it?"), "{said}");
    let now = servers(&target);
    assert_eq!(
        now["files"],
        json!({"command": "other-files-mcp"}),
        "{said}"
    );
    assert_eq!(now["docs"], json!({"command": "my-docs"}), "{said}");
    let own = project.join(".inocode").join("mcp.json");
    assert_eq!(servers(&own), json!({"local": {"command": "local-mcp"}}));
    let trust: Value = serde_json::from_str(
        &std::fs::read_to_string(home.join(".inocode").join("mcp-trust.json")).expect("trust"),
    )
    .expect("trust json");
    let answer = trust
        .as_object()
        .expect("answers")
        .values()
        .next()
        .expect("one");
    assert_eq!(answer["allowed"], true);

    // Again with no one answering: nothing differs from Claude Code now but
    // files, which is kept.
    let said = import(&home, &["mcp"], "");
    assert!(said.contains("kept as it is"), "{said}");
    assert_eq!(
        servers(&target)["files"],
        json!({"command": "other-files-mcp"})
    );
}

fn plugin(folder: &Path, name: &str, version: &str) {
    std::fs::create_dir_all(folder.join(".claude-plugin")).expect("plugin");
    std::fs::write(
        folder.join(".claude-plugin").join("plugin.json"),
        json!({"name": name, "version": version}).to_string(),
    )
    .expect("manifest");
}

#[test]
fn plugins_are_copied_on_or_off_and_another_version_is_replaced_only_when_asked() {
    let home = home("plugins");
    let cache = home
        .join(".claude")
        .join("plugins")
        .join("cache")
        .join("official");
    plugin(&cache.join("notes"), "notes", "2.0.0");
    plugin(&cache.join("lint"), "lint", "1.0.0");
    std::fs::write(
        home.join(".claude")
            .join("plugins")
            .join("installed_plugins.json"),
        json!({"version": 2, "plugins": {
            "notes@official": [{"scope": "user", "installPath": cache.join("notes")}],
            "lint@official": [{"scope": "user", "installPath": cache.join("lint")}]
        }})
        .to_string(),
    )
    .expect("installed");
    std::fs::write(
        home.join(".claude").join("settings.json"),
        json!({"enabledPlugins": {"lint@official": false}}).to_string(),
    )
    .expect("settings");
    let root = home.join(".inocode").join("plugins");
    plugin(
        &root.join("installed").join("official").join("notes"),
        "notes",
        "1.0.0",
    );

    let said = import(&home, &["plugins"], "n\n");
    assert!(said.contains("Replace it?"), "{said}");
    let version = |name: &str| -> Value {
        let text = std::fs::read_to_string(
            root.join("installed")
                .join("official")
                .join(name)
                .join(".claude-plugin")
                .join("plugin.json"),
        )
        .expect("manifest");
        serde_json::from_str::<Value>(&text).expect("json")["version"].clone()
    };
    assert_eq!(version("notes"), "1.0.0", "{said}");
    assert_eq!(version("lint"), "1.0.0", "{said}");
    let off: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("disabled.json")).expect("off"))
            .expect("json");
    assert_eq!(off, json!(["lint@official"]));

    let said = import(&home, &["plugins"], "y\n");
    assert_eq!(version("notes"), "2.0.0", "{said}");
    assert!(
        said.contains("lint@official: already installed at version 1.0.0"),
        "{said}"
    );
}

/// A conversation of Claude Code in `home`, in `folder`, beginning with
/// `first`.
fn claude_conversation(home: &Path, id: &str, folder: &Path, first: &str) {
    let lines = [
        json!({"type": "user", "cwd": folder, "timestamp": format!("2026-11-0{}T00:00:00Z", id.len()),
               "message": {"role": "user", "content": first}}),
        json!({"type": "assistant", "cwd": folder,
               "message": {"id": "m1", "model": "claude-x", "role": "assistant",
                           "content": [{"type": "text", "text": "done"}]}}),
    ];
    let file = home
        .join(".claude")
        .join("projects")
        .join("work")
        .join(format!("{id}.jsonl"));
    std::fs::create_dir_all(file.parent().unwrap()).expect("folder");
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(file, text).expect("conversation");
}

#[test]
fn chosen_conversations_become_threads_once() {
    let home = home("history");
    let project = home.join("work");
    claude_conversation(&home, "a", &project, "first thing");
    claude_conversation(&home, "bb", &project, "second thing");

    let said = import(&home, &["history"], "2\n");
    assert!(said.contains("second thing"), "{said}");
    assert!(said.contains("1 conversations imported"), "{said}");
    let said = import(&home, &["history"], "all\n");
    assert!(said.contains("(imported)"), "{said}");
    assert!(said.contains("imported before"), "{said}");
    assert!(said.contains("1 conversations imported"), "{said}");
    let said = import(&home, &["history"], "\n");
    assert!(said.contains("0 conversations imported"), "{said}");
}
