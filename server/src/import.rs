//! `import mcp [--project <folder>]`: copies the MCP servers of Claude Code,
//! Codex and Claude Desktop into `~/.inocode/mcp.json`, and with
//! `--project` the servers Claude Code keeps for that folder into its
//! `.inocode/mcp.json` (docs/evidence/harness-import.md). A server whose
//! name the file already has with other settings is replaced only when the
//! person says so. `import plugins` copies the plugins Claude Code and Codex
//! installed, on or off as there; one inocode has at another version is
//! replaced only when the person says so. `import history` lists the
//! conversations of Claude Code and Codex and makes a thread of each one
//! the person chooses by number; then it analyses the ones the person
//! chooses, drawing failures, rules, ways that worked and the project's
//! overview as candidates.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use inocode_core::import::{self, Found};
use serde_json::Value;

pub(crate) async fn run(
    words: Vec<String>,
    data: &Path,
    port: u16,
    sandbox_flag: Option<bool>,
) -> io::Result<()> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let project = match words.as_slice() {
        ["mcp"] => None,
        ["mcp", "--project", folder] => Some(PathBuf::from(folder)),
        ["plugins"] => return plugins(data),
        ["history"] => return history(data, port, sandbox_flag).await,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: inocode-server import mcp [--project <folder>] | import plugins | import history",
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

async fn history(data: &Path, port: u16, sandbox_flag: Option<bool>) -> io::Result<()> {
    use inocode_core::import_history;
    let home = home().ok_or_else(|| io::Error::other("no home folder"))?;
    let store = inocode_core::store::Store::open(data.join("inocode.db"))
        .await
        .map_err(|error| io::Error::other(error.message))?;
    let imported = store
        .imported()
        .await
        .map_err(|error| io::Error::other(error.message))?;
    let found = import_history::list(&home);
    if found.is_empty() {
        println!("no conversations of Claude Code or Codex were found");
        return Ok(());
    }
    for (number, conversation) in found.iter().enumerate() {
        let done = imported.contains(&(
            conversation.harness.id().to_string(),
            conversation.id.clone(),
        ));
        println!(
            "{:>4}. {} {:<11} {}  {}{}",
            number + 1,
            conversation
                .started
                .as_deref()
                .unwrap_or("?")
                .get(..10)
                .unwrap_or("?"),
            conversation.harness.name(),
            conversation
                .folder
                .as_ref()
                .map(|folder| folder.display().to_string())
                .unwrap_or_default(),
            conversation.first,
            if done { "  (imported)" } else { "" }
        );
    }
    print!("Numbers to import (such as 1,3,5-9), all, or nothing to stop: ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    let chosen = chosen(answer.trim(), found.len()).map_err(io::Error::other)?;
    let mut made = 0;
    let mut threads: Vec<Option<i64>> = vec![None; found.len()];
    for (thread, key) in store
        .imported_threads()
        .await
        .map_err(|error| io::Error::other(error.message))?
    {
        if let Some(at) = found
            .iter()
            .position(|c| (c.harness.id().to_string(), c.id.clone()) == key)
        {
            threads[at] = Some(thread.0);
        }
    }
    for index in chosen {
        let conversation = &found[index];
        let key = (
            conversation.harness.id().to_string(),
            conversation.id.clone(),
        );
        if imported.contains(&key) {
            println!("{}: imported before", index + 1);
            continue;
        }
        match import_history::import(&store, conversation).await {
            Ok(thread) => {
                println!("{}: thread {}", index + 1, thread.0);
                threads[index] = Some(thread.0);
                made += 1;
            }
            Err(error) => println!("{}: not imported: {}", index + 1, error.message),
        }
    }
    println!("{made} conversations imported");
    analyse(&threads, port, sandbox_flag).await
}

/// Asks which imported conversations to analyse and with which model, and
/// draws from each its failures, rules, ways that worked and overview, as
/// candidates for the knowledge tab.
async fn analyse(threads: &[Option<i64>], port: u16, sandbox_flag: Option<bool>) -> io::Result<()> {
    if threads.iter().all(Option::is_none) {
        return Ok(());
    }
    print!(
        "Numbers to analyse for failures, rules, ways and the overview (such as 1,3,5-9), all, or nothing to stop: "
    );
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    let picked: Vec<usize> = chosen(answer.trim(), threads.len())
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|index| {
            let imported = threads[*index].is_some();
            if !imported {
                println!("{}: not imported, not analysed", index + 1);
            }
            imported
        })
        .collect();
    if picked.is_empty() {
        return Ok(());
    }
    print!("Model (provider/model, or nothing for each thread's own): ");
    io::stdout().flush()?;
    let mut model = String::new();
    io::stdin().lock().read_line(&mut model)?;
    let model = Some(model.trim().to_string()).filter(|model| !model.is_empty());
    let mut server = crate::run::server(port, sandbox_flag).await?;
    let mut found = [0u64; 4];
    for (number, index) in picked.iter().enumerate() {
        let thread = threads[*index].unwrap_or_default();
        let asked = crate::run::ask(
            &mut server,
            number as u64 + 1,
            "thread/extract",
            serde_json::json!({ "thread_id": thread, "extract": true, "model": model }),
        )
        .await;
        match asked {
            Ok(drawn) => {
                let n = |key: &str| drawn[key].as_u64().unwrap_or(0);
                let counts = [n("lessons"), n("rules"), n("procedures"), n("overviews")];
                for (sum, count) in found.iter_mut().zip(counts) {
                    *sum += count;
                }
                println!(
                    "{}: failures {}, rules {}, ways {}, overview {}",
                    index + 1,
                    counts[0],
                    counts[1],
                    counts[2],
                    counts[3]
                );
            }
            Err(error) => println!("{}: not analysed: {error}", index + 1),
        }
    }
    println!(
        "candidates for the knowledge tab: failures {}, rules {}, ways {}, overview {}",
        found[0], found[1], found[2], found[3]
    );
    Ok(())
}

/// The indexes `answer` names among `count` numbered items: numbers and
/// ranges joined by commas, or `all`.
fn chosen(answer: &str, count: usize) -> Result<Vec<usize>, String> {
    if answer.is_empty() {
        return Ok(Vec::new());
    }
    if answer.eq_ignore_ascii_case("all") {
        return Ok((0..count).collect());
    }
    let number = |text: &str| -> Result<usize, String> {
        match text.trim().parse::<usize>() {
            Ok(number) if (1..=count).contains(&number) => Ok(number - 1),
            _ => Err(format!("{} is not a number from 1 to {count}", text.trim())),
        }
    };
    let mut chosen = Vec::new();
    for part in answer.split(',').filter(|part| !part.trim().is_empty()) {
        match part.split_once('-') {
            Some((from, to)) => {
                let (from, to) = (number(from)?, number(to)?);
                chosen.extend(from.min(to)..=from.max(to));
            }
            None => chosen.push(number(part)?),
        }
    }
    chosen.sort_unstable();
    chosen.dedup();
    Ok(chosen)
}

/// The person's home folder, where the other harnesses keep their files.
fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}
