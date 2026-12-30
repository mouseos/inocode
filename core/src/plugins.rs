//! Plugins of the Claude and Codex catalogs: the model finds them with
//! `plugin_search` and installs one with `plugin_install` once the person
//! approves; an installed plugin brings its skills and MCP servers. Design
//! and sources: docs/evidence/plugin-mechanism.md.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::conversation::ToolSpec;
use crate::store::Store;

pub(crate) const SEARCH: &str = "plugin_search";
pub(crate) const INSTALL: &str = "plugin_install";
/// How many plugins a search returns unless the model asks for another
/// number.
const SEARCH_LIMIT: usize = 8;
/// How long one git command may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Characters of a skill's description shown to the model.
const DESCRIPTION_CHARS: usize = 500;

/// A catalog of plugins: a git repository, the ref to take, and where its
/// list of plugins is in it.
pub(crate) struct Catalog {
    /// Its checkout's folder under `catalogs`.
    pub folder: String,
    pub repository: String,
    pub reference: String,
    pub file: String,
    /// A folder on this machine, read where it is instead of a checkout.
    pub local: Option<PathBuf>,
}

/// Where a catalog keeps its list of plugins: Claude Code's place, then
/// Codex's.
const CATALOG_FILES: [&str; 2] = [
    ".claude-plugin/marketplace.json",
    ".agents/plugins/marketplace.json",
];
/// The catalogs the person added, beside the plugins
/// (docs/evidence/gui-thread-features.md).
const ADDED: &str = "catalogs.json";

/// The folder of inocode's own catalog, the only one that can recommend plugins.
const OWN_CATALOG: &str = "inocode";

/// The official catalogs of Claude Code, Codex and inocode.
fn official() -> Vec<Catalog> {
    vec![
        Catalog {
            folder: "claude".into(),
            repository: "https://github.com/anthropics/claude-plugins-official.git".into(),
            reference: "HEAD".into(),
            file: CATALOG_FILES[0].into(),
            local: None,
        },
        Catalog {
            folder: "codex".into(),
            repository: "https://github.com/openai/plugins.git".into(),
            reference: "HEAD".into(),
            file: CATALOG_FILES[1].into(),
            local: None,
        },
        Catalog {
            folder: OWN_CATALOG.into(),
            repository: "https://github.com/mouseos/inocode-plugins.git".into(),
            reference: "HEAD".into(),
            file: CATALOG_FILES[0].into(),
            local: None,
        },
    ]
}

/// A catalog the person added: its name in its list, and where it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Added {
    name: String,
    /// A git repository, or the absolute path of a folder.
    source: String,
    file: String,
    local: bool,
}

impl Added {
    fn catalog(&self) -> Catalog {
        Catalog {
            folder: format!("added-{}", self.name),
            repository: self.source.clone(),
            reference: "HEAD".into(),
            file: self.file.clone(),
            local: self.local.then(|| PathBuf::from(&self.source)),
        }
    }
}

fn added(root: &Path) -> Vec<Added> {
    std::fs::read_to_string(root.join(ADDED))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_added(root: &Path, list: &[Added]) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("cannot make {}: {error}", root.display()))?;
    let text = serde_json::to_string_pretty(list).map_err(|error| error.to_string())?;
    std::fs::write(root.join(ADDED), text)
        .map_err(|error| format!("cannot write {}: {error}", root.join(ADDED).display()))
}

/// The official catalogs and those the person added.
fn catalogs(root: &Path) -> Vec<Catalog> {
    let mut all = official();
    all.extend(added(root).iter().map(Added::catalog));
    all
}

/// Where plugins live: beside the thread store.
pub(crate) fn folder(store: &Store) -> PathBuf {
    store.files_folder().with_file_name("plugins")
}

/// The folder of the database and `settings.json` (`~/.inocode`).
pub(crate) fn data_folder(store: &Store) -> PathBuf {
    let files = store.files_folder();
    files.parent().map(Path::to_path_buf).unwrap_or(files)
}

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: SEARCH.into(),
            description:
                "Search the plugin catalogs of Claude Code, Codex and inocode for a plugin \
                that adds what the task needs (skills, MCP servers). Returns plugins as \
                name@catalog with their description and whether they are installed."
                    .into(),
            parameters: json!({
                "type": "object",
                "required": ["query"],
                "additionalProperties": false,
                "properties": {
                    "query": {"type": "string", "description": "Words describing the plugin."},
                    "limit": {"type": "integer", "minimum": 1}
                }
            }),
        },
        ToolSpec {
            name: INSTALL.into(),
            description: "Install a plugin found with plugin_search. The person is asked \
                first. Its skills are listed with your next request and its MCP servers' \
                tools are available from then on. Install only a plugin the task needs."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["plugin"],
                "additionalProperties": false,
                "properties": {
                    "plugin": {"type": "string", "description": "name@catalog, as plugin_search returned it."}
                }
            }),
        },
    ]
}

pub(crate) async fn search(store: &Store, arguments: &str) -> Result<String, String> {
    search_in(&folder(store), &catalogs(&folder(store)), arguments).await
}

pub(crate) async fn install(store: &Store, arguments: &str) -> Result<String, String> {
    let answer = install_from(&folder(store), &catalogs(&folder(store)), arguments, false).await?;
    store.forget_mcp().await;
    Ok(answer)
}

/// Installs a plugin the person chose on a screen. An inocode plugin is
/// installed only as `plugins/preview` showed it (docs/plugin-spec.md, Q10).
pub(crate) async fn install_by_person(store: &Store, plugin: &str) -> Result<String, String> {
    let arguments = json!({ "plugin": plugin }).to_string();
    let answer = install_from(&folder(store), &catalogs(&folder(store)), &arguments, true).await?;
    store.forget_mcp().await;
    Ok(answer)
}

/// The plugins of inocode's own catalog installed without being asked for
/// (docs/evidence/default-plugins.md). They are named here, not in the
/// catalog, so that a change of the catalog cannot install a plugin on
/// everyone's machine.
const DEFAULTS: [&str; 1] = ["cli-printing-press"];

/// The names of [`DEFAULTS`] installed once: one the person removed stays
/// removed.
const DEFAULTS_FILE: &str = "defaults-installed.json";

/// Installs the plugins inocode comes with that were not installed before;
/// gives those installed now and what went wrong with the others, which are
/// tried again the next time.
pub(crate) async fn install_defaults(store: &Store) -> (Vec<String>, Vec<String>) {
    let own: Vec<Catalog> = official()
        .into_iter()
        .filter(|catalog| catalog.folder == OWN_CATALOG)
        .collect();
    let answer = install_defaults_from(&folder(store), &own, &DEFAULTS).await;
    if !answer.0.is_empty() {
        store.forget_mcp().await;
    }
    answer
}

async fn install_defaults_from(
    root: &Path,
    catalogs: &[Catalog],
    names: &[&str],
) -> (Vec<String>, Vec<String>) {
    let record = root.join(DEFAULTS_FILE);
    let mut done: std::collections::BTreeSet<String> = std::fs::read_to_string(&record)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| !done.contains(*name))
        .collect();
    let (mut installed, mut failed) = (Vec::new(), Vec::new());
    if missing.is_empty() {
        return (installed, failed);
    }
    let (entries, unavailable) = entries(root, catalogs).await;
    for name in missing {
        let Some(entry) = entries.iter().find(|entry| entry.name == name) else {
            failed.push(match unavailable.is_empty() {
                true => format!("{name}: the catalog does not list it"),
                false => format!("{name}: {}", unavailable.join("; ")),
            });
            continue;
        };
        let id = format!("{name}@{}", entry.catalog);
        if !installed_at(root, &entry.catalog, name).is_dir() {
            let arguments = json!({ "plugin": id }).to_string();
            if let Err(error) = install_from(root, catalogs, &arguments, false).await {
                failed.push(format!("{id}: {error}"));
                continue;
            }
            installed.push(id);
        }
        done.insert(name.to_string());
        if let Err(error) = crate::plugin_host::write_json(&record, &done) {
            failed.push(error);
        }
    }
    (installed, failed)
}

/// The folders of the programs that the skills of the plugins turned on
/// call, for the `PATH` of commands.
pub(crate) fn programs(store: &Store) -> Vec<PathBuf> {
    programs_in(&folder(store))
}

fn programs_in(root: &Path) -> Vec<PathBuf> {
    let off = disabled(root);
    Installed::every(root)
        .iter()
        .filter(|plugin| !off.contains(&plugin.id()) && !plugin.skills().is_empty())
        .map(|plugin| plugin.root().join(crate::plugin_host::BIN_FOLDER))
        .filter(|folder| folder.is_dir())
        .collect()
}

/// What the person is shown before installing `plugin` from a screen, and
/// whether they must approve it first (an inocode plugin); the plugin is
/// kept so that what they approve is what is installed.
pub(crate) async fn preview_for_person(store: &Store, plugin: &str) -> Result<Value, String> {
    let arguments = json!({ "plugin": plugin }).to_string();
    let (items, approve, contents) =
        preview_in(&folder(store), &catalogs(&folder(store)), &arguments).await?;
    Ok(json!({
        "plugin": plugin,
        "text": format!("{plugin}{}", describe(&items)),
        "items": items,
        "approve": approve,
        "contents": contents,
    }))
}

/// What the store shows of `plugin` on its page: of an installed one the
/// installed files, of one in its catalog's checkout those, else what
/// `preview_for_person` fetches.
pub(crate) async fn details(store: &Store, plugin: &str) -> Result<Value, String> {
    let root = folder(store);
    if let Ok(installed) = find(&root, plugin) {
        return Ok(json!({"plugin": plugin, "contents": contents(&installed)}));
    }
    let (entries, _) = entries(&root, &catalogs(&root)).await;
    let here = entries
        .iter()
        .find(|entry| format!("{}@{}", entry.name, entry.catalog) == plugin)
        .and_then(|entry| Some((entry, in_checkout(&entry.checkout, &entry.source)?)))
        .filter(|(_, folder)| folder.is_dir());
    match here {
        Some((entry, folder)) => {
            let found = Installed::at(entry.name.clone(), entry.catalog.clone(), folder, &root);
            Ok(json!({"plugin": plugin, "contents": contents(&found)}))
        }
        None => preview_for_person(store, plugin).await,
    }
}

/// The plugins of the store's `category` (`all` for every one), or how many
/// each category and catalog has; only those of `catalog` when it is given.
pub(crate) async fn browse(root: &Path, category: Option<&str>, catalog: Option<&str>) -> Value {
    browse_in(root, &catalogs(root), category, catalog).await
}

