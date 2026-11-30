//! `inocode-server import mcp` as a process: the servers of Claude Code
//! and Codex copied into `mcp.json`, a project's into its own file, and a
//! server of the same name replaced only when the person says so
//! (docs/evidence/harness-import.md).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn home(name: &str) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("inocode-import-{name}-{}", std::process::id()));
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
