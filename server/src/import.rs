//! `import mcp [--project <folder>]`: copies the MCP servers of Claude Code,
//! Codex and Claude Desktop into `~/.inocode/mcp.json`, and with
//! `--project` the servers Claude Code keeps for that folder into its
//! `.inocode/mcp.json` (docs/evidence/harness-import.md). A server whose
//! name the file already has with other settings is replaced only when the
//! person says so. `import plugins` copies the plugins Claude Code and Codex
//! installed, on or off as there; one inocode has at another version is
//! replaced only when the person says so.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use inocode_core::import::{self, Found};
use serde_json::Value;

pub(crate) fn run(words: Vec<String>, data: &Path) -> io::Result<()> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let project = match words.as_slice() {
        ["mcp"] => None,
        ["mcp", "--project", folder] => Some(PathBuf::from(folder)),
        ["plugins"] => return plugins(data),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: inocode-server import mcp [--project <folder>] | import plugins",
            ))
        }
    };
    if let Some(project) = &project {
        if !project.is_dir() {
            return Err(io::Error::other(format!(
                "{} is not a folder",
                project.display()
            )));
        }
    }
    let home = home().ok_or_else(|| io::Error::other("no home folder"))?;
    let found = import::mcp_servers(&home, project.as_deref());
    for problem in &found.problems {
        eprintln!("{problem}");
    }
    let mut answers = io::stdin().lock();
    let target = data.join("mcp.json");
    let chosen = choose(&target, found.everywhere, &mut answers)?;
    if !chosen.is_empty() {
        import::write(&target, &chosen).map_err(io::Error::other)?;
    }
    println!("{} servers copied into {}", chosen.len(), target.display());
    if let Some(project) = project {
        let target = import::project_file(&project);
        let chosen = choose(&target, found.project, &mut answers)?;
        if !chosen.is_empty() {
            import::write_project(data, &project, &chosen).map_err(io::Error::other)?;
        }
        println!("{} servers copied into {}", chosen.len(), target.display());
    }
    Ok(())
}

/// The servers of `found` to write into the `mcp.json` at `target`: each
/// one the file does not have, and each one it has with other settings
/// that the person, asked on `answers`, says to replace.
fn choose(
    target: &Path,
    found: Vec<Found>,
    answers: &mut impl BufRead,
) -> io::Result<Vec<(String, Value)>> {
    let mut current = import::listed(target).map_err(io::Error::other)?;
    let mut chosen: Vec<(String, Value)> = Vec::new();
    for server in found {
        let name = &server.name;
        match current.get(name) {
            Some(existing) if *existing == server.settings => {
                println!("{name}: already in {} as it is", target.display());
                continue;
            }
            Some(existing) => {
                println!(
                    "{name} of {} differs from the one in {}:\n  now:  {existing}\n  from: {}",
                    server.source,
                    target.display(),
                    server.settings
                );
                print!("Replace it? [y/N] ");
                io::stdout().flush()?;
                let mut answer = String::new();
                answers.read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    println!("{name}: kept as it is");
                    continue;
                }
            }
            None => {}
        }
        println!("{name}: from {}", server.source);
        for note in &server.notes {
            println!("  {note}");
        }
        current.insert(name.clone(), server.settings.clone());
        chosen.retain(|(other, _)| other != name);
        chosen.push((server.name, server.settings));
    }
    Ok(chosen)
}

fn plugins(data: &Path) -> io::Result<()> {
    let home = home().ok_or_else(|| io::Error::other("no home folder"))?;
    let (found, notes) = import::plugins(&home);
    for note in &notes {
        println!("{note}");
    }
    let root = data.join("plugins");
    let mut answers = io::stdin().lock();
    let mut copied = 0;
    for plugin in found {
        let id = format!("{}@{}", plugin.name, plugin.catalog);
        let shown = |version: &Option<String>| version.clone().unwrap_or_else(|| "unknown".into());
        match import::installed_version(&root, &plugin.catalog, &plugin.name) {
            Some(version) if version.is_some() && version == plugin.version => {
                println!("{id}: already installed at version {}", shown(&version));
                continue;
            }
            Some(version) => {
                println!(
                    "{id} of {} is version {}; inocode has version {}",
                    plugin.source,
                    shown(&plugin.version),
                    shown(&version)
                );
                print!("Replace it? [y/N] ");
                io::stdout().flush()?;
                let mut answer = String::new();
                answers.read_line(&mut answer)?;
                if !matches!(answer.trim(), "y" | "Y" | "yes") {
                    println!("{id}: kept as it is");
                    continue;
                }
            }
            None => {}
        }
        import::install(&root, &plugin).map_err(io::Error::other)?;
        println!(
            "{id}: from {}, version {}, {}",
            plugin.source,
            shown(&plugin.version),
            if plugin.enabled { "on" } else { "off" }
        );
        copied += 1;
    }
    println!("{copied} plugins copied into {}", root.display());
    Ok(())
}

/// The person's home folder, where the other harnesses keep their files.
fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}