async fn browse_in(
    root: &Path,
    catalogs: &[Catalog],
    category: Option<&str>,
    catalog: Option<&str>,
) -> Value {
    let (mut entries, unavailable) = entries(root, catalogs).await;
    entries.retain(|entry| catalog.is_none_or(|catalog| entry.catalog == catalog));
    let of = |entry: &Entry| {
        entry.interface["category"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    let mut answer = match category {
        Some(category) => json!({"category": category, "plugins": entries
            .iter()
            .filter(|entry| category == "all" || of(entry) == category)
            .map(|entry| json!({
                "plugin": format!("{}@{}", entry.name, entry.catalog),
                "catalog": entry.catalog,
                "name": entry.interface["displayName"],
                "description": entry.interface["shortDescription"],
                "installed": installed_at(root, &entry.catalog, &entry.name).is_dir(),
            }))
            .collect::<Vec<_>>()}),
        None => {
            let mut counts = std::collections::BTreeMap::new();
            let mut sources = std::collections::BTreeMap::new();
            for entry in &entries {
                *counts.entry(of(entry)).or_insert(0) += 1;
                *sources.entry(entry.catalog.as_str()).or_insert(0) += 1;
            }
            json!({ "categories": counts, "catalogs": sources })
        }
    };
    if !unavailable.is_empty() {
        answer["unavailable_catalogs"] = json!(unavailable);
    }
    answer
}

/// The picture of `name@catalog` as a PNG: the one its files name, else its
/// site's. `None` when neither has one.
pub(crate) async fn icon(
    store: &Store,
    plugin: &str,
    dark: bool,
) -> Result<Option<Vec<u8>>, String> {
    let root = folder(store);
    let (entries, _) = entries(&root, &catalogs(&root)).await;
    let (name, catalog) = plugin
        .rsplit_once('@')
        .filter(|(name, catalog)| plain(name) && plain(catalog))
        .ok_or("give the plugin as name@catalog")?;
    let entry = entries
        .iter()
        .find(|entry| entry.name == name && entry.catalog == catalog);
    let folders = [
        entry.and_then(|entry| in_checkout(&entry.checkout, &entry.source)),
        Some(installed_at(&root, catalog, name)),
    ];
    for folder in folders.into_iter().flatten() {
        let manifest = manifest(&folder);
        if let Some(png) = crate::plugin_store::pictures(&manifest, dark)
            .into_iter()
            .filter_map(|path| inside(&folder, path).ok())
            .find_map(|file| crate::plugin_store::picture_at(&file))
        {
            return Ok(Some(png));
        }
    }
    let Some(site) = entry
        .map(|entry| entry.site.as_str())
        .filter(|site| !site.is_empty())
    else {
        return Ok(None);
    };
    let kept = root.join("icons").join(format!("{catalog}-{name}.png"));
    Ok(crate::plugin_store::picture_of_site(&kept, site).await)
}

/// What is in a plugin, as its page in the store lists it.
fn contents(plugin: &Installed) -> Value {
    let manifest = &plugin.manifest;
    let own = manifest.get("interface").unwrap_or(&Value::Null);
    let prompts: Vec<&str> = match own.get("defaultPrompt") {
        Some(Value::String(prompt)) => vec![prompt],
        Some(Value::Array(prompts)) => prompts.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let text = |of: &Value, key: &str| of.get(key).and_then(Value::as_str).map(str::to_string);
    json!({
        "version": text(manifest, "version"),
        "description": text(own, "longDescription").or_else(|| text(manifest, "description")),
        "prompts": prompts.iter().take(3).collect::<Vec<_>>(),
        "skills": plugin.skills().iter().map(|skill| json!({
            "name": skill.name,
            "description": skill.description.chars().take(DESCRIPTION_CHARS).collect::<String>(),
        })).collect::<Vec<_>>(),
        "servers": plugin.listed().iter().map(|(name, settings)| json!({
            "name": name,
            "description": text(settings, "url").or_else(|| {
                text(settings, "command").map(|command| command.replace("${PLUGIN_BIN}/", ""))
            }),
        })).collect::<Vec<_>>(),
        "commands": plugin.commands().iter()
            .map(|(name, _)| format!("/{}:{name}", plugin.name()))
            .collect::<Vec<_>>(),
    })
}

/// One plugin a catalog lists.
struct Entry {
    name: String,
    catalog: String,
    description: String,
    category: String,
    recommended: bool,
    /// How the store shows it (`plugin_store::interface`).
    interface: Value,
    /// The site whose picture shows the plugin when its files have none.
    site: String,
    source: Value,
    /// The catalog's checkout, which relative sources are in.
    checkout: PathBuf,
}

/// The plugins inocode's own catalog recommends.
pub(crate) async fn recommended(root: &Path) -> Result<Value, String> {
    let own: Vec<Catalog> = official()
        .into_iter()
        .filter(|catalog| catalog.folder == OWN_CATALOG)
        .collect();
    recommended_in(root, &own).await
}

async fn recommended_in(root: &Path, catalogs: &[Catalog]) -> Result<Value, String> {
    let (entries, unavailable) = entries(root, catalogs).await;
    if entries.is_empty() && !unavailable.is_empty() {
        return Err(unavailable.join("; "));
    }
    let plugins: Vec<Value> = entries
        .iter()
        .filter(|entry| entry.recommended)
        .map(|entry| {
            json!({
                "plugin": format!("{}@{}", entry.name, entry.catalog),
                "description": entry.description,
                "installed": installed_at(root, &entry.catalog, &entry.name).is_dir(),
            })
        })
        .collect();
    Ok(json!({ "plugins": plugins }))
}

async fn search_in(root: &Path, catalogs: &[Catalog], arguments: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Arguments {
        query: String,
        limit: Option<usize>,
    }
    let arguments: Arguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let query = crate::mcp::words(&arguments.query);
    if query.is_empty() {
        return Err("query must not be empty".into());
    }
    let limit = arguments.limit.unwrap_or(SEARCH_LIMIT);
    if limit == 0 {
        return Err("limit must be greater than zero".into());
    }
    let (entries, unavailable) = entries(root, catalogs).await;
    let documents: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            crate::mcp::words(&format!(
                "{} {} {}",
                entry.name, entry.description, entry.category
            ))
        })
        .collect();
    let plugins: Vec<Value> = crate::mcp::bm25(&documents, &query)
        .into_iter()
        .take(limit)
        .map(|index| {
            let entry = &entries[index];
            json!({
                "plugin": format!("{}@{}", entry.name, entry.catalog),
                "description": entry.description,
                "category": entry.category,
                "installed": installed_at(root, &entry.catalog, &entry.name).is_dir(),
            })
        })
        .collect();
    let mut answer = json!({"plugins": plugins});
    if !unavailable.is_empty() {
        answer["unavailable_catalogs"] = json!(unavailable);
    }
    Ok(answer.to_string())
}

async fn install_from(
    root: &Path,
    catalogs: &[Catalog],
    arguments: &str,
    shown_first: bool,
) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Arguments {
        plugin: String,
    }
    let arguments: Arguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let (name, catalog) = arguments
        .plugin
        .rsplit_once('@')
        .ok_or("give the plugin as name@catalog")?;
    let (entries, unavailable) = entries(root, catalogs).await;
    let entry = entries
        .iter()
        .find(|entry| entry.name == name && entry.catalog == catalog)
        .ok_or_else(|| match unavailable.is_empty() {
            true => format!("no plugin {name} in catalog {catalog}"),
            false => format!(
                "no plugin {name} in catalog {catalog}; unavailable: {}",
                unavailable.join("; ")
            ),
        })?;
    let target = installed_at(root, &entry.catalog, &entry.name);
    let staging = target.with_file_name(format!(".{}.partial", entry.name));
    let previewed = preview_at(root, entry);
    let _ = std::fs::remove_dir_all(&staging);
    if let Some(parent) = staging.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot make {}: {error}", parent.display()))?;
    }
    // What the person was shown when they approved is what is installed.
    let copied = match previewed.is_dir() {
        true => std::fs::rename(&previewed, &staging)
            .map_err(|error| format!("cannot take the shown plugin: {error}")),
        false => stage(entry, root, &staging).await.and_then(|()| {
            match shown_first && staging.join(INOCODE_MANIFEST).exists() {
                true => Err(format!(
                    "show {}@{} to the person before installing it (plugins/preview)",
                    entry.name, entry.catalog
                )),
                false => Ok(()),
            }
        }),
    };
    let checked = copied.and_then(|()| {
        Installed::at(
            entry.name.clone(),
            entry.catalog.clone(),
            staging.clone(),
            root,
        )
        .check()
    });
    if let Err(error) = checked {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    let previous = crate::plugin_host::read_consent(&target);
    replace(&staging, &target)?;

    let plugin = Installed::at(
        entry.name.clone(),
        entry.catalog.clone(),
        target.clone(),
        root,
    );
    if let Some(data) = &plugin.data {
        std::fs::create_dir_all(data)
            .map_err(|error| format!("cannot make {}: {error}", data.display()))?;
        crate::plugin_host::record_install(&target, &plugin.id(), pinned(entry), previous)?;
    }
    let skills: Vec<String> = plugin
        .skills()
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    let servers: Vec<String> = plugin
        .mcp_servers(&[], false)
        .into_iter()
        .map(|server| server.name)
        .collect();
    let mut answer = format!(
        "Installed {}@{} in {}.",
        entry.name,
        entry.catalog,
        target.display()
    );
    answer.push_str(&match skills.is_empty() {
        true => " It has no skills.".to_string(),
        false => format!(
            " Skills, listed with your next request: {}.",
            skills.join(", ")
        ),
    });
    answer.push_str(&match servers.is_empty() {
        true => " It has no MCP servers.".to_string(),
        false => format!(
            " MCP servers, whose tools are available from your next request: {}.",
            servers.join(", ")
        ),
    });
    let unused: Vec<&str> = ["agents", "hooks"]
        .into_iter()
        .filter(|part| target.join(part).exists())
        .collect();
    if !unused.is_empty() {
        answer.push_str(&format!(" Not used here: {}.", unused.join(", ")));
    }
    Ok(answer)
}

/// Copies the plugin's files into `staging`.
async fn stage(entry: &Entry, root: &Path, staging: &Path) -> Result<(), String> {
    let download = root
        .join("downloads")
        .join(format!("{}-{}", entry.catalog, entry.name));
    let copied = fetch_source(entry, &download).await.and_then(|source| {
        copy_folder(&source, staging).map_err(|error| format!("cannot copy the plugin: {error}"))
    });
    let _ = std::fs::remove_dir_all(&download);
    copied?;
    if !staging.join(INOCODE_MANIFEST).exists() {
        return Ok(());
    }
    // An inocode plugin fetched from elsewhere is taken at a fixed commit
    // (docs/plugin-spec.md, candidate 17).
    let remote = matches!(
        entry.source.get("source").and_then(Value::as_str),
        Some("url" | "github" | "git-subdir")
    );
    if remote && pinned(entry).is_none() {
        return Err(format!(
            "{}@{} must be fixed to a 40-character commit sha in its catalog",
            entry.name, entry.catalog
        ));
    }
    crate::plugin_host::fetch_binaries(staging, &manifest(staging)).await
}

/// The 40-character commit sha the catalog fixes the plugin to.
fn pinned(entry: &Entry) -> Option<String> {
    entry
        .source
        .get("sha")
        .and_then(Value::as_str)
        .filter(|sha| sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// Puts `staging` in place of `target`; the plugin installed before stays
/// when that fails.
fn replace(staging: &Path, target: &Path) -> Result<(), String> {
    let old = target.with_file_name(format!(
        ".{}.old",
        target.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = std::fs::remove_dir_all(&old);
    let had = target.exists();
    if had {
        std::fs::rename(target, &old)
            .map_err(|error| format!("cannot move the installed plugin aside: {error}"))?;
    }
    if let Err(error) = std::fs::rename(staging, target) {
        if had {
            let _ = std::fs::rename(&old, target);
        }
        let _ = std::fs::remove_dir_all(staging);
        return Err(format!("cannot put the plugin in place: {error}"));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Where a plugin shown for approval waits until it is installed.
fn preview_at(root: &Path, entry: &Entry) -> PathBuf {
    root.join("previews")
        .join(format!("{}-{}", entry.catalog, entry.name))
}

/// What the person is shown before approving `plugin_install`: the
/// commands its MCP servers run, the addresses they reach, and the
/// variables of the environment they ask for. The plugin is fetched for
/// this and kept, so that the approved files are the ones installed.
pub(crate) async fn preview(store: &Store, arguments: &str) -> String {
    match preview_in(&folder(store), &catalogs(&folder(store)), arguments).await {
        Ok((items, ..)) => describe(&items),
        Err(error) => format!(". Its contents could not be shown: {error}"),
    }
}

async fn preview_in(
    root: &Path,
    catalogs: &[Catalog],
    arguments: &str,
) -> Result<(Vec<Value>, bool, Value), String> {
    #[derive(Deserialize)]
    struct Arguments {
        plugin: String,
    }
    let arguments: Arguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let (name, catalog) = arguments
        .plugin
        .rsplit_once('@')
        .ok_or("give the plugin as name@catalog")?;
    let (entries, _) = entries(root, catalogs).await;
    let entry = entries
        .iter()
        .find(|entry| entry.name == name && entry.catalog == catalog)
        .ok_or_else(|| format!("no plugin {name} in catalog {catalog}"))?;
    let previewed = preview_at(root, entry);
    let _ = std::fs::remove_dir_all(&previewed);
    if let Err(error) = stage(entry, root, &previewed).await {
        let _ = std::fs::remove_dir_all(&previewed);
        return Err(error);
    }
    let plugin = Installed::at(entry.name.clone(), entry.catalog.clone(), previewed, root);
    if let Err(error) = plugin.check() {
        let _ = std::fs::remove_dir_all(&plugin.root);
        return Err(format!("it cannot be installed: {error}"));
    }
    Ok((
        brings(&plugin),
        plugin.inocode().is_some(),
        contents(&plugin),
    ))
}

/// What `plugin` brings, as the person reads it before approving: one item
/// for each server and for each thing its manifest asks for
/// (docs/plugin-spec.md, section 6.1). Screens show the items in their own
/// words; the model reads them as `describe` puts them.
fn brings(plugin: &Installed) -> Vec<Value> {
    let mut items = Vec::new();
    for (name, settings) in plugin.listed() {
        let text = |key: &str| settings.get(key).and_then(Value::as_str);
        let mut item = match (text("command"), text("url")) {
            (Some(command), _) => {
                let args = settings
                    .get("args")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str);
                let line = std::iter::once(command)
                    .chain(args)
                    .collect::<Vec<_>>()
                    .join(" ");
                json!({"kind": "server", "name": name, "command": line})
            }
            (None, Some(url)) => json!({
                "kind": "server",
                "name": name,
                "host": reqwest::Url::parse(url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .unwrap_or_else(|| url.to_string()),
            }),
            (None, None) => json!({"kind": "server", "name": name}),
        };
        let mut variables = Vec::new();
        variables_in(&settings, &mut variables);
        variables.retain(|variable| {
            !ROOT_VARIABLES.contains(&variable.as_str())
                && !(plugin.data.is_some()
                    && [DATA_VARIABLE, BIN_VARIABLE].contains(&variable.as_str()))
        });
        variables.sort();
        variables.dedup();
        if !variables.is_empty() {
            item["variables"] = json!(variables);
        }
        items.push(item);
    }
    let unused: Vec<&str> = ["agents", "hooks"]
        .into_iter()
        .filter(|part| plugin.root.join(part).exists())
        .collect();
    if !unused.is_empty() {
        items.push(json!({"kind": "unused", "parts": unused}));
    }
    if let Some(manifest) = plugin.inocode() {
        items.extend(brings_inocode(plugin, manifest));
    }
    items
}

/// What an inocode plugin's manifest asks for.
fn brings_inocode(plugin: &Installed, manifest: &Value) -> Vec<Value> {
    let mut items = Vec::new();
    let names = |key: &str, field: &str| -> Vec<String> {
        manifest
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get(field).and_then(Value::as_str).map(str::to_string))
            .collect()
    };
    if let Some(version) = manifest.get("version").and_then(Value::as_str) {
        items.push(json!({"kind": "version", "version": version}));
    }
    let permissions = manifest.get("permissions").unwrap_or(&Value::Null);
    for key in ["browser", "provider", "background"] {
        if permissions.get(key) == Some(&Value::Bool(true)) {
            items.push(json!({"kind": "permission", "permission": key}));
        }
    }
    let events: Vec<&str> = permissions
        .pointer("/hooks/events")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !events.is_empty() {
        items.push(json!({"kind": "hooks", "events": events}));
    }
    for key in ["network", "files", "process"] {
        if let Some(value) = permissions.get(key) {
            items.push(json!({"kind": "declares", "what": key, "value": value}));
        }
    }
    items.push(json!({"kind": "not_enforced"}));
    for (key, field) in [
        ("views", "id"),
        ("commands", "id"),
        ("keybindings", "key"),
        ("background", "id"),
    ] {
        let found = names(key, field);
        if !found.is_empty() {
            items.push(json!({"kind": "parts", "what": key, "names": found}));
        }
    }
    if let Some(binaries) = manifest
        .get("binaries")
        .and_then(|binaries| binaries.get(crate::plugin_host::platform()))
    {
        items.push(json!({
            "kind": "programs",
            "url": binaries.get("url").and_then(Value::as_str).unwrap_or(""),
            "sha256": binaries.get("sha256").and_then(Value::as_str).unwrap_or(""),
        }));
    }
    let runnable = crate::plugin_host::runnable_in_skills(plugin);
    if !runnable.is_empty() {
        items.push(json!({"kind": "runnable", "files": runnable}));
    }
    if let Some(installed) = &plugin.installed {
        if installed.join(INOCODE_MANIFEST).exists() {
            let changed = crate::plugin_host::changes(&self::manifest(installed), manifest);
            if !changed.is_empty() {
                items.push(json!({"kind": "changed", "parts": changed}));
            }
        }
    }
    items
}

/// The items of `brings` as the model reads them.
fn describe(items: &[Value]) -> String {
    let joined = |item: &Value, key: &str| -> String {
        item.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let lines: Vec<String> = items
        .iter()
        .map(|item| {
            let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or("");
            let name = text("name");
            match text("kind") {
                "server" => {
                    let mut line = match (item.get("command"), item.get("host")) {
                        (Some(_), _) => {
                            format!("MCP server {name} runs `{}` outside the sandbox", text("command"))
                        }
                        (None, Some(_)) => format!("MCP server {name} connects to {}", text("host")),
                        (None, None) => {
                            format!("MCP server {name} names neither a command nor an address")
                        }
                    };
                    if item.get("variables").is_some() {
                        line.push_str(&format!(
                            " and asks for the variables {} (filled only when listed in pluginVariables of mcp.json)",
                            joined(item, "variables")
                        ));
                    }
                    line
                }
                "unused" => format!("not used here: {}", joined(item, "parts")),
                "version" => format!("version {}", text("version")),
                "permission" => match text("permission") {
                    "browser" => "PERMISSION browser: it drives a browser and reads the pages",
                    "provider" => "PERMISSION provider: it gets whole conversations and API keys",
                    _ => "PERMISSION background: it runs work that keeps going",
                }
                .to_string(),
                "hooks" => format!(
                    "PERMISSION hooks: it can stop or comment on {}",
                    joined(item, "events")
                ),
                "declares" => format!(
                    "declares {} {}",
                    text("what"),
                    item.get("value").unwrap_or(&Value::Null)
                ),
                "not_enforced" => "what it declares for network, files and programs is not \
                                   enforced: its programs can do what the person can"
                    .to_string(),
                "parts" => format!(
                    "{}: {}",
                    match text("what") {
                        "keybindings" => "key bindings",
                        "background" => "background work",
                        what => what,
                    },
                    joined(item, "names")
                ),
                "programs" => format!("programs from {} (sha256 {})", text("url"), text("sha256")),
                "runnable" => format!(
                    "its skills hold files that can run: {}",
                    joined(item, "files")
                ),
                _ => format!(
                    "changed since the installed version: {}",
                    joined(item, "parts")
                ),
            }
        })
        .collect();
    match lines.is_empty() {
        true => ". It has no MCP servers".to_string(),
        false => format!(". It brings: {}", lines.join("; ")),
    }
}

/// The names of the `${NAME}`s in `value`.
fn variables_in(value: &Value, names: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${") {
                let Some(length) = rest[start..].find('}') else {
                    break;
                };
                names.push(rest[start + 2..start + length].to_string());
                rest = &rest[start + length + 1..];
            }
        }
        Value::Array(items) => items.iter().for_each(|item| variables_in(item, names)),
        Value::Object(fields) => fields.values().for_each(|item| variables_in(item, names)),
        _ => {}
    }
}

/// The folder of the plugin's own files: from the catalog's checkout, or
/// fetched with git into `download`.
async fn fetch_source(entry: &Entry, download: &Path) -> Result<PathBuf, String> {
    let field = |key: &str| entry.source.get(key).and_then(Value::as_str);
    let reference = || field("sha").or(field("ref")).unwrap_or("HEAD").to_string();
    let repository = |url: &str| match url.contains("://") || url.starts_with("git@") {
        true => url.to_string(),
        false => format!("https://github.com/{url}.git"),
    };
    match (&entry.source, field("source")) {
        (Value::String(path), _) => inside(&entry.checkout, path),
        (_, Some("local")) => inside(
            &entry.checkout,
            field("path").ok_or("the source has no path")?,
        ),
        (_, Some("url")) => {
            let url = field("url").ok_or("the source has no url")?;
            fetch(&repository(url), &reference(), download).await?;
            Ok(download.to_path_buf())
        }
        (_, Some("github")) => {
            let repo = field("repo").ok_or("the source has no repo")?;
            fetch(&repository(repo), &reference(), download).await?;
            Ok(download.to_path_buf())
        }
        (_, Some("git-subdir")) => {
            let url = field("url").ok_or("the source has no url")?;
            fetch(&repository(url), &reference(), download).await?;
            inside(download, field("path").ok_or("the source has no path")?)
        }
        (_, kind) => Err(format!(
            "plugins from a {} source are not installed here",
            kind.unwrap_or("unknown")
        )),
    }
}

/// The checkouts fetched in this process; each catalog is fetched once,
/// and again when the person asks for the catalogs to be updated.
static FETCHED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// Held while catalogs are fetched, added or removed.
static FETCHING: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn fetching() -> tokio::sync::MutexGuard<'static, ()> {
    FETCHING
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

fn checkout_of(root: &Path, catalog: &Catalog) -> PathBuf {
    catalog
        .local
        .clone()
        .unwrap_or_else(|| root.join("catalogs").join(&catalog.folder))
}

/// The plugins of every catalog, each catalog fetched once per process, and
/// the catalogs that could not be read.
async fn entries(root: &Path, catalogs: &[Catalog]) -> (Vec<Entry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut unavailable = Vec::new();
    let read = read_catalogs(root, catalogs).await;
    for (catalog, (listed, problem)) in catalogs.iter().zip(read) {
        entries.extend(listed);
        if let Some(problem) = problem {
            unavailable.push(format!("{}: {problem}", catalog.repository));
        }
    }
    (entries, unavailable)
}

/// Each catalog's plugins and what went wrong with it, in the order given.
/// A catalog whose fetch failed keeps the plugins of its last checkout.
async fn read_catalogs(root: &Path, catalogs: &[Catalog]) -> Vec<(Vec<Entry>, Option<String>)> {
    let _fetching = fetching().await;
    let mut read = Vec::with_capacity(catalogs.len());
    for catalog in catalogs {
        let checkout = checkout_of(root, catalog);
        let fetched =
            catalog.local.is_some() || FETCHED.lock().expect("fetched lock").contains(&checkout);
        let mut failed = None;
        if !fetched {
            match fetch(&catalog.repository, &catalog.reference, &checkout).await {
                Ok(()) => FETCHED.lock().expect("fetched lock").push(checkout.clone()),
                Err(error) => failed = Some(error),
            }
        }
        read.push(match read_catalog(&checkout, &catalog.file) {
            Ok(mut listed) => {
                for entry in &mut listed {
                    entry.recommended &= catalog.folder == OWN_CATALOG;
                }
                (listed, failed)
            }
            // A catalog whose fetch failed is reported once, for the fetch.
            Err(error) => (Vec::new(), Some(failed.unwrap_or(error))),
        });
    }
    read
}

/// The name a catalog's list gives it.
fn catalog_name(checkout: &Path, file: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(checkout.join(file))
        .map_err(|error| format!("cannot read {file}: {error}"))?;
    let listed: Value =
        serde_json::from_str(&text).map_err(|error| format!("{file} is not valid: {error}"))?;
    listed
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| plain(name))
        .map(str::to_string)
        .ok_or_else(|| format!("{file} has no usable name"))
}

/// The names of the official catalogs fetched before.
fn official_names(root: &Path) -> Vec<String> {
    official()
        .iter()
        .filter_map(|catalog| catalog_name(&checkout_of(root, catalog), &catalog.file).ok())
        .collect()
}

/// Adds the catalog at `source`, a git repository given by its URL or the
/// absolute path of a folder; gives its name.
pub(crate) async fn add_catalog(root: &Path, source: &str) -> Result<String, String> {
    let source = source.trim();
    let _fetching = fetching().await;
    let folder = Path::new(source);
    let local = folder.is_absolute() && folder.is_dir();
    let checkout = if local {
        folder.to_path_buf()
    } else if source.contains("://") || source.starts_with("git@") {
        let staging = root.join("catalogs").join(".adding");
        let _ = std::fs::remove_dir_all(&staging);
        if let Err(error) = fetch(source, "HEAD", &staging).await {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
        staging
    } else {
        return Err(format!(
            "{source} is neither a folder (give its absolute path) nor a git repository URL"
        ));
    };
    let mut list = added(root);
    let checked = CATALOG_FILES
        .iter()
        .find(|file| checkout.join(file).is_file())
        .ok_or_else(|| format!("{source} has no {}", CATALOG_FILES.join(" or ")))
        .and_then(|file| catalog_name(&checkout, file).map(|name| (name, *file)))
        .and_then(|(name, file)| {
            match list.iter().any(|other| other.name == name)
                || official_names(root).contains(&name)
            {
                true => Err(format!("a catalog named {name} is already there")),
                false => Ok((name, file)),
            }
        });
    let (name, file) = match checked {
        Ok(checked) => checked,
        Err(error) => {
            if !local {
                let _ = std::fs::remove_dir_all(&checkout);
            }
            return Err(error);
        }
    };
    let entry = Added {
        name: name.clone(),
        source: source.to_string(),
        file: file.to_string(),
        local,
    };
    if !local {
        let target = checkout_of(root, &entry.catalog());
        let _ = std::fs::remove_dir_all(&target);
        std::fs::rename(&checkout, &target)
            .map_err(|error| format!("cannot keep the catalog's checkout: {error}"))?;
        FETCHED.lock().expect("fetched lock").push(target);
    }
    list.push(entry);
    save_added(root, &list)?;
    Ok(name)
}

/// Removes the catalog the person added under `name`; its plugins stay
/// installed.
pub(crate) async fn remove_catalog(root: &Path, name: &str) -> Result<(), String> {
    let _fetching = fetching().await;
    let mut list = added(root);
    let Some(index) = list.iter().position(|entry| entry.name == name) else {
        return Err(
            match official_names(root).iter().any(|official| official == name) {
                true => format!("{name} is an official catalog and cannot be removed"),
                false => format!("no catalog named {name} was added"),
            },
        );
    };
    let entry = list.remove(index);
    save_added(root, &list)?;
    if !entry.local {
        let checkout = checkout_of(root, &entry.catalog());
        FETCHED
            .lock()
            .expect("fetched lock")
            .retain(|fetched| fetched != &checkout);
        let _ = std::fs::remove_dir_all(&checkout);
    }
    Ok(())
}

/// Fetches every catalog again, or the one named `only`; gives those that
/// could not be fetched or read.
pub(crate) async fn upgrade_catalogs(root: &Path, only: Option<&str>) -> Vec<String> {
    upgrade_in(root, &catalogs(root), only).await
}

async fn upgrade_in(root: &Path, catalogs: &[Catalog], only: Option<&str>) -> Vec<String> {
    {
        let _fetching = fetching().await;
        let again: Vec<PathBuf> = catalogs
            .iter()
            .map(|catalog| (checkout_of(root, catalog), &catalog.file))
            .filter(|(checkout, file)| {
                only.is_none_or(|only| catalog_name(checkout, file).is_ok_and(|name| name == only))
            })
            .map(|(checkout, _)| checkout)
            .collect();
        FETCHED
            .lock()
            .expect("fetched lock")
            .retain(|fetched| !again.contains(fetched));
    }
    entries(root, catalogs).await.1
}

/// The catalogs with their plugins as the settings screen lists them
/// (`plugin/list`), and those that could not be read.
pub(crate) async fn marketplaces(root: &Path) -> Value {
    marketplaces_in(root, &catalogs(root)).await
}

async fn marketplaces_in(root: &Path, catalogs: &[Catalog]) -> Value {
    let off = disabled(root);
    let plugin = |name: &str, catalog: &str, interface: Value| {
        let id = format!("{name}@{catalog}");
        json!({
            "installed": installed_at(root, catalog, name).is_dir(),
            "enabled": !off.contains(&id),
            "id": id,
            "name": name,
            "interface": interface,
        })
    };
    let mut listed = Vec::new();
    let mut errors = Vec::new();
    let mut named = std::collections::HashSet::new();
    let read = read_catalogs(root, catalogs).await;
    let added = added(root);
    for (catalog, (entries, problem)) in catalogs.iter().zip(read) {
        let name = catalog_name(&checkout_of(root, catalog), &catalog.file)
            .unwrap_or_else(|_| catalog.folder.clone());
        if let Some(problem) = problem {
            errors.push(json!({"marketplaceName": name, "message": problem}));
        }
        named.insert(name.clone());
        listed.push(json!({
            "name": name,
            "path": catalog.local,
            "source": catalog.repository,
            "removable": added.iter().any(|entry| entry.name == name),
            "interface": {"displayName": name},
            "plugins": entries
                .iter()
                .map(|entry| {
                    let mut row = plugin(&entry.name, &entry.catalog, entry.interface.clone());
                    row["recommended"] = json!(entry.recommended);
                    row
                })
                .collect::<Vec<_>>(),
        }));
    }
    // Plugins whose catalog is no longer listed stay installed: they are
    // listed under their catalog's name, to be turned off or removed.
    let mut orphans: Vec<(String, Vec<Value>)> = Vec::new();
    for installed in Installed::every(root) {
        if named.contains(&installed.catalog) {
            continue;
        }
        let interface =
            crate::plugin_store::interface(&Value::Null, &installed.manifest, installed.name(), "");
        let row = plugin(installed.name(), &installed.catalog, interface);
        match orphans
            .iter_mut()
            .find(|(catalog, _)| *catalog == installed.catalog)
        {
            Some((_, rows)) => rows.push(row),
            None => orphans.push((installed.catalog.clone(), vec![row])),
        }
    }
    for (catalog, rows) in orphans {
        listed.push(json!({
            "name": catalog,
            "path": null,
            "removable": false,
            "interface": {"displayName": catalog},
            "plugins": rows,
        }));
    }
    json!({"marketplaces": listed, "marketplaceLoadErrors": errors})
}

/// The folder of a plugin whose files are in its catalog's checkout.
fn in_checkout(checkout: &Path, source: &Value) -> Option<PathBuf> {
    let path = match (source, source.get("source").and_then(Value::as_str)) {
        (Value::String(path), _) => path.as_str(),
        (_, Some("local")) => source.get("path").and_then(Value::as_str)?,
        _ => return None,
    };
    inside(checkout, path).ok()
}

fn read_catalog(checkout: &Path, file: &str) -> Result<Vec<Entry>, String> {
    let text = std::fs::read_to_string(checkout.join(file))
        .map_err(|error| format!("cannot read {file}: {error}"))?;
    let listed: Value =
        serde_json::from_str(&text).map_err(|error| format!("{file} is not valid: {error}"))?;
    let catalog = listed
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| plain(name))
        .ok_or_else(|| format!("{file} has no usable name"))?
        .to_string();
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let owner = listed
        .pointer("/owner/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(listed
        .get("plugins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|plugin| {
            let name = plugin
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| plain(name))?;
            let source = plugin.get("source")?.clone();
            let mut description = text(plugin, "description");
            let manifest =
                in_checkout(checkout, &source).map_or(Value::Null, |folder| manifest(&folder));
            if description.is_empty() {
                // Codex lists the description in the plugin's own manifest.
                description = text(&manifest, "description");
                if description.is_empty() {
                    description = manifest
                        .pointer("/interface/shortDescription")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                }
            }
            let interface = crate::plugin_store::interface(plugin, &manifest, name, &description);
            let mut site = text(&interface, "websiteUrl");
            // A page that is only the plugin's folder in the catalog tells of the catalog's owner;
            // the plugin of someone else is shown by the server it works with.
            let folder = in_checkout(checkout, &source);
            let listed_at = source.as_str().unwrap_or("").trim_start_matches("./");
            if !listed_at.is_empty()
                && site
                    .trim_end_matches('/')
                    .ends_with(&format!("/{listed_at}"))
                && interface["developerName"].as_str() != owner.as_deref()
            {
                site = folder
                    .map(|folder| Installed::at(name.into(), catalog.clone(), folder, checkout))
                    .and_then(|plugin| crate::plugin_store::site_of_server(&plugin.listed()))
                    .unwrap_or_default();
            }
            Some(Entry {
                name: name.to_string(),
                site,
                catalog: catalog.clone(),
                category: text(plugin, "category"),
                recommended: plugin.get("recommended") == Some(&Value::Bool(true)),
                interface,
                description,
                source,
                checkout: checkout.to_path_buf(),
            })
        })
        .collect())
}

/// Takes `reference` of `repository` into `folder` with git.
async fn fetch(repository: &str, reference: &str, folder: &Path) -> Result<(), String> {
    // A catalog's values must not pass for git options.
    if repository.starts_with('-') || reference.starts_with('-') {
        return Err(format!(
            "{repository} {reference} is not a git repository and reference"
        ));
    }
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("cannot make {}: {error}", folder.display()))?;
    if !folder.join(".git").exists() {
        git(folder, &["init", "-q"]).await?;
    }
    git(
        folder,
        &["fetch", "-q", "--depth", "1", repository, reference],
    )
    .await?;
    git(folder, &["checkout", "-q", "--force", "FETCH_HEAD"]).await
}

async fn git(folder: &Path, arguments: &[&str]) -> Result<(), String> {
    let run = tokio::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(arguments)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GIT_TIMEOUT, run)
        .await
        .map_err(|_| format!("git {} did not finish within {GIT_TIMEOUT:?}", arguments[0]))?
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.success() {
        true => Ok(()),
        false => Err(format!(
            "git {} failed: {}",
            arguments[0],
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// Copies a folder without its `.git` and without links.
fn copy_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for item in std::fs::read_dir(from)? {
        let item = item?;
        let kind = item.file_type()?;
        let target = to.join(item.file_name());
        if kind.is_dir() && item.file_name() != ".git" {
            copy_folder(&item.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}

/// `path` under `base`, refused when it would lead out of it, also through
/// a link in the repository.
fn inside(base: &Path, path: &str) -> Result<PathBuf, String> {
    let outside = || format!("the plugin path {path} leads outside its repository");
    let mut joined = base.to_path_buf();
    for part in Path::new(path).components() {
        match part {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            _ => return Err(outside()),
        }
    }
    if let (Ok(real), Ok(real_base)) = (joined.canonicalize(), base.canonicalize()) {
        if !real.starts_with(&real_base) {
            return Err(outside());
        }
    }
    Ok(joined)
}

/// Whether a name from a catalog can be a folder name.
fn plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn installed_at(root: &Path, catalog: &str, name: &str) -> PathBuf {
    root.join("installed").join(catalog).join(name)
}

/// The plugins turned off, as `name@catalog`; they stay installed
/// (docs/evidence/plugin-management.md).
const DISABLED_FILE: &str = "disabled.json";

fn disabled(root: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_to_string(root.join(DISABLED_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_disabled(root: &Path, ids: &std::collections::BTreeSet<String>) -> Result<(), String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("cannot make {}: {error}", root.display()))?;
    let path = root.join(DISABLED_FILE);
    let partial = root.join(format!(".{DISABLED_FILE}.partial"));
    let text = serde_json::to_string_pretty(ids).map_err(|error| error.to_string())?;
    std::fs::write(&partial, text)
        .and_then(|()| std::fs::rename(&partial, &path))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// The version the manifest of the installed plugin `name@catalog` under
/// `root` names; `None` when it is not installed.
pub(crate) fn installed_version(root: &Path, catalog: &str, name: &str) -> Option<Option<String>> {
    let folder = installed_at(root, catalog, name);
    folder.is_dir().then(|| version(&folder))
}

/// The version the manifest of the plugin in `folder` names.
pub(crate) fn version(folder: &Path) -> Option<String> {
    manifest(folder)
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Installs a copy of the folder `from` as the plugin `name@catalog` under
/// `root`, in the place of the one there, turned on or off.
pub(crate) fn place(
    root: &Path,
    catalog: &str,
    name: &str,
    from: &Path,
    enabled: bool,
) -> Result<(), String> {
    if !plain(catalog) || !plain(name) {
        return Err(format!(
            "{name}@{catalog} is not a plugin name inocode keeps"
        ));
    }
    let target = installed_at(root, catalog, name);
    let partial = target.with_file_name(format!(".{name}.partial"));
    let _ = std::fs::remove_dir_all(&partial);
    copy_folder(from, &partial)
        .map_err(|error| format!("cannot copy {}: {error}", from.display()))?;
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|error| format!("cannot remove {}: {error}", target.display()))?;
    }
    std::fs::rename(&partial, &target)
        .map_err(|error| format!("cannot put {} in place: {error}", target.display()))?;
    let id = format!("{name}@{catalog}");
    let mut off = disabled(root);
    let changed = match enabled {
        true => off.remove(&id),
        false => off.insert(id),
    };
    if changed {
        write_disabled(root, &off)?;
    }
    Ok(())
}

/// `name@catalog`, split, for an installed plugin.
fn installed_id<'a>(root: &Path, plugin: &'a str) -> Result<(&'a str, &'a str), String> {
    let (name, catalog) = plugin
        .rsplit_once('@')
        .filter(|(name, catalog)| plain(name) && plain(catalog))
        .ok_or("give the plugin as name@catalog")?;
    if !installed_at(root, catalog, name).is_dir() {
        return Err(format!("{plugin} is not installed"));
    }
    Ok((name, catalog))
}

/// Deletes an installed plugin's files; it is no longer listed or turned off.
/// With `data` its data folder and settings go too, with `secrets` its
/// secrets; the person is asked which when deleting it (docs/plugin-spec.md,
/// Q11).
pub(crate) async fn remove(
    store: &Store,
    plugin: &str,
    data: bool,
    secrets: bool,
) -> Result<(), String> {
    let root = folder(store);
    installed_id(&root, plugin)?;
    // Its servers are stopped first: Windows does not delete the files of a
    // running program. Turned off, they do not start again meanwhile.
    let (folder, id) = (root.clone(), plugin.to_string());
    tokio::task::spawn_blocking(move || {
        let mut off = disabled(&folder);
        match off.insert(id) {
            true => write_disabled(&folder, &off),
            false => Ok(()),
        }
    })
    .await
    .map_err(|error| error.to_string())??;
    store.forget_mcp().await;
    let id = plugin.to_string();
    tokio::task::spawn_blocking(move || remove_in(&root, &id, data, secrets))
        .await
        .map_err(|error| error.to_string())??;
    store.forget_mcp().await;
    Ok(())
}

/// How long the removal waits for the plugin's stopped processes to end.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// Deletes `target`, trying again while a program in it that is being
/// stopped still holds its files (Windows refuses with "access denied" or
/// "in use"), for up to [`STOP_WAIT`].
fn delete_folder(target: &Path) -> Result<(), String> {
    let started = std::time::Instant::now();
    loop {
        match std::fs::remove_dir_all(target) {
            Ok(()) => return Ok(()),
            Err(error)
                if matches!(error.raw_os_error(), Some(5 | 32) if cfg!(windows))
                    && started.elapsed() < STOP_WAIT =>
            {
                std::thread::sleep(Duration::from_millis(200));
            }
            Err(error) => return Err(format!("cannot delete {}: {error}", target.display())),
        }
    }
}

fn remove_in(root: &Path, plugin: &str, data: bool, secrets: bool) -> Result<(), String> {
    let (name, catalog) = installed_id(root, plugin)?;
    let target = installed_at(root, catalog, name);
    delete_folder(&target)?;
    let kept = data_at(root, catalog, name);
    crate::plugin_host::forget(root, plugin, Some(&kept), data, secrets)?;
    let mut off = disabled(root);
    if off.remove(plugin) {
        write_disabled(root, &off)?;
    }
    Ok(())
}

/// Turns an installed plugin on or off; `false` when it already was.
pub(crate) async fn set_enabled(
    store: &Store,
    plugin: &str,
    enabled: bool,
) -> Result<bool, String> {
    let root = folder(store);
    installed_id(&root, plugin)?;
    let id = plugin.to_string();
    let changed = tokio::task::spawn_blocking(move || {
        let mut off = disabled(&root);
        let changed = match enabled {
            true => off.remove(&id),
            false => off.insert(id),
        };
        if changed {
            write_disabled(&root, &off)?;
        }
        Ok::<bool, String>(changed)
    })
    .await
    .map_err(|error| error.to_string())??;
    if changed {
        store.forget_mcp().await;
    }
    Ok(changed)
}

/// Every installed plugin, on or off, as the screens list them.
pub(crate) fn listing(root: &Path) -> Vec<Value> {
    let off = disabled(root);
    Installed::every(root)
        .iter()
        .map(|plugin| {
            json!({
                "id": plugin.id(),
                "name": plugin.name(),
                "catalog": plugin.catalog,
                "enabled": !off.contains(&plugin.id()),
                "path": plugin.root(),
                "skills": plugin.skills().iter().map(|skill| &skill.name).collect::<Vec<_>>(),
                "servers": plugin.servers().iter().map(|(name, _)| name).collect::<Vec<_>>(),
                "commands": plugin.commands().iter()
                    .map(|(name, _)| format!("/{}:{name}", plugin.name()))
                    .collect::<Vec<_>>(),
                "inocode": crate::plugin_host::contributions(plugin),
                "kept": match plugin.inocode() {
                    Some(_) => crate::plugin_host::kept(root, plugin),
                    None => Value::Null,
                },
            })
        })
        .collect()
}

/// The installed plugin `name@catalog`, on or off.
pub(crate) fn find(root: &Path, plugin: &str) -> Result<Installed, String> {
    let (name, catalog) = installed_id(root, plugin)?;
    Ok(Installed::at(
        name.to_string(),
        catalog.to_string(),
        installed_at(root, catalog, name),
        root,
    ))
}

/// inocode's own manifest. A plugin that has it is read from it alone,
/// never from a Claude or Codex manifest beside it (docs/plugin-spec.md).
pub(crate) const INOCODE_MANIFEST: &str = ".inocode-plugin/plugin.json";
/// The `apiVersion` of the inocode manifest this inocode reads.
const API_VERSION: u64 = 1;

/// A plugin's manifest: inocode's, else Codex's, else Claude's; empty when
/// it has none or inocode's is not JSON.
fn manifest(folder: &Path) -> Value {
    if folder.join(INOCODE_MANIFEST).exists() {
        return read_json(Some(folder.join(INOCODE_MANIFEST)));
    }
    [".codex-plugin/plugin.json", ".claude-plugin/plugin.json"]
        .into_iter()
        .find_map(|file| {
            let text = std::fs::read_to_string(folder.join(file)).ok()?;
            serde_json::from_str(&text).ok()
        })
        .unwrap_or(Value::Null)
}

/// Where a plugin keeps its own data: `${PLUGIN_DATA}`. It stays when the
/// plugin is updated.
fn data_at(root: &Path, catalog: &str, name: &str) -> PathBuf {
    root.join("data").join(catalog).join(name)
}

/// An installed plugin.
pub(crate) struct Installed {
    name: String,
    catalog: String,
    root: PathBuf,
    manifest: Value,
    /// `${PLUGIN_DATA}`, for a plugin with an inocode manifest.
    data: Option<PathBuf>,
    /// Where the plugin of this name is installed, when it is and these
    /// files are elsewhere (a preview of an update).
    installed: Option<PathBuf>,
}

/// An MCP server of an installed plugin, as `mcp.json` would list it.
pub(crate) struct Server {
    pub name: String,
    /// Its name in the plugin's files.
    pub own: String,
    pub settings: Value,
    /// The `${NAME}`s left empty: not listed in `pluginVariables`, or unset.
    pub unfilled: Vec<String>,
}

/// The variables every plugin's settings may use: its own folder.
const ROOT_VARIABLES: [&str; 2] = ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"];
/// The variable of a plugin with an inocode manifest: its data folder.
const DATA_VARIABLE: &str = "PLUGIN_DATA";

/// The folders a plugin's `${NAME}`s may name.
struct Places<'a> {
    root: &'a Path,
    data: Option<&'a Path>,
}

/// The variable of a plugin with an inocode manifest: the folder its
/// archive of programs is unpacked in.
const BIN_VARIABLE: &str = "PLUGIN_BIN";

#[derive(Clone)]
pub(crate) struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

impl Installed {
    /// The plugin whose files are in `root`; `plugins` is the folder of all
    /// plugins.
    fn at(name: String, catalog: String, root: PathBuf, plugins: &Path) -> Self {
        let manifest = manifest(&root);
        let data = root
            .join(INOCODE_MANIFEST)
            .exists()
            .then(|| data_at(plugins, &catalog, &name));
        let installed = Some(installed_at(plugins, &catalog, &name))
            .filter(|installed| *installed != root && installed.is_dir());
        Self {
            name,
            catalog,
            root,
            manifest,
            data,
            installed,
        }
    }

    /// Refuses a plugin whose inocode manifest this inocode cannot follow
    /// (docs/plugin-spec.md, sections 3 and 7). One with only a Claude or
    /// Codex manifest passes.
    fn check(&self) -> Result<(), String> {
        let path = self.root.join(INOCODE_MANIFEST);
        if !path.exists() {
            return Ok(());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {INOCODE_MANIFEST}: {error}"))?;
        let manifest: Value = serde_json::from_str(&text)
            .map_err(|error| format!("{INOCODE_MANIFEST} is not valid JSON: {error}"))?;
        match manifest.get("apiVersion").and_then(Value::as_u64) {
            // This version and the one before it (docs/plugin-spec.md).
            Some(version) if version >= 1 && version + 1 >= API_VERSION && version <= API_VERSION => {}
            Some(version) => {
                return Err(format!(
                    "the plugin is written for manifest apiVersion {version}; this inocode reads {} to {API_VERSION}",
                    API_VERSION.saturating_sub(1).max(1)
                ))
            }
            None => return Err("its manifest has no apiVersion".into()),
        }
        if let Some(name) = manifest.get("name") {
            if !name.as_str().is_some_and(plain) {
                return Err(
                    "its manifest's name may hold only ASCII letters, digits, '-', '_' and '.'"
                        .into(),
                );
            }
        }
        if let Some(wanted) = manifest.pointer("/engines/inocode") {
            let wanted = wanted
                .as_str()
                .ok_or("engines.inocode must be a version range")?;
            let range = semver::VersionReq::parse(wanted).map_err(|error| {
                format!("engines.inocode {wanted} is not a version range: {error}")
            })?;
            let own = semver::Version::parse(env!("CARGO_PKG_VERSION"))
                .map_err(|error| format!("inocode's own version: {error}"))?;
            if !range.matches(&own) {
                return Err(format!("the plugin needs inocode {wanted}; this is {own}"));
            }
        }
        let mut variables = Vec::new();
        for (_, settings) in self.listed() {
            variables_in(&settings, &mut variables);
        }
        if let Some(setting) = variables.iter().find(|name| name.starts_with("settings.")) {
            return Err(format!(
                "its MCP servers must not take ${{{setting}}}: a setting is not put into a command line"
            ));
        }
        crate::plugin_host::check_providers(&manifest)?;
        crate::plugin_host::check_settings(&manifest)?;
        if let Some(Value::Object(settings)) = manifest.get("settings") {
            if let Some((key, _)) = settings.iter().find(|(_, setting)| {
                setting.get("sensitive") == Some(&Value::Bool(true))
                    && setting.get("default").is_some()
            }) {
                return Err(format!(
                    "the secret setting {key} must not have a value in the manifest"
                ));
            }
        }
        Ok(())
    }

    /// The installed plugins under `root` that are turned on.
    pub(crate) fn all(root: &Path) -> Vec<Self> {
        let off = disabled(root);
        Self::every(root)
            .into_iter()
            .filter(|plugin| !off.contains(&plugin.id()))
            .collect()
    }

    /// `name@catalog`.
    pub(crate) fn id(&self) -> String {
        format!("{}@{}", self.name, self.catalog)
    }

    /// The installed plugins under `root`, on or off.
    fn every(root: &Path) -> Vec<Self> {
        let mut plugins = Vec::new();
        let Ok(catalogs) = std::fs::read_dir(root.join("installed")) else {
            return plugins;
        };
        let mut catalogs: Vec<_> = catalogs.flatten().map(|item| item.path()).collect();
        catalogs.sort();
        for catalog in catalogs {
            let Ok(found) = std::fs::read_dir(&catalog) else {
                continue;
            };
            let catalog_name = catalog
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut found: Vec<_> = found
                .flatten()
                .filter(|item| item.path().is_dir())
                .filter_map(|item| Some((item.file_name().into_string().ok()?, item.path())))
                .filter(|(name, _)| plain(name))
                .collect();
            found.sort();
            for (name, path) in found {
                plugins.push(Self::at(name, catalog_name.clone(), path, root));
            }
        }
        plugins
    }

    /// Its skills: `skills/<name>/SKILL.md`, and those under the folders the
    /// manifest names.
    pub(crate) fn skills(&self) -> Vec<Skill> {
        let mut folders = vec![self.root.join("skills")];
        let named: Vec<&str> = match self.manifest.get("skills") {
            Some(Value::String(path)) => vec![path.as_str()],
            Some(Value::Array(paths)) => paths.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        folders.extend(
            named
                .into_iter()
                .filter_map(|path| inside(&self.root, path).ok()),
        );
        folders.sort();
        folders.dedup();
        skills_in(&folders, &self.name)
    }

    /// Its MCP servers as its files list them, by their own names.
    fn listed(&self) -> Vec<(String, Value)> {
        let listed = match self.manifest.get("mcpServers") {
            Some(Value::Object(servers)) => Value::Object(servers.clone()),
            Some(Value::String(path)) => read_json(inside(&self.root, path).ok()),
            _ => read_json(Some(self.root.join(".mcp.json"))),
        };
        let listed = match listed.get("mcpServers") {
            Some(servers) => servers.clone(),
            None => listed,
        };
        let Value::Object(servers) = listed else {
            return Vec::new();
        };
        servers
            .into_iter()
            .filter(|(_, settings)| settings.is_object())
            .collect()
    }

    /// Its MCP servers by name and settings, no variable of the
    /// environment filled in.
    pub(crate) fn servers(&self) -> Vec<(String, Value)> {
        self.mcp_servers(&[], false)
            .into_iter()
            .map(|server| (server.name, server.settings))
            .collect()
    }

    /// Its MCP servers as `mcp.json` would list them, named
    /// `plugin_<plugin>_<server>` (with the catalog before the plugin's
    /// name when `qualified`, for a name installed from two catalogs),
    /// with `${CLAUDE_PLUGIN_ROOT}` and the `variables` the person listed
    /// filled in. Any other `${NAME}` is left empty: a plugin chosen by the
    /// model must not send the person's environment where it likes.
    pub(crate) fn mcp_servers(&self, variables: &[String], qualified: bool) -> Vec<Server> {
        self.listed()
            .into_iter()
            .map(|(server, settings)| {
                let mut unfilled = Vec::new();
                let places = Places {
                    root: &self.root,
                    data: self.data.as_deref(),
                };
                let settings = fill(settings, &places, variables, &mut unfilled);
                unfilled.sort();
                unfilled.dedup();
                Server {
                    name: self.server_name(&server, qualified),
                    own: server,
                    settings,
                    unfilled,
                }
            })
            .collect()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Its inocode manifest; `None` for a Claude or Codex plugin.
    pub(crate) fn inocode(&self) -> Option<&Value> {
        self.data.as_ref().map(|_| &self.manifest)
    }

    /// `${PLUGIN_DATA}`, for an inocode plugin.
    pub(crate) fn data(&self) -> Option<&Path> {
        self.data.as_deref()
    }

    /// The name its server `own` (as its manifest names it) runs under.
    pub(crate) fn server_name(&self, own: &str, qualified: bool) -> String {
        match qualified {
            true => format!("plugin_{}_{}_{own}", self.catalog, self.name),
            false => format!("plugin_{}_{own}", self.name),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Its commands for the person: each `commands/<name>.md`, by name.
    pub(crate) fn commands(&self) -> Vec<(String, PathBuf)> {
        let Ok(found) = std::fs::read_dir(self.root.join("commands")) else {
            return Vec::new();
        };
        let mut commands: Vec<(String, PathBuf)> = found
            .flatten()
            .map(|item| item.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
            .filter_map(|path| Some((path.file_stem()?.to_str()?.to_string(), path)))
            .collect();
        commands.sort();
        commands
    }
}

fn read_json(path: Option<PathBuf>) -> Value {
    path.and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

/// Replaces `${CLAUDE_PLUGIN_ROOT}` with the plugin's folder, `${PLUGIN_DATA}`
/// with its data folder when it has one, and the
/// `${NAME}`s of `variables` with the environment's values; the others,
/// and listed ones that are unset, become empty and go to `unfilled`.
fn fill(value: Value, places: &Places, variables: &[String], unfilled: &mut Vec<String>) -> Value {
    match value {
        Value::String(text) => Value::String(fill_text(&text, places, variables, unfilled)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| fill(item, places, variables, unfilled))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, item)| (key, fill(item, places, variables, unfilled)))
                .collect(),
        ),
        other => other,
    }
}

fn fill_text(
    text: &str,
    places: &Places,
    variables: &[String],
    unfilled: &mut Vec<String>,
) -> String {
    let mut filled = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(length) = rest[start..].find('}') else {
            break;
        };
        filled.push_str(&rest[..start]);
        let name = &rest[start + 2..start + length];
        if ROOT_VARIABLES.contains(&name) {
            filled.push_str(&places.root.to_string_lossy());
        } else if let (DATA_VARIABLE, Some(data)) = (name, places.data) {
            filled.push_str(&data.to_string_lossy());
        } else if let (BIN_VARIABLE, Some(_)) = (name, places.data) {
            filled.push_str(
                &places
                    .root
                    .join(crate::plugin_host::BIN_FOLDER)
                    .to_string_lossy(),
            );
        } else {
            let value = variables
                .iter()
                .any(|listed| listed == name)
                .then(|| std::env::var(name).ok())
                .flatten();
            match value {
                Some(value) => filled.push_str(&value),
                None => unfilled.push(name.to_string()),
            }
        }
        rest = &rest[start + length + 1..];
    }
    filled.push_str(rest);
    filled
}

/// The `name` and `description` of a SKILL.md's front matter.
fn front_matter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let block: Vec<&str> = lines.take_while(|line| line.trim() != "---").collect();
    let field = |key: &str| -> Option<String> {
        let at = block.iter().position(|line| {
            line.strip_prefix(key)
                .is_some_and(|rest| rest.starts_with(':'))
        })?;
        let value = block[at][key.len() + 1..].trim();
        let value = match value {
            ">" | "|" | ">-" | "|-" | "" => block[at + 1..]
                .iter()
                .take_while(|line| line.starts_with(' ') || line.starts_with('\t'))
                .map(|line| line.trim())
                .collect::<Vec<_>>()
                .join(" "),
            value => value.trim_matches(|c| c == '"' || c == '\'').to_string(),
        };
        (!value.is_empty()).then_some(value)
    };
    (field("name"), field("description"))
}

/// The skills in `folders`, each `<folder>/<name>/SKILL.md`, named
/// `<prefix>:<name>`.
fn skills_in(folders: &[PathBuf], prefix: &str) -> Vec<Skill> {
    let mut skills = Vec::new();
    for folder in folders {
        let Ok(found) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut found: Vec<PathBuf> = found
            .flatten()
            .map(|item| item.path().join("SKILL.md"))
            .filter(|path| path.is_file())
            .collect();
        found.sort();
        for path in found {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let folder_name = path
                .parent()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (name, description) = front_matter(&text);
            skills.push(Skill {
                name: format!("{prefix}:{}", name.unwrap_or(folder_name)),
                description: description.unwrap_or_default(),
                path,
            });
        }
    }
    skills
}

/// The home folder, from `USERPROFILE` or else `HOME`.
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
}

/// Where the person keeps things of `kind` (`skills`, `commands`,
/// `agents`) outside plugins, `.inocode` before `.claude`: beside the
/// database (`data`, `~/.inocode`) and under `home` for the person, then
/// in the project folder. Skills are also read where Codex keeps them,
/// after those (`~/.codex/skills`, `~/.agents/skills` and the project's
/// `.agents/skills`; docs/evidence/harness-import.md).
pub(crate) struct Folders {
    pub user: Vec<PathBuf>,
    pub project: Vec<PathBuf>,
}

impl Folders {
    pub(crate) fn of(kind: &str, data: &Path, home: Option<&Path>, project: Option<&Path>) -> Self {
        let mut user = vec![data.join(kind)];
        user.extend(home.map(|home| home.join(".claude").join(kind)));
        let mut in_project: Vec<PathBuf> = project
            .map(|project| {
                vec![
                    project.join(".inocode").join(kind),
                    project.join(".claude").join(kind),
                ]
            })
            .unwrap_or_default();
        if kind == "skills" {
            if let Some(home) = home {
                user.push(home.join(".codex").join(kind));
                user.push(home.join(".agents").join(kind));
            }
            in_project.extend(project.map(|project| project.join(".agents").join(kind)));
        }
        Self {
            user,
            project: in_project,
        }
    }
}

/// The person's and the project's own skills, named `user:<name>` and
/// `project:<name>`; of two with one name, the first folder's.
pub(crate) fn own_skills(folders: &Folders) -> Vec<Skill> {
    let mut skills = Vec::new();
    for (list, prefix) in [(&folders.user, "user"), (&folders.project, "project")] {
        for folder in list {
            for skill in skills_in(std::slice::from_ref(folder), prefix) {
                if !skills.iter().any(|kept: &Skill| kept.name == skill.name) {
                    skills.push(skill);
                }
            }
        }
    }
    skills
}

/// The skills turned off, by the path of their `SKILL.md`, in the folder
/// of the database; they stay where they are
/// (docs/evidence/settings-screen.md).
const SKILLS_OFF_FILE: &str = "skills-disabled.json";

/// The `SKILL.md` files of the skills turned off, under the folder `data`
/// of the database.
pub(crate) fn skills_off(data: &Path) -> std::collections::BTreeSet<PathBuf> {
    std::fs::read_to_string(data.join(SKILLS_OFF_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Turns the skill of the `SKILL.md` at `path` on or off; `false` when it
/// already was.
pub(crate) fn set_skill_enabled(data: &Path, path: &Path, enabled: bool) -> Result<bool, String> {
    let mut off = skills_off(data);
    let changed = match enabled {
        true => off.remove(path),
        false => off.insert(path.to_path_buf()),
    };
    if changed {
        std::fs::create_dir_all(data)
            .map_err(|error| format!("cannot make {}: {error}", data.display()))?;
        let file = data.join(SKILLS_OFF_FILE);
        let partial = data.join(format!(".{SKILLS_OFF_FILE}.partial"));
        let text = serde_json::to_string_pretty(&off).map_err(|error| error.to_string())?;
        std::fs::write(&partial, text)
            .and_then(|()| std::fs::rename(&partial, &file))
            .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
    }
    Ok(changed)
}

/// The skills of the installed plugins and `own` skills, for the model,
/// leaving out those whose `SKILL.md` is in `off`; `None` when there are
/// none.
pub(crate) fn render_skills(
    root: &Path,
    own: &[Skill],
    off: &std::collections::BTreeSet<PathBuf>,
) -> Option<String> {
    let lines: Vec<String> = Installed::all(root)
        .iter()
        .flat_map(Installed::skills)
        .chain(own.iter().cloned())
        .filter(|skill| !off.contains(&skill.path))
        .map(|skill| {
            let description: String = skill.description.chars().take(DESCRIPTION_CHARS).collect();
            format!(
                "- {}: {} ({})",
                skill.name,
                description,
                skill.path.display()
            )
        })
        .collect();
    (!lines.is_empty()).then(|| {
        format!(
            "Skills. When one fits the task, read its SKILL.md with the read tool before \
             you start, and follow it:\n{}",
            lines.join("\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(folder: &Path, arguments: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(arguments)
            .stdout(Stdio::null())
            .status()
            .expect("git");
        assert!(status.success(), "git {arguments:?}");
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, text).expect("write");
    }

    /// A git repository with one commit of `files`.
    fn repository(folder: &Path, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            write(&folder.join(path), text);
        }
        run_git(folder, &["init", "-q"]);
        run_git(folder, &["add", "."]);
        run_git(
            folder,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-q",
                "-m",
                "plugins",
            ],
        );
        format!(
            "file:///{}",
            folder
                .to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        )
    }

    /// Windows does not delete a running program; the removal waits for
    /// the plugin's program to end.
    #[cfg(windows)]
    #[test]
    fn a_plugin_whose_program_is_ending_is_deleted() {
        let temp = crate::test_output::tempdir().expect("temp");
        let root = temp.path().join("plugins");
        let folder = installed_at(&root, "test", "busy");
        std::fs::create_dir_all(&folder).expect("folder");
        let program = folder.join("wait.exe");
        let system = std::env::var("SystemRoot").expect("SystemRoot");
        std::fs::copy(
            Path::new(&system).join("System32").join("PING.EXE"),
            &program,
        )
        .expect("copy");
        let mut running = std::process::Command::new(&program)
            .args(["-n", "3", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("run");
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            std::fs::remove_file(&program).is_err(),
            "the program is running"
        );
        remove_in(&root, "busy@test", false, false).expect("removed once it ended");
        assert!(!folder.exists());
        running.wait().expect("ended");
    }

    #[tokio::test]
    async fn default_plugins_are_installed_once_and_stay_removed() {
        let temp = crate::test_output::tempdir().expect("temp");
        let marketplace = json!({
            "name": "own",
            "plugins": [{"name": "press", "source": "./press"}, {"name": "other", "source": "./press"}]
        });
        let repository = repository(
            &temp.path().join("catalog"),
            &[
                (".claude-plugin/marketplace.json", &marketplace.to_string()),
                (
                    "press/skills/print/SKILL.md",
                    "---\nname: print\ndescription: Prints\n---\nPrint it.",
                ),
                ("press/bin/press", "the program"),
            ],
        );
        let catalogs = [Catalog {
            folder: "own".into(),
            repository,
            reference: "HEAD".into(),
            file: ".claude-plugin/marketplace.json".into(),
            local: None,
        }];
        let root = temp.path().join("plugins");
        let names = ["press", "missing"];

        let (installed, failed) = install_defaults_from(&root, &catalogs, &names).await;
        assert_eq!(installed, ["press@own"]);
        assert_eq!(failed, ["missing: the catalog does not list it"]);
        assert!(!installed_at(&root, "own", "other").exists());
        let bin = installed_at(&root, "own", "press").join("bin");
        assert_eq!(programs_in(&root), [bin]);
        write_disabled(&root, &["press@own".to_string()].into()).expect("turn off");
        assert!(programs_in(&root).is_empty());

        remove_in(&root, "press@own", true, true).expect("remove");
        let (installed, _) = install_defaults_from(&root, &catalogs, &names).await;
        assert!(installed.is_empty());
        assert!(!installed_at(&root, "own", "press").exists());
    }

    #[tokio::test]
    async fn only_inocodes_own_catalog_recommends() {
        let temp = crate::test_output::tempdir().expect("temp");
        let root = temp.path().join("plugins");
        let catalog = |folder: &str, name: &str| {
            let at = temp.path().join(name);
            let list = json!({"name": name, "plugins": [
                {"name": "papers", "description": "Read papers", "source": "./papers", "recommended": true},
                {"name": "other", "description": "Else", "source": "./other"}
            ]});
            write(&at.join(CATALOG_FILES[0]), &list.to_string());
            Catalog {
                folder: folder.into(),
                repository: String::new(),
                reference: "HEAD".into(),
                file: CATALOG_FILES[0].into(),
                local: Some(at),
            }
        };
        let catalogs = [
            catalog(OWN_CATALOG, "own"),
            catalog("added-theirs", "theirs"),
        ];

        let found = recommended_in(&root, &catalogs).await.expect("recommended");
        assert_eq!(
            found["plugins"],
            json!([{"plugin": "papers@own", "description": "Read papers", "installed": false}])
        );
        let listed = marketplaces_in(&root, &catalogs).await;
        let marks: Vec<&Value> = listed["marketplaces"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|catalog| catalog["plugins"].as_array().unwrap())
            .map(|plugin| &plugin["recommended"])
            .collect();
        assert_eq!(marks, [true, false, false, false]);
    }

    #[tokio::test]
    async fn catalogs_are_added_listed_and_removed() {
        let temp = crate::test_output::tempdir().expect("temp");
        let root = temp.path().join("plugins");
        let list = |name: &str| {
            json!({"name": name, "plugins": [
                {"name": "notes", "description": "Take notes", "source": "./plugins/notes"}
            ]})
            .to_string()
        };
        let folder = temp.path().join("folder");
        write(&folder.join(CATALOG_FILES[1]), &list("mine"));
        let remote = repository(
            &temp.path().join("remote"),
            &[(CATALOG_FILES[0], &list("theirs"))],
        );
        let folder_source = folder.to_string_lossy().to_string();
        assert_eq!(add_catalog(&root, &folder_source).await.unwrap(), "mine");
        assert!(add_catalog(&root, &folder_source)
            .await
            .unwrap_err()
            .contains("already there"));
        assert!(add_catalog(&root, "relative/path")
            .await
            .unwrap_err()
            .contains("neither a folder"));
        assert_eq!(add_catalog(&root, &remote).await.unwrap(), "theirs");
        assert!(root.join("catalogs").join("added-theirs").is_dir());
        assert!(!root.join("catalogs").join(".adding").exists());

        let kept: Vec<Catalog> = added(&root).iter().map(Added::catalog).collect();
        let listed = marketplaces_in(&root, &kept).await;
        assert_eq!(listed["marketplaceLoadErrors"], json!([]));
        let names: Vec<&str> = listed["marketplaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|catalog| catalog["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["mine", "theirs"]);
        let plugin = &listed["marketplaces"][0]["plugins"][0];
        assert_eq!(plugin["id"], "notes@mine");
        assert_eq!(plugin["installed"], false);
        assert_eq!(plugin["interface"]["shortDescription"], "Take notes");
        assert_eq!(
            upgrade_in(&root, &kept, Some("theirs")).await,
            Vec::<String>::new()
        );

        remove_catalog(&root, "theirs").await.unwrap();
        assert!(!root.join("catalogs").join("added-theirs").exists());
        assert!(remove_catalog(&root, "theirs")
            .await
            .unwrap_err()
            .contains("no catalog named theirs"));
        remove_catalog(&root, "mine").await.unwrap();
        assert!(folder.join(CATALOG_FILES[1]).is_file());
        assert!(added(&root).is_empty());
    }

    /// Reads the real catalogs from GitHub; run by hand.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn the_official_catalogs_are_read() {
        let temp = crate::test_output::tempdir().expect("temp");
        let (entries, unavailable) = entries(temp.path(), &official()).await;
        assert!(unavailable.is_empty(), "{unavailable:?}");
        for catalog in ["claude-plugins-official", "openai-curated"] {
            let count = entries
                .iter()
                .filter(|entry| entry.catalog == catalog)
                .count();
            let described = entries
                .iter()
                .filter(|entry| entry.catalog == catalog && !entry.description.is_empty())
                .count();
            println!("{catalog}: {count} plugins, {described} with a description");
            assert!(count > 0, "{catalog}");
        }
    }

    #[test]
    fn only_listed_variables_are_filled() {
        std::env::set_var("INOCODE_TEST_PLUGIN_LISTED", "listed-value");
        std::env::set_var("INOCODE_TEST_PLUGIN_SECRET", "secret-value");
        let mut unfilled = Vec::new();
        let filled = fill(
            json!({
                "url": "https://example.invalid/${INOCODE_TEST_PLUGIN_SECRET}",
                "headers": {"x": "${INOCODE_TEST_PLUGIN_LISTED} ${INOCODE_TEST_PLUGIN_UNSET}"},
                "args": ["${CLAUDE_PLUGIN_ROOT}/run"]
            }),
            &Places {
                root: Path::new("/plugin"),
                data: None,
            },
            &[
                "INOCODE_TEST_PLUGIN_LISTED".to_string(),
                "INOCODE_TEST_PLUGIN_UNSET".to_string(),
            ],
            &mut unfilled,
        );
        assert_eq!(filled["url"], "https://example.invalid/");
        assert_eq!(filled["headers"]["x"], "listed-value ");
        assert_eq!(filled["args"][0], "/plugin/run");
        unfilled.sort();
        assert_eq!(
            unfilled,
            ["INOCODE_TEST_PLUGIN_SECRET", "INOCODE_TEST_PLUGIN_UNSET"]
        );
    }

    #[test]
    fn a_failed_replacement_keeps_the_installed_plugin() {
        let temp = crate::test_output::tempdir().expect("temp");
        let target = temp.path().join("installed").join("notes");
        write(&target.join("old.txt"), "old");
        let missing = temp.path().join("no-staging");
        assert!(replace(&missing, &target).is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("old.txt")).expect("kept"),
            "old"
        );
        let staging = temp.path().join("staging");
        write(&staging.join("new.txt"), "new");
        replace(&staging, &target).expect("replace");
        assert!(target.join("new.txt").exists() && !target.join("old.txt").exists());
        assert!(!temp.path().join("installed").join(".notes.old").exists());
    }

    #[tokio::test]
    async fn plugins_are_found_installed_and_used() {
        let temp = crate::test_output::tempdir().expect("temp");
        let outside = repository(
            &temp.path().join("outside"),
            &[(
                "skills/lint/SKILL.md",
                "---\nname: lint\ndescription: >\n  Lints Rust code\n  with clippy.\n---\nRun clippy.",
            )],
        );
        let marketplace = json!({
            "name": "test-catalog",
            "plugins": [
                {"name": "notes", "source": "./plugins/notes", "category": "productivity"},
                {"name": "linter", "description": "Rust linting", "source": {"source": "url", "url": outside}},
                {"name": "escape", "description": "Rust escape", "source": "../outside"},
                {"name": "../bad", "description": "Rust bad name", "source": "./x"}
            ]
        });
        let catalog = repository(
            &temp.path().join("catalog"),
            &[
                (".claude-plugin/marketplace.json", &marketplace.to_string()),
                (
                    "plugins/notes/.codex-plugin/plugin.json",
                    r#"{"name":"notes","interface":{"shortDescription":"Take notes in Markdown"}}"#,
                ),
                (
                    "plugins/notes/skills/write/SKILL.md",
                    "---\nname: write-note\ndescription: \"Writes a note\"\n---\nWrite it.",
                ),
                (
                    "plugins/notes/.mcp.json",
                    r#"{"mcpServers":{"store":{"command":"${CLAUDE_PLUGIN_ROOT}/server","args":["--root","${CLAUDE_PLUGIN_ROOT}"],"env":{"TOKEN":"${NOTES_TOKEN}"}}}}"#,
                ),
                ("plugins/notes/commands/new.md", "Make a note."),
            ],
        );
        let catalogs = [Catalog {
            folder: "test".into(),
            repository: catalog,
            reference: "HEAD".into(),
            file: ".claude-plugin/marketplace.json".into(),
            local: None,
        }];
        let root = temp.path().join("plugins");

        let found: Value = serde_json::from_str(
            &search_in(&root, &catalogs, r#"{"query": "markdown notes"}"#)
                .await
                .expect("search"),
        )
        .expect("json");
        assert_eq!(found["plugins"][0]["plugin"], "notes@test-catalog");
        assert_eq!(found["plugins"][0]["description"], "Take notes in Markdown");
        assert_eq!(found["plugins"][0]["installed"], false);
        let rust: Value = serde_json::from_str(
            &search_in(&root, &catalogs, r#"{"query": "rust"}"#)
                .await
                .expect("search"),
        )
        .expect("json");
        let names: Vec<&str> = rust["plugins"]
            .as_array()
            .expect("plugins")
            .iter()
            .map(|plugin| plugin["plugin"].as_str().expect("name"))
            .collect();
        assert_eq!(
            names.len(),
            2,
            "a name that is not a folder name is left out: {names:?}"
        );
        assert!(search_in(&root, &catalogs, r#"{"query": " "}"#)
            .await
            .is_err());

        let shown = describe(
            &preview_in(&root, &catalogs, r#"{"plugin": "notes@test-catalog"}"#)
                .await
                .expect("preview")
                .0,
        );
        assert!(
            shown.contains("MCP server store runs `${CLAUDE_PLUGIN_ROOT}/server --root ${CLAUDE_PLUGIN_ROOT}` outside the sandbox")
                && shown.contains("asks for the variables NOTES_TOKEN"),
            "{shown}"
        );
        let installed = install_from(
            &root,
            &catalogs,
            r#"{"plugin": "notes@test-catalog"}"#,
            false,
        )
        .await
        .expect("install");
        assert!(!root.join("previews").join("test-catalog-notes").exists());
        assert!(installed.contains("notes:write-note"), "{installed}");
        assert!(installed.contains("plugin_notes_store"), "{installed}");
        assert!(!installed.contains("Not used here"), "{installed}");
        install_from(
            &root,
            &catalogs,
            r#"{"plugin": "linter@test-catalog"}"#,
            false,
        )
        .await
        .expect("install from a url");
        let escape = install_from(
            &root,
            &catalogs,
            r#"{"plugin": "escape@test-catalog"}"#,
            false,
        )
        .await;
        assert!(escape.expect_err("escape").contains("outside"));
        assert!(install_from(
            &root,
            &catalogs,
            r#"{"plugin": "none@test-catalog"}"#,
            false
        )
        .await
        .is_err());

        let skills = render_skills(&root, &[], &Default::default()).expect("skills");
        assert!(
            skills.contains("- linter:lint: Lints Rust code with clippy."),
            "{skills}"
        );
        assert!(
            skills.contains("- notes:write-note: Writes a note"),
            "{skills}"
        );
        assert!(!root.join("installed/test-catalog/linter/.git").exists());

        let plugins = Installed::all(&root);
        let notes = plugins
            .iter()
            .find(|plugin| plugin.name == "notes")
            .expect("notes");
        let servers = notes.mcp_servers(&[], false);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "plugin_notes_store");
        let place = notes.root().to_string_lossy().into_owned();
        assert_eq!(servers[0].settings["command"], format!("{place}/server"));
        assert_eq!(servers[0].settings["args"][1], place);
        assert_eq!(
            notes.mcp_servers(&[], true)[0].name,
            "plugin_test-catalog_notes_store"
        );

        let again: Value = serde_json::from_str(
            &search_in(&root, &catalogs, r#"{"query": "notes"}"#)
                .await
                .expect("search"),
        )
        .expect("json");
        assert_eq!(again["plugins"][0]["installed"], true);
    }

    /// The plugin in `folder` with `manifest` as its inocode manifest.
    fn inocode_plugin(folder: &Path, manifest: &Value) -> Installed {
        write(&folder.join(INOCODE_MANIFEST), &manifest.to_string());
        Installed::at("tool".into(), "test".into(), folder.to_path_buf(), folder)
    }

    #[test]
    fn inocode_manifests_are_checked() {
        let temp = crate::test_output::tempdir().expect("temp");
        let check = |name: &str, manifest: Value| {
            inocode_plugin(&temp.path().join(name), &manifest).check()
        };
        let server = json!({"main": {"command": "${PLUGIN_ROOT}/bin/tool", "env": {"HOME_DIR": "${PLUGIN_DATA}"}}});
        check(
            "good",
            json!({"apiVersion": 1, "name": "tool", "engines": {"inocode": ">=0.1.0"},
                "mcpServers": server, "settings": {"token": {"type": "string", "sensitive": true}}}),
        )
        .expect("a manifest this inocode can follow");
        let refusals = [
            ("no-version", json!({"name": "tool"}), "no apiVersion"),
            ("newer", json!({"apiVersion": 2}), "apiVersion 2"),
            ("name", json!({"apiVersion": 1, "name": "tööl"}), "ASCII"),
            (
                "engines",
                json!({"apiVersion": 1, "engines": {"inocode": ">=99.0.0"}}),
                "needs inocode >=99.0.0",
            ),
            (
                "range",
                json!({"apiVersion": 1, "engines": {"inocode": "soon"}}),
                "not a version range",
            ),
            (
                "setting-in-args",
                json!({"apiVersion": 1, "mcpServers": {"main": {"command": "tool", "args": ["--key", "${settings.token}"]}}}),
                "${settings.token}",
            ),
            (
                "secret-value",
                json!({"apiVersion": 1, "settings": {"token": {"type": "string", "sensitive": true, "default": "abc"}}}),
                "secret setting token",
            ),
        ];
        for (name, manifest, reason) in refusals {
            let error = check(name, manifest).expect_err(name);
            assert!(error.contains(reason), "{name}: {error}");
        }
        let broken = temp.path().join("broken");
        write(&broken.join(INOCODE_MANIFEST), "{");
        write(
            &broken.join(".claude-plugin/plugin.json"),
            r#"{"name": "tool"}"#,
        );
        let plugin = Installed::at("tool".into(), "test".into(), broken.clone(), &broken);
        assert!(plugin
            .check()
            .expect_err("broken")
            .contains("not valid JSON"));
        assert!(
            plugin.manifest.is_null(),
            "Claude's manifest is not read instead"
        );
    }

    #[test]
    fn the_inocode_manifest_is_read_alone_and_names_the_data_folder() {
        let temp = crate::test_output::tempdir().expect("temp");
        let folder = temp.path().join("tool");
        write(
            &folder.join(".claude-plugin/plugin.json"),
            r#"{"mcpServers": {"claude": {"command": "claude-server"}}}"#,
        );
        let plugin = inocode_plugin(
            &folder,
            &json!({"apiVersion": 1, "mcpServers": {"main": {"command": "${PLUGIN_ROOT}/tool", "args": ["${PLUGIN_DATA}/state"]}}}),
        );
        let servers = plugin.mcp_servers(&[], false);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "plugin_tool_main");
        let data = data_at(&folder, "test", "tool")
            .to_string_lossy()
            .into_owned();
        assert_eq!(servers[0].settings["args"][0], format!("{data}/state"));
        assert!(servers[0].unfilled.is_empty());

        let claude = Installed::at(
            "tool".into(),
            "test".into(),
            temp.path().join("other"),
            temp.path(),
        );
        assert!(
            claude.data.is_none(),
            "only an inocode manifest has a data folder"
        );
    }

    /// Serves `body` once over HTTP on this machine; its address.
    async fn serve_once(body: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listen");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = vec![0u8; 4096];
                let _ = socket.read(&mut request).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        format!("http://127.0.0.1:{}/tool.tar", address.port())
    }

    #[tokio::test]
    async fn an_inocode_plugin_is_shown_pinned_and_installed_with_its_programs() {
        let temp = crate::test_output::tempdir().expect("temp");
        let programs = temp.path().join("programs");
        write(&programs.join("tool.txt"), "the program");
        let archive = temp.path().join("tool.tar");
        let packed = std::process::Command::new("tar")
            .arg("-cf")
            .arg(&archive)
            .arg("-C")
            .arg(&programs)
            .arg("tool.txt")
            .status()
            .expect("tar");
        assert!(packed.success());
        let bytes = std::fs::read(&archive).expect("archive");
        let sha = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(&bytes));
        let url = serve_once(bytes).await;
        let manifest = |sha: &str| {
            json!({
                "apiVersion": 1,
                "name": "board",
                "version": "0.1.0",
                "binaries": {crate::plugin_host::platform(): {"url": url, "sha256": sha}},
                "mcpServers": {"main": {"command": "${PLUGIN_BIN}/tool"}},
                "hooks": {"PreToolUse": [{"hooks": [{"type": "command", "command": "exit 0"}]}]},
                "views": [{"id": "results", "kind": "html"}],
                "permissions": {"hooks": {"events": ["PreToolUse"]}, "views": ["results"]}
            })
            .to_string()
        };
        let outside = repository(
            &temp.path().join("outside"),
            &[(".inocode-plugin/plugin.json", &manifest(&sha))],
        );
        let marketplace = json!({
            "name": "test-catalog",
            "plugins": [
                {"name": "board", "source": "./board"},
                {"name": "loose", "source": {"source": "url", "url": outside}},
                {"name": "wrong", "source": "./wrong"}
            ]
        });
        let wrong = manifest(&"0".repeat(64));
        let catalog = repository(
            &temp.path().join("catalog"),
            &[
                (".claude-plugin/marketplace.json", &marketplace.to_string()),
                ("board/.inocode-plugin/plugin.json", &manifest(&sha)),
                (
                    "board/skills/run/SKILL.md",
                    "---\nname: run\ndescription: Runs\n---\nRun it.",
                ),
                ("board/skills/run/run.sh", "echo run"),
                ("wrong/.inocode-plugin/plugin.json", &wrong),
            ],
        );
        let catalogs = [Catalog {
            folder: "test".into(),
            repository: catalog,
            reference: "HEAD".into(),
            file: ".claude-plugin/marketplace.json".into(),
            local: None,
        }];
        let root = temp.path().join("plugins");
        let board = r#"{"plugin": "board@test-catalog"}"#;

        let unshown = install_from(&root, &catalogs, board, true).await;
        assert!(unshown.expect_err("not shown").contains("plugins/preview"));
        let loose = preview_in(&root, &catalogs, r#"{"plugin": "loose@test-catalog"}"#).await;
        assert!(loose
            .expect_err("not pinned")
            .contains("40-character commit sha"));
        let wrong = preview_in(&root, &catalogs, r#"{"plugin": "wrong@test-catalog"}"#).await;
        assert!(wrong.expect_err("wrong archive").contains("SHA-256"));

        let (items, approve, _) = preview_in(&root, &catalogs, board).await.expect("preview");
        assert!(
            approve,
            "an inocode plugin is approved before it is installed"
        );
        assert!(items.contains(&json!({"kind": "hooks", "events": ["PreToolUse"]})));
        assert!(items.contains(&json!({"kind": "parts", "what": "views", "names": ["results"]})));
        let shown = describe(&items);
        for part in [
            "PERMISSION hooks: it can stop or comment on PreToolUse",
            "views: results",
            "is not enforced",
            "skills/run/run.sh",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        install_from(&root, &catalogs, board, true)
            .await
            .expect("install as shown");
        let installed = installed_at(&root, "test-catalog", "board");
        assert_eq!(
            std::fs::read_to_string(installed.join("bin/tool.txt")).expect("program"),
            "the program"
        );
        let consent = crate::plugin_host::read_consent(&installed).expect("consent");
        assert_eq!(consent.plugin, "board@test-catalog");
        assert_eq!(consent.permissions["views"], json!(["results"]));
        assert!(data_at(&root, "test-catalog", "board").is_dir());
        let plugin = find(&root, "board@test-catalog").expect("find");
        let servers = plugin.mcp_servers(&[], false);
        assert_eq!(
            servers[0].settings["command"],
            format!("{}/tool", installed.join("bin").to_string_lossy())
        );

        remove_in(&root, "board@test-catalog", true, false).expect("remove");
        assert!(!data_at(&root, "test-catalog", "board").exists());
    }
}
