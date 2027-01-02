//! The company: members (a model copied with a role written by the
//! person), the lists of what may be called, and the two tools that let
//! the model hand a task to a member (`delegate`) or have work reviewed by
//! one (`review`). Design, decisions and sources: docs/evidence/company.md.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
use tokio::sync::{mpsc, watch};

use crate::agent_tools::{Answer, Context};
use crate::conversation::{AssistantPart, Body, Message, ToolSpec};
use crate::store::{ProjectId, SessionId, Store};
use crate::turn::{Mode, TurnUsage};
use crate::{settings, Core, ErrorInfo, Llm};

pub(crate) const DELEGATE: &str = "delegate";
pub(crate) const REVIEW: &str = "review";
pub(crate) const DEBATE: &str = "debate";
/// Turns after which a debate without agreement pauses for the lead agent
/// to judge whether it makes progress (docs/evidence/debate.md).
const DEBATE_CHECK_TURNS: usize = 4;
/// Turns after which the lead agent asks the person before a debate goes on.
const DEBATE_SAFE_TURNS: usize = 24;
/// The last line with which a debater accepts the other's design unchanged.
const AGREE: &str = "VERDICT: AGREE";
/// The last line with which a debater proposes changes.
const CHANGES: &str = "VERDICT: CHANGES";
/// The last line with which a debater says more talk will not bring
/// agreement; the debate stops when both say it in a row.
const STUCK: &str = "VERDICT: STUCK";
/// The repository's own allow list, used only in the exact content the
/// person approved.
pub(crate) const REPOSITORY_FILE: &str = ".inocode/models.json";
/// The most tokens a delegated task may use when the person sets no
/// maximum (`company.max_budget_tokens`); an engineering choice.
pub(crate) const DEFAULT_MAX_BUDGET: u64 = 1_000_000;
const ROLE_CHARS: usize = 2_000;
/// The benchmark uses the model names as a task's kind.
pub(crate) const KINDS: [&str; 5] = ["coding", "reasoning", "math", "agentic", "general"];
const DIFFICULTIES: [&str; 3] = ["easy", "medium", "hard"];
/// Words of a role that mark a strict or adversarial reviewer.
const STRICT_WORDS: [&str; 14] = [
    "strict",
    "adversarial",
    "reviewer",
    "review",
    "doubt",
    "skeptic",
    "critic",
    "厳しい",
    "厳格",
    "レビュー",
    "疑う",
    "疑い",
    "審査",
    "批判",
];

/// A member as the person wrote it in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberConfig {
    pub name: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub role: String,
}

/// The allow lists of `settings.json`: entries are member names or
/// `provider/model`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllowConfig {
    #[serde(default)]
    pub default: Vec<String>,
    /// By project folder, as the project's key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, Vec<String>>,
    /// The SHA-256 of the repository file the person approved, by project.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repository: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_budget_tokens: Option<u64>,
}

/// The sections of `settings.json` this module owns: `members`, `allow`
/// and `company`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub members: Vec<MemberConfig>,
    pub allow: AllowConfig,
    pub limits: Limits,
}

impl Config {
    pub fn from_value(file: &Value) -> Result<Self, String> {
        let section = |name: &str| file.get(name).filter(|value| !value.is_null()).cloned();
        let members: Vec<MemberConfig> = match section("members") {
            Some(value) => {
                serde_json::from_value(value).map_err(|error| format!("\"members\": {error}"))?
            }
            None => Vec::new(),
        };
        let allow = match section("allow") {
            Some(value) => {
                serde_json::from_value(value).map_err(|error| format!("\"allow\": {error}"))?
            }
            None => AllowConfig::default(),
        };
        let limits = match section("company") {
            Some(value) => {
                serde_json::from_value(value).map_err(|error| format!("\"company\": {error}"))?
            }
            None => Limits::default(),
        };
        let config = Self {
            members,
            allow,
            limits,
        };
        for (index, member) in config.members.iter().enumerate() {
            check_member(member)?;
            if config.members[..index]
                .iter()
                .any(|other| other.name == member.name)
            {
                return Err(format!(
                    "\"members\": the name {} is used twice",
                    member.name
                ));
            }
        }
        if config.limits.max_budget_tokens == Some(0) {
            return Err("\"company.max_budget_tokens\" must be above 0".into());
        }
        Ok(config)
    }

    pub async fn load(path: &Path) -> Result<Self, String> {
        Self::from_value(&settings::read(path).await?)
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn max_budget(&self) -> u64 {
        self.limits.max_budget_tokens.unwrap_or(DEFAULT_MAX_BUDGET)
    }

    fn member(&self, name: &str) -> Option<&MemberConfig> {
        self.members.iter().find(|member| member.name == name)
    }

    /// What an allow-list entry names: a member, or a provider's model.
    pub fn resolve(&self, entry: &str) -> Option<MemberConfig> {
        if let Some(member) = self.member(entry) {
            return Some(member.clone());
        }
        let (provider, model) = entry.split_once('/')?;
        (!provider.is_empty() && !model.is_empty()).then(|| MemberConfig {
            name: entry.to_string(),
            provider: provider.to_string(),
            model: model.to_string(),
            effort: None,
            role: String::new(),
        })
    }
}

/// Member names are short and safe to name in a tool call.
fn check_member(member: &MemberConfig) -> Result<(), String> {
    let name = &member.name;
    let usable = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !usable {
        return Err(format!(
            "the member name {name:?} must be 1 to 64 letters, digits, '-', '_' or '.'"
        ));
    }
    if member.provider.is_empty() || member.model.is_empty() {
        return Err(format!("the member {name} needs a provider and a model"));
    }
    if let Some(effort) = &member.effort {
        if crate::reasoning::Effort::parse(effort).is_none() {
            return Err(format!("the member {name}: unknown effort {effort:?}"));
        }
    }
    if member.role.chars().count() > ROLE_CHARS {
        return Err(format!(
            "the member {name}: the role is longer than {ROLE_CHARS} characters"
        ));
    }
    Ok(())
}

/// The repository file's state for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Repository {
    Absent,
    /// The content the person approved: its entries are used.
    Approved {
        sha256: String,
        entries: Vec<String>,
    },
    /// New or changed since the person approved it: not used until the
    /// person approves this content.
    NotApproved {
        sha256: String,
    },
    /// Approved but not a list the harness can read: not used.
    Invalid {
        sha256: String,
        error: String,
    },
}

/// The allow list in effect for a project, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Effective {
    pub entries: Vec<String>,
    /// `project` when the person's list for the folder or an approved
    /// repository file applies, else `default`.
    pub source: &'static str,
    pub repository: Repository,
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RepositoryFile {
    allow: Vec<String>,
}

/// The allow list in effect in the project `project` whose repository file
/// holds `repository` (its bytes, when it has one). A project list, from
/// the person's settings for the folder or an approved repository file,
/// replaces the default list, so a project can also narrow it.
pub fn effective(
    allow: &AllowConfig,
    project: Option<&str>,
    repository: Option<&[u8]>,
) -> Effective {
    let repository = match (project, repository) {
        (Some(project), Some(bytes)) => {
            let sha256 = sha256(bytes);
            if allow.repository.get(project) != Some(&sha256) {
                Repository::NotApproved { sha256 }
            } else {
                match serde_json::from_slice::<RepositoryFile>(bytes) {
                    Ok(file) => Repository::Approved {
                        sha256,
                        entries: file.allow,
                    },
                    Err(error) => Repository::Invalid {
                        sha256,
                        error: error.to_string(),
                    },
                }
            }
        }
        _ => Repository::Absent,
    };
    let listed = project.and_then(|project| allow.projects.get(project));
    let approved = match &repository {
        Repository::Approved { entries, .. } => Some(entries),
        _ => None,
    };
    let (source, lists): (&'static str, Vec<&Vec<String>>) = match (listed, approved) {
        (None, None) => ("default", vec![&allow.default]),
        (listed, approved) => ("project", listed.into_iter().chain(approved).collect()),
    };
    let mut entries: Vec<String> = Vec::new();
    for entry in lists.into_iter().flatten() {
        let entry = entry.trim();
        if !entry.is_empty() && !entries.iter().any(|kept| kept == entry) {
            entries.push(entry.to_string());
        }
    }
    Effective {
        entries,
        source,
        repository,
    }
}

/// What the harness knows of a member for choosing it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Profile {
    pub name: String,
    pub role: String,
    pub provider: String,
    pub model: String,
    pub vendor: String,
    /// List prices in US dollars per million tokens, input and output.
    pub price: Option<(f64, f64)>,
    /// How requests are paid for, as [`crate::llm::LlmClient::billing`] says.
    pub billing: &'static str,
    /// For DeepAI, the Theos one request costs, when the model list was read.
    pub theos_per_request: Option<String>,
    /// By use, the best rank among the metrics of the use and how many
    /// models that metric lists.
    pub ranks: Vec<(&'static str, usize, usize)>,
    /// By use, 1 for the best of the models a metric lists, 0 for the
    /// worst; the mean over the use's metrics.
    pub quality: Vec<(&'static str, f64)>,
    pub tokens_per_second: Option<f64>,
}

impl Profile {
    fn quality_for(&self, kind: &str) -> Option<f64> {
        self.quality
            .iter()
            .find(|(use_, _)| *use_ == kind)
            .map(|(_, quality)| *quality)
    }

    /// The quality for `kind`: the general one when the kind has no
    /// score, and 0.5 when nothing is known.
    fn quality(&self, kind: &str) -> f64 {
        self.quality_for(kind)
            .or_else(|| self.quality_for("general"))
            .unwrap_or(0.5)
    }

    fn strict(&self) -> bool {
        let role = self.role.to_lowercase();
        STRICT_WORDS.iter().any(|word| role.contains(word))
    }
}

/// The vendor that made a model, by its name; the provider when the name
/// says nothing.
pub(crate) fn vendor(model: &str, provider: &str) -> String {
    crate::catalog::providers_of(model)
        .first()
        .map_or_else(|| provider.to_string(), |vendor| vendor.to_string())
}

/// The best rank by use from catalog scores, with the size of its list.
pub(crate) fn ranks(scores: &[crate::catalog::Score]) -> Vec<(&'static str, usize, usize)> {
    let mut found: Vec<(&'static str, usize, usize)> = Vec::new();
    for score in scores.iter().filter(|score| score.rank > 0) {
        match found.iter_mut().find(|(use_, _, _)| *use_ == score.use_) {
            Some(kept) if score.rank < kept.1 => *kept = (score.use_, score.rank, score.of),
            Some(_) => {}
            None => found.push((score.use_, score.rank, score.of)),
        }
    }
    found
}

/// What a member costs, as the model reads it in the roster.
fn cost_text(profile: &Profile) -> String {
    let list = profile
        .price
        .map(|(input, output)| format!("${input}/${output} per 1M in/out"));
    match profile.billing {
        "theos" => match profile.theos_per_request.as_deref() {
            Some(rate) if rate.trim_start_matches(['0', '.']).is_empty() => "free".to_string(),
            Some(rate) => format!("{rate} DeepAI Theos per request"),
            None => "paid in DeepAI Theos per request, rate not read yet".to_string(),
        },
        "plan_included" => match list {
            Some(list) => format!("in the person's subscription (list price {list})"),
            None => "in the person's subscription".to_string(),
        },
        _ => list.unwrap_or_else(|| "price unknown".to_string()),
    }
}

/// The quality by use from catalog scores: `(of - rank) / (of - 1)`.
pub(crate) fn qualities(scores: &[crate::catalog::Score]) -> Vec<(&'static str, f64)> {
    let mut found: Vec<(&'static str, f64, u32)> = Vec::new();
    for score in scores {
        let quality = match score.of {
            0 | 1 => 1.0,
            of => (of - score.rank.min(of)) as f64 / (of - 1) as f64,
        };
        match found.iter_mut().find(|(use_, _, _)| *use_ == score.use_) {
            Some(kept) => {
                kept.1 += quality;
                kept.2 += 1;
            }
            None => found.push((score.use_, quality, 1)),
        }
    }
    found
        .into_iter()
        .map(|(use_, sum, count)| (use_, sum / f64::from(count)))
        .collect()
}

/// Blended list price per million tokens, three parts input to one part
/// output; the median of the known ones stands in for an unknown one.
fn costs(profiles: &[&Profile]) -> Vec<f64> {
    let blended = |profile: &Profile| {
        profile
            .price
            .map(|(input, output)| (3.0 * input + output) / 4.0)
    };
    let mut known: Vec<f64> = profiles
        .iter()
        .filter_map(|profile| blended(profile))
        .collect();
    known.sort_by(f64::total_cmp);
    let median = match known.len() {
        0 => 0.0,
        n if n % 2 == 1 => known[n / 2],
        n => (known[n / 2 - 1] + known[n / 2]) / 2.0,
    };
    profiles
        .iter()
        .map(|profile| blended(profile).unwrap_or(median))
        .collect()
}

/// The lowest quality a member must have for a task of `difficulty`.
fn threshold(difficulty: &str) -> f64 {
    match difficulty {
        "easy" => 0.0,
        "hard" => 0.75,
        _ => 0.5,
    }
}

/// The member for a task of `kind` and `difficulty` when the model named
/// none: the cheapest whose quality for the kind reaches the difficulty's
/// threshold; the best one when none does. Ties go to the better, then the
/// faster, then the first by name.
pub(crate) fn pick<'a>(
    profiles: &'a [Profile],
    kind: &str,
    difficulty: &str,
) -> Option<&'a Profile> {
    let all: Vec<&Profile> = profiles.iter().collect();
    let costs = costs(&all);
    let scored: Vec<(&Profile, f64, f64)> = all
        .iter()
        .zip(costs)
        .map(|(profile, cost)| (*profile, profile.quality(kind), cost))
        .collect();
    let speed = |profile: &Profile| profile.tokens_per_second.unwrap_or(0.0);
    let minimum = threshold(difficulty);
    let adequate: Vec<&(&Profile, f64, f64)> = scored
        .iter()
        .filter(|(_, quality, _)| *quality >= minimum)
        .collect();
    let chosen = if adequate.is_empty() {
        scored.iter().min_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then(a.2.total_cmp(&b.2))
                .then(a.0.name.cmp(&b.0.name))
        })
    } else {
        adequate.into_iter().min_by(|a, b| {
            a.2.total_cmp(&b.2)
                .then(b.1.total_cmp(&a.1))
                .then(speed(b.0).total_cmp(&speed(a.0)))
                .then(a.0.name.cmp(&b.0.name))
        })
    };
    chosen.map(|(profile, _, _)| *profile)
}

/// The reviewer of work by a model of `author_vendor`: a member of another
/// vendor whose role marks a strict reviewer first, then any member of
/// another vendor, then a strict one of the same vendor, then any; within
/// each, the best at coding, then the cheapest.
pub(crate) fn pick_reviewer<'a>(
    profiles: &'a [Profile],
    author_vendor: &str,
) -> Option<&'a Profile> {
    let all: Vec<&Profile> = profiles.iter().collect();
    let costs = costs(&all);
    all.into_iter()
        .zip(costs)
        .min_by(|(a, a_cost), (b, b_cost)| {
            let tier = |profile: &Profile| match (profile.vendor != author_vendor, profile.strict())
            {
                (true, true) => 0,
                (true, false) => 1,
                (false, true) => 2,
                (false, false) => 3,
            };
            tier(a)
                .cmp(&tier(b))
                .then(b.quality("coding").total_cmp(&a.quality("coding")))
                .then(a_cost.total_cmp(b_cost))
                .then(a.name.cmp(&b.name))
        })
        .map(|(profile, _)| profile)
}

/// A path as compared for overlap: `/` separators, `.` and `..` resolved,
/// no trailing `/`, lower case (a conservative match on any system); empty
/// for the project folder itself.
fn path_key(path: &str) -> String {
    let path = path.trim().replace('\\', "/").to_lowercase();
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Whether two named files or folders can be the same or one inside the
/// other. A full path is matched against a relative one by its end, since
/// the project folder is not known here.
fn overlap(a: &str, b: &str) -> bool {
    let full = |path: &str| {
        let path = path.trim();
        path.starts_with(['/', '\\']) || path.get(1..2) == Some(":")
    };
    let (a_full, b_full) = (full(a), full(b));
    let (a, b) = (path_key(a), path_key(b));
    if (a.is_empty() && !a_full) || (b.is_empty() && !b_full) {
        return true;
    }
    let nested = |a: &str, b: &str| {
        a.strip_prefix(b)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    if nested(&a, &b) || nested(&b, &a) {
        return true;
    }
    // Some end of the full path is where the relative one starts, or the
    // relative one lies inside it.
    let within = |whole: &str, part: &str| {
        let whole: Vec<&str> = whole.split('/').collect();
        let part: Vec<&str> = part.split('/').collect();
        (0..whole.len()).any(|start| {
            let tail = &whole[start..];
            tail.starts_with(&part) || part.starts_with(tail)
        })
    };
    match (a_full, b_full) {
        (true, false) => within(&a, &b),
        (false, true) => within(&b, &a),
        _ => false,
    }
}

/// Whether the delegate calls of one answer, each `(independent, files)`,
/// run at the same time: only when there are several, every one is marked
/// independent and names its files, and no two share a file or folder.
/// Otherwise they run one after another: merging work done in parallel on
/// the same thing ranked last in the evidence.
pub(crate) fn together(calls: &[(bool, Vec<String>)]) -> bool {
    calls.len() >= 2
        && calls
            .iter()
            .all(|(independent, files)| *independent && !files.is_empty())
        && calls.iter().enumerate().all(|(index, (_, files))| {
            calls[index + 1..].iter().all(|(_, others)| {
                files
                    .iter()
                    .all(|file| others.iter().all(|other| !overlap(file, other)))
            })
        })
}

/// The token budget of a delegated task: the one asked for, else the high
/// end of the estimate, else the person's maximum; never over the maximum.
/// A task whose estimate starts above its budget is refused.
pub(crate) fn budget(
    asked: Option<u64>,
    estimate: Option<crate::estimate::Range<u64>>,
    max: u64,
) -> Result<u64, String> {
    if let Some(asked) = asked {
        if asked > max {
            return Err(format!(
                "Not run: budget_tokens {asked} is over the person's maximum of {max} \
                 (company.max_budget_tokens)."
            ));
        }
        if asked == 0 {
            return Err("Not run: budget_tokens must be above 0.".into());
        }
    }
    let budget = asked.unwrap_or_else(|| estimate.map_or(max, |range| range.high.min(max)));
    match estimate {
        Some(range) if range.low > budget => Err(format!(
            "Not run: similar past tasks used at least {} tokens, over this task's budget of \
             {budget}. Give a larger budget_tokens (at most {max}) or a smaller task.",
            range.low
        )),
        _ => Ok(budget),
    }
}

/// A member an agent file describes (docs/evidence/claude-code-folders.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentFile {
    pub name: String,
    pub description: String,
    /// The file's body: what the member is told to do.
    pub instructions: String,
    /// The tools as the file names them; `None` for all of a member's.
    pub tools: Option<Vec<String>>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub effort: Option<String>,
}

/// The fields of an agent file's front matter, a list as `- item` lines
/// or a `,` separated value, and its body.
fn agent_front_matter(text: &str) -> (Vec<(String, Vec<String>)>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = text
        .strip_prefix("---\r\n")
        .or_else(|| text.strip_prefix("---\n"))
    else {
        return (Vec::new(), text);
    };
    let unquote = |value: &str| {
        value
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .to_string()
    };
    let mut fields: Vec<(String, Vec<String>)> = Vec::new();
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end();
        if line == "---" {
            return (fields, &rest[offset..]);
        }
        if let Some(item) = line.trim_start().strip_prefix("- ") {
            if line.starts_with([' ', '\t', '-']) {
                if let Some((_, values)) = fields.last_mut() {
                    values.push(unquote(item));
                }
            }
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = unquote(value);
            let values = match value.is_empty() {
                true => Vec::new(),
                false => vec![value],
            };
            fields.push((key.trim().to_string(), values));
        }
    }
    (Vec::new(), text)
}

impl AgentFile {
    /// The agent file `name`.md holding `text`.
    fn parse(file_name: &str, text: &str) -> Self {
        let (fields, body) = agent_front_matter(text);
        let field = |key: &str| -> Option<Vec<String>> {
            fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, values)| values.clone())
        };
        let one = |key: &str| {
            field(key)
                .map(|values| values.join(" "))
                .filter(|value| !value.is_empty())
        };
        let tools = field("tools").map(|values| {
            values
                .iter()
                .flat_map(|value| value.split(','))
                .map(str::trim)
                .filter(|tool| !tool.is_empty())
                .map(str::to_string)
                .collect()
        });
        Self {
            name: one("name").unwrap_or_else(|| file_name.to_string()),
            description: one("description").unwrap_or_default(),
            instructions: body.trim().to_string(),
            tools,
            model: one("model").filter(|model| model != "inherit"),
            provider: one("provider"),
            effort: one("effort"),
        }
    }
}

/// The agent files in `folders`, project first, of two with one name the
/// first; the names left out go to `warnings`.
pub(crate) fn agent_files(
    folders: &crate::plugins::Folders,
    warnings: &mut Vec<String>,
) -> Vec<AgentFile> {
    let mut found: Vec<AgentFile> = Vec::new();
    for folder in folders.project.iter().chain(&folders.user) {
        let Ok(items) = std::fs::read_dir(folder) else {
            continue;
        };
        let mut paths: Vec<std::path::PathBuf> = items
            .flatten()
            .map(|item| item.path())
            .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        paths.sort();
        for path in paths {
            let (Some(stem), Ok(text)) = (
                path.file_stem().and_then(|stem| stem.to_str()),
                std::fs::read_to_string(&path),
            ) else {
                continue;
            };
            let agent = AgentFile::parse(stem, &text);
            if found.iter().any(|kept| kept.name == agent.name) {
                warnings.push(format!(
                    "the agent file {} is left out: an earlier one is also named {}",
                    path.display(),
                    agent.name
                ));
                continue;
            }
            found.push(agent);
        }
    }
    found
}

/// The inocode tools an agent file's `tools` name: Claude Code's names
/// read as inocode's, the others as they are. Names no tool has go to
/// `unknown`.
pub(crate) fn agent_tools(listed: &[String], unknown: &mut Vec<String>) -> Vec<String> {
    // Built only for a name that is not a Claude Code one.
    let mut known: Option<Vec<String>> = None;
    let mut tools = Vec::new();
    for name in listed {
        let mapped: &[&str] = match name.as_str() {
            "Read" => &["read"],
            "Write" => &["write"],
            "Edit" => &["edit"],
            "MultiEdit" => &["edits"],
            "Bash" => &["shell", "job"],
            "Grep" | "Glob" => &["find"],
            "WebFetch" => &["fetch"],
            "WebSearch" => &["search"],
            _ => &[],
        };
        if !mapped.is_empty() {
            tools.extend(mapped.iter().map(|tool| tool.to_string()));
        } else if name.starts_with(crate::mcp::PREFIX)
            || known
                .get_or_insert_with(|| {
                    crate::agent_tools::specs(true)
                        .into_iter()
                        .chain(crate::agent_tools::specs(false))
                        .map(|tool| tool.name)
                        .chain([REVIEW.to_string()])
                        .collect()
                })
                .contains(name)
        {
            tools.push(name.clone());
        } else {
            unknown.push(name.clone());
        }
    }
    tools.sort();
    tools.dedup();
    tools
}

/// A member ready to work: what is known of it and its client.
#[derive(Clone)]
pub(crate) struct Member {
    pub profile: Profile,
    /// The effort the person chose for the member, if any.
    pub effort: Option<String>,
    pub llm: Arc<Llm>,
    /// What an agent file tells the member to do; empty for a member of
    /// the settings.
    pub instructions: String,
    /// The only tools the member's turns have, when an agent file names
    /// them.
    pub tools: Option<Vec<String>>,
}

/// The members a thread's turn may call, all on its allow list.
pub struct Company {
    pub(crate) members: Vec<Member>,
    pub(crate) max_budget: u64,
    /// Members left out, and a repository list waiting for approval.
    pub(crate) warnings: Vec<String>,
    /// The debates of the core's threads, kept across turns.
    pub(crate) debates: Arc<Debates>,
    /// The turn's own model, shown beside the members so the lead can weigh
    /// doing a task itself against delegating it.
    pub(crate) lead: Option<Profile>,
}

impl Company {
    fn profiles(&self) -> Vec<Profile> {
        self.members
            .iter()
            .map(|member| member.profile.clone())
            .collect()
    }

    fn named(&self, name: &str) -> Option<&Member> {
        self.members
            .iter()
            .find(|member| member.profile.name == name)
    }

    fn by_profile(&self, profile: &Profile) -> Option<&Member> {
        self.named(&profile.name)
    }

    /// The members as the model reads them in the tool's description.
    fn roster(&self) -> String {
        let mut lines: Vec<String> = self
            .members
            .iter()
            .map(|member| format!("- {}", row(&member.profile)))
            .collect();
        if let Some(lead) = &self.lead {
            lines.push(format!(
                "You (name | role | provider/model | vendor | cost | scores | speed): {}",
                row(lead)
            ));
        }
        lines.join("\n")
    }
}

/// One line of the roster: name, role, model, vendor, cost, scores, speed.
fn row(profile: &Profile) -> String {
    let price = cost_text(profile);
    let scores = if profile.quality.is_empty() {
        "no scores".to_string()
    } else {
        profile
            .quality
            .iter()
            .map(|(use_, quality)| {
                match profile.ranks.iter().find(|(ranked, _, _)| ranked == use_) {
                    Some((_, rank, of)) => {
                        format!("{use_} {quality:.2} (rank {rank} of {of})")
                    }
                    None => format!("{use_} {quality:.2}"),
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let speed = profile
        .tokens_per_second
        .map_or("speed not measured".to_string(), |speed| {
            format!("{speed:.0} tok/s measured")
        });
    let role = match profile.role.trim() {
        "" => "no role".to_string(),
        role => role.replace('\n', " "),
    };
    format!(
        "{} | {} | {}/{} | vendor {} | {price} | {scores} | {speed}",
        profile.name, role, profile.provider, profile.model, profile.vendor
    )
}

/// The `delegate` tool, naming the members.
pub(crate) fn delegate_spec(company: &Company) -> ToolSpec {
    let names: Vec<&str> = company
        .members
        .iter()
        .map(|member| member.profile.name.as_str())
        .collect();
    ToolSpec {
        name: DELEGATE.into(),
        description: format!(
            "Hand a task to a member, who works on it as an agent in this project with the same \
             tools as you (read, edit, shell, tests...), under this thread's approval mode and \
             the project's rules, in a thread of its own. It sees the person's request and the \
             task, not this conversation, so write the task completely. It cannot delegate further; it can ask for \
             review. Returns its final report, the files it edited and the tokens it used. It \
             stops when it uses up its token budget (by default the high end of the estimate \
             for the task, at most {}). Name a member whose role fits; without one the harness \
             picks the cheapest member whose benchmark score for the task's kind reaches the \
             stated difficulty. Several delegate calls in one answer run at the same time only \
             when each is marked independent and names files that no other one names; \
             otherwise one after another. Never give the same work to several members to merge \
             their results. Do small work yourself.\nMembers (name | role | provider/model | \
             vendor | cost | scores 0-1 by benchmark rank, 1 best, with the best rank | speed):\n{}",
            company.max_budget,
            company.roster()
        ),
        parameters: json!({
            "type": "object",
            "required": ["task"],
            "properties": {
                "member": {"type": "string", "enum": names},
                "task": {"type": "string", "description": "The whole task: goal, context, constraints and how to check it."},
                "files": {"type": "array", "items": {"type": "string"}, "description": "Files or folders the task is expected to change."},
                "budget_tokens": {"type": "integer", "description": "Tokens the member may use, input and output."},
                "kind": {"type": "string", "enum": KINDS, "description": "Used to pick a member when none is named."},
                "difficulty": {"type": "string", "enum": DIFFICULTIES, "description": "Used to pick a member when none is named."},
                "independent": {"type": "boolean", "description": "True when this task needs nothing from the other delegate calls of this answer."}
            }
        }),
    }
}

/// The `review` tool.
pub(crate) fn review_spec(company: &Company) -> ToolSpec {
    let names: Vec<&str> = company
        .members
        .iter()
        .map(|member| member.profile.name.as_str())
        .collect();
    ToolSpec {
        name: REVIEW.into(),
        description: "Ask a member to review work in this project: it reads the files and \
            answers with findings. Without member, the harness picks a member of another vendor \
            than the work's author (models favor their own output), preferring one whose role \
            says strict reviewer. Use it before reporting a change done when a second look is \
            worth its cost, not after every step. Weigh the findings; fix what holds."
            .into(),
        parameters: json!({
            "type": "object",
            "required": ["what"],
            "properties": {
                "member": {"type": "string", "enum": names},
                "what": {"type": "string", "description": "What to review: the change, its purpose, and the paths and lines."},
                "author": {"type": "string", "enum": names, "description": "The member that did the work, when not you."}
            }
        }),
    }
}

/// The `debate` tool.
pub(crate) fn debate_spec(company: &Company) -> ToolSpec {
    let names: Vec<&str> = company
        .members
        .iter()
        .map(|member| member.profile.name.as_str())
        .collect();
    ToolSpec {
        name: DEBATE.into(),
        description: format!(
            "Work out a design together with a member of another vendor: you and the \
            member take turns talking, each checking facts in the project and on the web, \
            pointing out what is wrong in the other's latest design and writing the whole design \
            again, until one accepts the other's design unchanged. Answers with the design they \
            agreed on. Every few turns without agreement it pauses and answers with the talk: \
            go on with resume when it makes progress, start over once with narrows and a \
            question on only the points they differ on when it goes in circles, or stop. When \
            both debaters say in a row that more talk will not bring agreement, \
            it stops and answers with both last designs and the talk: decide between them, or \
            ask the person. When a debater asks you to run or change something, the debate pauses and \
            answers with the requests: do or refuse them, then call debate with resume and \
            results to go on. Use it to settle a design before building it, not for small \
            changes. Without member, the harness picks a member of another vendor than you, \
            preferring one whose role says strict reviewer.\nMembers (name | role | \
            provider/model | vendor | cost | scores 0-1 by benchmark rank, 1 best, with the \
            best rank | speed):\n{}",
            company.roster()
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "question": {"type": "string", "description": "What to design: the goal, the constraints, and the paths it concerns. Not with resume."},
                "member": {"type": "string", "enum": names},
                "resume": {"type": "string", "description": "The id of a debate paused for requests, to go on with it."},
                "results": {"type": "string", "description": "With resume after requests: what you did of the requests, what came out, and what you refused and why."},
                "narrows": {"type": "string", "description": "The id of a debate paused to be checked, to replace it with a new debate on the question given, narrowed to the points they differ on. Once per debate."}
            }
        }),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DelegateArguments {
    #[serde(default)]
    member: Option<String>,
    task: String,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    budget_tokens: Option<u64>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    difficulty: Option<String>,
    #[serde(default)]
    independent: bool,
}

/// Whether a delegate call says it is independent, and its files, for
/// [`together`]; a call that cannot be read is not independent.
pub(crate) fn plan(arguments: &str) -> (bool, Vec<String>) {
    serde_json::from_str::<DelegateArguments>(arguments)
        .map(|arguments| (arguments.independent, arguments.files))
        .unwrap_or((false, Vec::new()))
}

/// What a delegating turn hands to its members' runs.
pub(crate) struct Lead<'a> {
    pub store: &'a Store,
    pub session: SessionId,
    pub project: Option<ProjectId>,
    pub mode: Mode,
    pub cancel: watch::Receiver<bool>,
    pub reviewer: Option<Arc<Llm>>,
    pub compactor: Option<Arc<Llm>>,
    pub explorer: Option<Arc<Llm>>,
    pub checker: Option<Arc<Llm>>,
    pub colleague: Option<Arc<Llm>>,
    pub tuning: crate::flags::Tuning,
    pub company: Arc<Company>,
    /// The person's request of the delegating turn.
    pub request: String,
    /// Where the delegating turn reports.
    pub events: mpsc::Sender<crate::turn::TurnEvent>,
}

/// What one delegated run gives back to the delegating turn.
pub(crate) struct Delegated {
    pub answer: Answer,
    pub usage: TurnUsage,
    pub warnings: Vec<String>,
}

impl Delegated {
    fn refused(text: String) -> Self {
        Self {
            answer: (text, true),
            usage: TurnUsage::default(),
            warnings: Vec::new(),
        }
    }
}

const REPORT: &str = "Work on it with your tools in this project. You cannot hand it on; \
review asks another member to check your work. End with a terse report for the lead: what you \
did, the files you changed, the checks you ran and their results, and what is left. Copy paths, \
names, numbers and error text exactly. No greetings, politeness, preamble or closing.";

/// Runs the task of a `delegate` call as a turn of a new thread, linked to
/// the delegating one, on the member's model.
/// The run is boxed as a future that can be sent between threads, since it
/// runs a turn, which may in turn delegate: the compiler cannot see through
/// that cycle.
pub(crate) fn delegate<'a, 'b: 'a>(
    lead: &'a Lead<'b>,
    call_id: &'a str,
    arguments: &'a str,
) -> Pin<Box<dyn Future<Output = Delegated> + Send + 'a>> {
    Box::pin(run_delegated(lead, call_id, arguments))
}

async fn run_delegated(lead: &Lead<'_>, call_id: &str, arguments: &str) -> Delegated {
    let arguments: DelegateArguments = match serde_json::from_str(arguments) {
        Ok(arguments) => arguments,
        Err(error) => return Delegated::refused(format!("delegate needs a task: {error}")),
    };
    if arguments.task.trim().is_empty() {
        return Delegated::refused("delegate needs a task".into());
    }
    let company = &lead.company;
    let member = match &arguments.member {
        Some(name) => match company.named(name) {
            Some(member) => member.clone(),
            None => {
                return Delegated::refused(format!(
                    "Not run: {name} is not on this project's allow list of members."
                ))
            }
        },
        None => {
            let profiles = company.profiles();
            let kind = arguments.kind.as_deref().unwrap_or("general");
            let difficulty = arguments.difficulty.as_deref().unwrap_or("medium");
            match pick(&profiles, kind, difficulty).and_then(|profile| company.by_profile(profile))
            {
                Some(member) => member.clone(),
                None => return Delegated::refused("Not run: no member is allowed here.".into()),
            }
        }
    };
    let estimate = crate::estimate::forecast(lead.store, &arguments.task, &member.profile.model)
        .await
        .ok()
        .and_then(|forecast| forecast.remaining(0, 0).tokens);
    let budget = match budget(arguments.budget_tokens, estimate, company.max_budget) {
        Ok(budget) => budget,
        Err(refusal) => return Delegated::refused(refusal),
    };
    let profile = &member.profile;
    let title: String = format!("{}: {}", profile.name, arguments.task.trim())
        .chars()
        .take(80)
        .collect();
    let child = match start(lead, &member, &title, &arguments.task).await {
        Ok(child) => child,
        Err(error) => {
            return Delegated::refused(format!(
                "Not run: the member's thread could not be made: {}",
                error.message
            ))
        }
    };
    let (_model, main) = watch::channel(member.llm.clone());
    let (_mode, mode) = watch::channel(None);
    let models = crate::turn::Models {
        main,
        reviewer: lead.reviewer.clone(),
        compactor: lead.compactor.clone(),
        explorer: lead.explorer.clone(),
        checker: lead.checker.clone(),
        colleague: lead.colleague.clone(),
        mode,
        company: Some(company.clone()),
        budget: Some(budget),
        tools: member.tools.clone(),
        title: None,
        combo: None,
        refused: Vec::new(),
        stay_after: None,
        once: false,
        tuning: lead.tuning,
        file_history: None,
    };
    let (_steer, steer) = mpsc::unbounded_channel();
    let _ = lead
        .events
        .send(crate::turn::TurnEvent::Delegated {
            call_id: call_id.to_string(),
            thread_id: child,
            member: profile.name.clone(),
        })
        .await;
    // The member's turn is shown to its thread's subscribers as any turn.
    crate::team::delegation_changed(lead.store, child, true).await;
    let activity = lead.store.activity();
    let _ = activity.send((child, crate::Activity::TurnStarted));
    let _ = activity.send((child, crate::Activity::Status(crate::ThreadStatus::Running)));
    let (events, mut shown) = mpsc::channel(64);
    let relay = {
        let activity = activity.clone();
        tokio::spawn(async move {
            let status = |status| {
                let _ = activity.send((child, crate::Activity::Status(status)));
            };
            let mut open = std::collections::HashSet::new();
            while let Some(event) = shown.recv().await {
                if let crate::turn::TurnEvent::Elicitation(question) = &event {
                    if question["id"].as_u64().is_some_and(|id| open.insert(id)) {
                        status(crate::ThreadStatus::Waiting);
                    }
                }
                if let crate::turn::TurnEvent::Answered(id) = &event {
                    if open.remove(id) && open.is_empty() {
                        status(crate::ThreadStatus::Running);
                    }
                }
                let _ = activity.send((child, crate::Activity::Event(event)));
            }
        })
    };
    let prompt = crate::turn::Prompt {
        text: task_message(&lead.request, &member, &arguments),
        ..Default::default()
    };
    let approvals = crate::turn::Approvals { mode: lead.mode };
    // The member's turn runs as a task of its own, so that it is polled from
    // the runtime rather than inside the lead's turn: nested turns (a member
    // whose call starts a review) would otherwise add up on one thread's stack.
    let store = lead.store.clone();
    let cancel = lead.cancel.clone();
    let mut run = AbortOnDrop(tokio::spawn(async move {
        crate::turn::run(
            models, &store, child, prompt, approvals, steer, cancel, events,
        )
        .await
    }));
    let outcome = match (&mut run.0).await {
        Ok(outcome) => outcome,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => panic!("the member's turn was stopped: {error}"),
    };
    let _ = relay.await;
    let _ = activity.send((
        child,
        crate::Activity::TurnEnded(crate::TurnEnd::of(&outcome)),
    ));
    let _ = activity.send((child, crate::Activity::Status(crate::ThreadStatus::Idle)));
    crate::team::delegation_changed(lead.store, child, false).await;
    let report = last_words(lead.store, child).await;
    let (ended, failed) = match &outcome.ending {
        _ if outcome.over_budget => (format!("stopped at its token budget of {budget}"), false),
        crate::turn::Ending::Completed => ("completed".to_string(), false),
        crate::turn::Ending::Length => ("ended at the output limit".to_string(), false),
        crate::turn::Ending::Interrupted => ("interrupted".to_string(), true),
        crate::turn::Ending::Failed(error) => (format!("failed: {}", error.message), true),
    };
    let usage = &outcome.usage;
    let edited = match outcome.edited.is_empty() {
        true => "none named by edit tools".to_string(),
        false => outcome.edited.join(", "),
    };
    let mut text = format!(
        "member {} ({}/{}), thread {}: {ended}\ntokens: input {} (cached {}), output {}, \
         requests {}, budget {budget}\nedited: {edited}",
        profile.name,
        profile.provider,
        profile.model,
        child.0,
        usage.input,
        usage.cached,
        usage.output,
        usage.requests,
    );
    if outcome.over_budget {
        text.push_str(
            "\nThe work may be unfinished; the report below is its last answer before the stop.",
        );
    }
    let reviews = reviews_in(lead.store, child).await;
    if !reviews.is_empty() {
        text.push_str(&format!(
            "\nreviews the member already had done (do not ask for them again):\n{}",
            reviews.join("\n---\n")
        ));
    }
    text.push_str(&format!(
        "\nreport:\n{}",
        report.unwrap_or_else(|| "(no answer)".to_string())
    ));
    let warnings = outcome
        .warnings
        .iter()
        .map(|warning| format!("delegated thread {}: {warning}", child.0))
        .collect();
    Delegated {
        answer: (text, failed),
        usage: TurnUsage {
            requests: usage.requests,
            input: usage.input,
            output: usage.output,
            cached: usage.cached,
            records: Vec::new(),
        },
        warnings,
    }
}

/// Makes the member's thread in the delegating thread's project, on the
/// member's model, linked to the delegating thread.
async fn start(
    lead: &Lead<'_>,
    member: &Member,
    title: &str,
    task: &str,
) -> Result<SessionId, ErrorInfo> {
    let child = lead.store.start_session(lead.project, title).await?;
    let profile = &member.profile;
    let mut chosen = json!({"provider": profile.provider, "model": profile.model});
    if let Some(effort) = &member.effort {
        chosen["effort"] = json!(effort);
    }
    if let Some(allowed) = crate::limit_of(lead.store, lead.session).await? {
        chosen["allowed_models"] = allowed;
    }
    lead.store
        .set_thread_settings(child, chosen.to_string())
        .await?;
    lead.store
        .record_delegation(child, lead.session, &profile.name, task)
        .await?;
    Ok(child)
}

/// The member's first message: the person's request, marked as the
/// person's words, then the lead's task, which is not.
fn task_message(request: &str, member: &Member, arguments: &DelegateArguments) -> String {
    let profile = &member.profile;
    let asked: String = request
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    let role = match profile.role.trim() {
        "" => String::new(),
        role => format!(" Your role: {role}"),
    };
    let mut text = format!(
        "Task from the lead agent for you, the member {}.{role}\n{}",
        profile.name,
        arguments.task.trim()
    );
    if !member.instructions.is_empty() {
        text.push_str(&format!(
            "\nYour instructions as this member:\n{}",
            member.instructions
        ));
    }
    if !arguments.files.is_empty() {
        text.push_str(&format!("\nFiles: {}", arguments.files.join(", ")));
    }
    text.push_str("\n\n");
    text.push_str(REPORT);
    crate::review::from_command_file(DELEGATE, &asked, &text)
}

/// The answers of the reviews `thread` asked for, oldest first, so the
/// delegating model sees that the work was already reviewed.
/// Stops the task when dropped, as when the lead's turn is dropped, so that
/// a member's turn does not outlive the call that started it.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn reviews_in(store: &Store, thread: SessionId) -> Vec<String> {
    const PAGE: usize = 200;
    let mut reviews = Vec::new();
    let mut before = None;
    loop {
        let Ok(page) = store.page(thread, before, PAGE).await else {
            break;
        };
        let Some(first) = page.first() else {
            break;
        };
        before = Some(first.seq);
        let found: Vec<String> = page
            .iter()
            .filter_map(|stored| match &stored.message.body {
                Body::ToolResult {
                    name,
                    content,
                    is_error: false,
                    ..
                } if name == REVIEW => Some(content.clone()),
                _ => None,
            })
            .collect();
        reviews.splice(0..0, found);
        if page.len() < PAGE {
            break;
        }
    }
    reviews
}

/// The text of the last answer of `thread`.
async fn last_words(store: &Store, thread: SessionId) -> Option<String> {
    let messages = store.page(thread, None, 50).await.ok()?;
    messages
        .iter()
        .rev()
        .find_map(|stored| match &stored.message.body {
            Body::Assistant { parts, .. } => {
                let text: String = parts
                    .iter()
                    .filter_map(|part| match part {
                        AssistantPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                let text = text.trim();
                (!text.is_empty()).then(|| text.to_string())
            }
            _ => None,
        })
}

const REVIEW_INSTRUCTIONS: &str = "You review another coding agent's work in a project. Read \
the files with find and read; you cannot change anything. Look for bugs, broken behavior, \
missing error handling, security problems and missing tests. Doubt claims the code does not \
back. Answer with findings only, most serious first, one per line: path:line, the problem, the \
evidence. If you find nothing wrong, answer \"No findings.\" Copy paths, names, numbers and \
error text exactly. No greetings, politeness, preamble or closing.";

const REVIEW_LAST_ROUND: &str = "Stop reading. Answer now with the findings so far, in the \
format asked for.";

const REVIEWER: crate::explore::Helper = crate::explore::Helper {
    system: REVIEW_INSTRUCTIONS,
    last_round: REVIEW_LAST_ROUND,
    name: "the reviewer",
    purpose: REVIEW,
    web: false,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewArguments {
    #[serde(default)]
    member: Option<String>,
    what: String,
    #[serde(default)]
    author: Option<String>,
}

/// Has a member review the work `arguments` describes, done by `author`
/// (the calling model unless a member is named), with `find` and `read`.
pub(crate) async fn review(
    company: &Company,
    author: &Llm,
    context: &Context<'_>,
    arguments: &str,
    usage: &mut TurnUsage,
) -> Answer {
    let arguments: ReviewArguments = match serde_json::from_str(arguments) {
        Ok(arguments) => arguments,
        Err(error) => return (format!("review needs what to review: {error}"), true),
    };
    if arguments.what.trim().is_empty() {
        return ("review needs what to review".into(), true);
    }
    let (author_name, author_vendor) = match &arguments.author {
        Some(name) => match company.named(name) {
            Some(member) => (name.clone(), member.profile.vendor.clone()),
            None => return (format!("{name} is not a member allowed here"), true),
        },
        None => (
            format!("the lead agent ({})", author.model()),
            vendor(author.model(), &author.provider_label()),
        ),
    };
    let reviewer = match &arguments.member {
        Some(name) => match company.named(name) {
            Some(member) => member.clone(),
            None => {
                return (
                    format!("Not run: {name} is not on this project's allow list of members."),
                    true,
                )
            }
        },
        None => {
            let profiles = company.profiles();
            match pick_reviewer(&profiles, &author_vendor)
                .and_then(|profile| company.by_profile(profile))
            {
                Some(member) => member.clone(),
                None => return ("Not run: no member is allowed here.".into(), true),
            }
        }
    };
    let profile = &reviewer.profile;
    let role = match profile.role.trim() {
        "" => String::new(),
        role => format!("Your role: {role}\n\n"),
    };
    let question = format!(
        "{role}Work by {author_name} to review:\n{}",
        arguments.what.trim()
    );
    match crate::explore::read_only(&reviewer.llm, context, &REVIEWER, question, usage).await {
        Ok((findings, _)) => {
            let same = match profile.vendor == author_vendor {
                true => ", the author's vendor too",
                false => "",
            };
            (
                format!(
                    "reviewer {} ({}/{}, vendor {}{same}):\n{findings}",
                    profile.name, profile.provider, profile.model, profile.vendor
                ),
                false,
            )
        }
        Err(error) => (error, true),
    }
}

const DEBATE_INSTRUCTIONS: &str = "You and a model of another vendor work out a design for a \
coding project by talking. What the other answers reaches you whole, as `#N <name> says:`; \
what the person says comes as `#N the person:` and is the person's instruction: follow it. \
Both of you can read the same project files: never say that you or the other cannot read one, \
and read a file before you talk about it. Check before you claim: read the project's files \
with find and read, and search the web and fetch pages for libraries, APIs, standards and \
versions. Say where a fact comes from (a path and line, or a URL), and say plainly when you \
could not check it. Do not accept the other's facts unchecked when the design depends on \
them. You cannot run commands or change files yourself. When the design depends on what only \
running or changing something shows (a build, a test, a command's output), ask the lead agent \
to do it: before `Design:`, write `Requests:` and each request on its own line. The debate \
then waits while the lead agent does them or refuses, and its report reaches you. Ask only \
for what the design needs. Talk to the other as a colleague: ask what is unclear, answer its \
questions, say what is wrong in its design and why (requirements it misses or breaks, \
contradictions, cases it does not handle, wrong assumptions about the code, needless parts), \
and propose. Do not repeat what is right, and do not change things only to differ. Write so \
the other reads little: lead with the point; say each point as what, what it does, and why; \
keep every reason; no greetings, thanks, honorifics, apologies, praise, filler, preamble, \
or recap or quotes of what the other said (it has read it); keep a hedge only when you are \
really unsure; keep negations, numbers, file paths, names and code exact. Write in the \
language of the question. End every answer with `Design:` and the whole design as you now \
propose it (copy the other's design unchanged when you accept it); then, as the very last \
line, exactly `VERDICT: AGREE` when you accept the other's design unchanged, \
`VERDICT: STUCK` when more talk will not bring agreement (the same points only go back and \
forth), or `VERDICT: CHANGES` when you changed it, asked for something, or wait for an \
answer. When both of you say `VERDICT: STUCK` in a row, the debate stops and the lead agent \
decides between your designs; do not say it only to end early.";

const DEBATE_LAST_ROUND: &str = "Stop reading. Answer now, in the format asked for, ending \
with the VERDICT line.";

const DEBATER: crate::explore::Helper = crate::explore::Helper {
    system: DEBATE_INSTRUCTIONS,
    last_round: DEBATE_LAST_ROUND,
    name: "a debater",
    purpose: DEBATE,
    web: true,
};

/// Characters of the lead agent's report on what it was asked, or of what
/// the person says, that join the talk.
const REPORT_CHARS: usize = 3_000;
/// Characters of the start of a line a reply of the person quotes.
const QUOTE_CHARS: usize = 60;
/// Characters of a debater's answer passed whole to the other.
const RELAY_CHARS: usize = 20_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DebateArguments {
    #[serde(default)]
    question: String,
    #[serde(default)]
    member: Option<String>,
    #[serde(default)]
    resume: Option<String>,
    #[serde(default)]
    results: String,
    #[serde(default)]
    narrows: Option<String>,
}

/// A debate waiting for the lead agent, to do what a debater asked or to
/// judge its progress: kept in memory only, for the thread that started it,
/// until it is resumed or narrowed.
struct Paused {
    /// Whether a debater asked the lead agent for something, whose report
    /// joins the talk on resume.
    asked: bool,
    /// Whether this debate already replaced one with a narrowed question.
    narrowed: bool,
    question: String,
    member: String,
    talk: Talk,
    /// Lines of the talk the lead agent has been given in earlier answers.
    shown: usize,
    histories: [Vec<crate::conversation::Message>; 2],
    seen: [usize; 2],
    designs: [String; 2],
    stuck: Option<usize>,
    design: String,
    author: usize,
    turn: usize,
}

/// The lines of a debate, numbered from `#1`: each short, for the answer to
/// the lead agent and for quotes, and whole, as passed to the debaters; and
/// which debater said it, if one did.
#[derive(Default)]
struct Talk {
    short: Vec<String>,
    whole: Vec<String>,
    by: Vec<Option<usize>>,
}

impl Talk {
    fn add(&mut self, by: Option<usize>, short: String, whole: String) {
        let number = self.short.len() + 1;
        self.short.push(format!("#{number} {short}"));
        self.whole.push(format!("#{number} {whole}"));
        self.by.push(by);
    }

    /// The whole lines from `from` on that `speaker` did not say.
    fn new_for(&self, speaker: usize, from: usize) -> String {
        self.whole
            .iter()
            .zip(&self.by)
            .skip(from)
            .filter(|(_, by)| **by != Some(speaker))
            .map(|(line, _)| line.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// What the person sent to the debate of each thread, until the next speech
/// reads it. A thread is here from the start of its debate to its end, also
/// while the debate waits for the lead agent.
type Heard = std::sync::Mutex<BTreeMap<i64, Vec<(String, Option<usize>)>>>;

/// The debates of one core's threads, in memory only: those paused for the
/// lead agent by thread and id, the number of each thread's last pause, and
/// what the person said to a debate going on.
#[derive(Default)]
pub(crate) struct Debates {
    paused: std::sync::Mutex<BTreeMap<(i64, String), Paused>>,
    pauses: std::sync::Mutex<BTreeMap<i64, u64>>,
    heard: Arc<Heard>,
}

impl Debates {
    /// Adds what the person says to the debate of `thread`, as a reply to
    /// the line of the talk numbered `reply_to` when given; `false` when no
    /// debate of that thread is going on.
    pub(crate) fn say(&self, thread: SessionId, text: String, reply_to: Option<usize>) -> bool {
        match self
            .heard
            .lock()
            .expect("debate inbox lock")
            .get_mut(&thread.0)
        {
            Some(heard) => {
                heard.push((text, reply_to));
                true
            }
            None => false,
        }
    }
}

/// Keeps the debate of a thread open to the person while it lives, unless
/// it only waits for the lead agent.
struct Listening {
    heard: Arc<Heard>,
    thread: i64,
    waits: bool,
}

impl Listening {
    fn open(heard: &Arc<Heard>, thread: SessionId) -> Self {
        heard
            .lock()
            .expect("debate inbox lock")
            .entry(thread.0)
            .or_default();
        Listening {
            heard: heard.clone(),
            thread: thread.0,
            waits: false,
        }
    }

    /// What the person said since the last call, with the line each replies to.
    fn heard(&self) -> Vec<(String, Option<usize>)> {
        self.heard
            .lock()
            .expect("debate inbox lock")
            .get_mut(&self.thread)
            .map(std::mem::take)
            .unwrap_or_default()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        if !self.waits {
            self.heard
                .lock()
                .expect("debate inbox lock")
                .remove(&self.thread);
        }
    }
}

/// A debater's answer: whether it accepts the other's design unchanged,
/// read from its last line only, and the answer without that line. An
/// answer without a verdict line does not agree.
pub(crate) fn verdict(answer: &str) -> (bool, &str) {
    let trimmed = answer.trim_end();
    let (body, last) = match trimmed.rfind('\n') {
        Some(at) => (&trimmed[..at], trimmed[at + 1..].trim()),
        None => ("", trimmed.trim()),
    };
    let last = last.trim_matches(|c: char| c == '`' || c == '*');
    if last.eq_ignore_ascii_case(AGREE) {
        (true, body.trim_end())
    } else if last.eq_ignore_ascii_case(CHANGES) || last.eq_ignore_ascii_case(STUCK) {
        (false, body.trim_end())
    } else {
        (false, trimmed)
    }
}

/// Has the calling model and a member of another vendor work out a design
/// in turns until one accepts the other's latest design unchanged, or both
/// say in a row that they are stuck. A debater's requests pause it until the
/// lead agent resumes it with what it did; so does every
/// [`DEBATE_CHECK_TURNS`] turns without agreement, for the lead agent to
/// judge its progress (docs/evidence/debate.md).
pub(crate) async fn debate(
    company: &Company,
    lead: &Llm,
    context: &Context<'_>,
    arguments: &str,
    usage: &mut TurnUsage,
) -> Answer {
    let arguments: DebateArguments = match serde_json::from_str(arguments) {
        Ok(arguments) => arguments,
        Err(error) => return (format!("debate needs a question or resume: {error}"), true),
    };
    let lead_name = format!("the lead agent ({})", lead.model());
    // A narrowing debate takes the place of a paused one, with its member.
    let replaced = match (&arguments.resume, &arguments.narrows) {
        (Some(_), Some(_)) => return ("debate takes resume or narrows, not both".into(), true),
        (None, Some(id)) => {
            let key = (context.session.0, id.clone());
            let mut paused = company.debates.paused.lock().expect("paused debates lock");
            match paused.remove(&key) {
                Some(debate) if debate.narrowed => {
                    paused.insert(key, debate);
                    return (
                        format!(
                            "Not run: {id} already narrowed a debate once. Ask the person \
                             whether to try again, and how."
                        ),
                        true,
                    );
                }
                Some(debate) => Some(debate.member),
                None => return (format!("No paused debate {id} in this thread."), true),
            }
        }
        _ => None,
    };
    let narrowed = replaced.is_some();
    let resumed = match &arguments.resume {
        Some(id) => {
            let key = (context.session.0, id.clone());
            match company
                .debates
                .paused
                .lock()
                .expect("paused debates lock")
                .remove(&key)
            {
                Some(debate) => Some(debate),
                None => return (format!("No paused debate {id} in this thread."), true),
            }
        }
        None => None,
    };
    let member_choice = match (&resumed, replaced) {
        (Some(debate), _) => Some(debate.member.clone()),
        (None, Some(member)) => Some(member),
        (None, None) => arguments.member.clone(),
    };
    let member = match &member_choice {
        Some(name) => match company.named(name) {
            Some(member) => member.clone(),
            None => {
                return (
                    format!("Not run: {name} is not on this project's allow list of members."),
                    true,
                )
            }
        },
        None => {
            let lead_vendor = vendor(lead.model(), &lead.provider_label());
            let profiles = company.profiles();
            match pick_reviewer(&profiles, &lead_vendor)
                .and_then(|profile| company.by_profile(profile))
            {
                Some(member) => member.clone(),
                None => return ("Not run: no member is allowed here.".into(), true),
            }
        }
    };
    let member_name = format!(
        "{} ({}/{})",
        member.profile.name, member.profile.provider, member.profile.model
    );
    let speakers = [
        (lead, lead_name.as_str()),
        (&member.llm, member_name.as_str()),
    ];
    // The speaker of the first turn is 1 - author: the lead, at turn 0.
    // seen: how many lines of the talk each debater has been given or said;
    // shown: how many the lead agent has been given in earlier answers.
    // designs: the last design of each debater; stuck: who said last that
    // more talk will not bring agreement, while the other has not answered.
    let (
        question,
        narrowed,
        mut talk,
        shown,
        mut histories,
        mut seen,
        mut designs,
        mut stuck_by,
        mut design,
        mut author,
        start,
    ) = match resumed {
        Some(debate) => {
            let mut talk = debate.talk;
            if debate.asked {
                let results = arguments.results.trim();
                let results: String = match results {
                    "" => "(no report)".into(),
                    results => results.chars().take(REPORT_CHARS).collect(),
                };
                let line = format!("{lead_name}, on what was asked: {results}");
                talk.add(None, line.clone(), line);
            }
            (
                debate.question,
                debate.narrowed,
                talk,
                debate.shown,
                debate.histories,
                debate.seen,
                debate.designs,
                debate.stuck,
                debate.design,
                debate.author,
                debate.turn + 1,
            )
        }
        None => {
            let question = arguments.question.trim().to_string();
            if question.is_empty() {
                return ("debate needs a question".into(), true);
            }
            (
                question,
                narrowed,
                Talk::default(),
                0,
                Default::default(),
                [0, 0],
                Default::default(),
                None,
                String::new(),
                1,
                0,
            )
        }
    };
    let speaking = |turn: usize, name: &str, line: usize| serde_json::json!({"kind": "speaker", "turn": turn, "name": name, "line": line});
    let mut listening = Listening::open(&company.debates.heard, context.session);
    let mut turn = start;
    loop {
        for (text, reply_to) in listening.heard() {
            let text: String = text.trim().chars().take(REPORT_CHARS).collect();
            let replied = reply_to
                .and_then(|at| at.checked_sub(1))
                .and_then(|at| talk.short.get(at));
            let line = match replied {
                Some(line) => format!(
                    "the person, replying to {} (\"{}\"): {text}",
                    line.split_once(' ').map_or("", |(at, _)| at),
                    quote(line)
                ),
                None => format!("the person: {text}"),
            };
            talk.add(None, line.clone(), line);
        }
        let speaker = 1 - author;
        let (llm, name) = speakers[speaker];
        let other = speakers[1 - speaker].1;
        let new = talk.new_for(speaker, seen[speaker]);
        let restart = !histories[speaker].is_empty()
            && fills_window(llm, context.session.0, &histories[speaker], &new).await;
        if restart {
            histories[speaker].clear();
        }
        let prompt = match (histories[speaker].is_empty(), turn) {
            (true, _) if restart => format!(
                "Question to design for:\n{question}\n\nYou debate with {other}. Your earlier \
                 messages were dropped to fit your input limit. The talk up to your last \
                 turn, in short:\n{}\n\nYour last design:\n{}\n\nSince your last turn:\n\n{new}",
                talk.short[..seen[speaker]].join("\n"),
                designs[speaker]
            ),
            (true, 0) => format!(
                "Question to design for:\n{question}\n\nYou debate with {other}. You speak \
                 first. Say what you want the other to know, if anything, then `Design:` and \
                 your design, then `{CHANGES}`.{}",
                match new.is_empty() {
                    true => String::new(),
                    false => format!("\n\n{new}"),
                }
            ),
            (true, _) => format!(
                "Question to design for:\n{question}\n\nYou debate with {other}. The talk so \
                 far:\n\n{new}"
            ),
            (false, _) => new,
        };
        crate::explore::show(
            context,
            &DEBATER,
            speaking(turn, name, talk.short.len() + 1),
        )
        .await;
        let answered = crate::explore::read_only_in(
            llm,
            context,
            &DEBATER,
            &mut histories[speaker],
            prompt,
            usage,
        )
        .await;
        let answer = match answered {
            Ok((answer, _)) => answer,
            Err(error) if turn == 0 => return (error, true),
            Err(error) => {
                return (
                    format!(
                        "The debate stopped at turn {turn}: {name} failed ({error}). The last \
                         design, by {}:\n{design}",
                        speakers[author].1
                    ),
                    true,
                )
            }
        };
        let (agrees, body) = verdict(&answer);
        let asked = requests(body);
        if agrees && turn > 0 && asked.is_empty() {
            return (
                format!(
                    "{name} accepted the design by {} unchanged at turn {turn}.{}\n\nAgreed \
                     design:\n{design}",
                    speakers[author].1,
                    talk_so_far(&talk.short, shown)
                ),
                false,
            );
        }
        let short = match asked.is_empty() {
            true => format!("{name}: {}", said(body)),
            false => format!(
                "{name}: {}\nand asks the lead agent:\n{}",
                said(body),
                asked.join("\n")
            ),
        };
        let whole: String = answer.trim().chars().take(RELAY_CHARS).collect();
        let says_stuck = stuck(&answer) && asked.is_empty();
        let whole = match says_stuck {
            true => format!(
                "{whole}\n({name} says more talk will not bring agreement. Answer \
                 `{STUCK}` too if you see it so, and the debate stops; otherwise show the way \
                 to agree.)"
            ),
            false => whole,
        };
        talk.add(Some(speaker), short, format!("{name} says:\n{whole}"));
        seen[speaker] = talk.short.len();
        design = design_part(body).to_string();
        designs[speaker] = design.clone();
        author = speaker;
        if says_stuck && stuck_by == Some(1 - speaker) {
            return (
                format!(
                    "No agreement: both said at turn {turn} that more talk will not bring it. \
                     Decide between the designs, or ask the person.{}\n\nThe last design by \
                     {}:\n{}\n\nThe last design by {}:\n{}",
                    talk_so_far(&talk.short, shown),
                    speakers[0].1,
                    designs[0],
                    speakers[1].1,
                    designs[1]
                ),
                false,
            );
        }
        stuck_by = match says_stuck {
            true => Some(speaker),
            false => None,
        };
        let checked = turn > 0 && turn % DEBATE_CHECK_TURNS == 0;
        if !asked.is_empty() || checked {
            let id = {
                let mut pauses = company.debates.pauses.lock().expect("debate pauses lock");
                let number = pauses.entry(context.session.0).or_insert(0);
                *number += 1;
                format!("debate-{number}")
            };
            let new_talk = talk_so_far(&talk.short, shown);
            company
                .debates
                .paused
                .lock()
                .expect("paused debates lock")
                .insert(
                    (context.session.0, id.clone()),
                    Paused {
                        asked: !asked.is_empty(),
                        narrowed,
                        question: question.clone(),
                        member: member.profile.name.clone(),
                        shown: talk.short.len(),
                        talk,
                        histories,
                        seen,
                        designs: designs.clone(),
                        stuck: stuck_by,
                        design: design.clone(),
                        author,
                        turn,
                    },
                );
            listening.waits = true;
            if !asked.is_empty() {
                return (
                    format!(
                        "The debate is paused after turn {turn}: {name} asks you to do this \
                         first:\n{}\n\nDo each request you agree with, with your own tools; \
                         the person's approval rules apply as usual. Refuse any you find wrong \
                         or needless, with the reason. Then call debate with resume \"{id}\" \
                         and results: what you did, what came out (short), and what you \
                         refused and why.{new_talk}\n\nThe latest design, by {name}:\n{design}",
                        asked.join("\n"),
                    ),
                    false,
                );
            }
            let choices = match (turn % DEBATE_SAFE_TURNS == 0, narrowed) {
                (true, _) => format!(
                    "It has gone {turn} turns: ask the person whether to go on, and call \
                     debate with resume \"{id}\" only if the person says so."
                ),
                (false, false) => format!(
                    "Read the talk and choose: when it makes progress (new facts, points \
                     settled, the designs coming closer), call debate with resume \"{id}\"; \
                     when it goes in circles on the same points, call debate with narrows \
                     \"{id}\" and a question on only the points they differ on, said \
                     concretely (once); otherwise stop and decide between the designs, or ask \
                     the person."
                ),
                (false, true) => format!(
                    "Read the talk and choose: when it makes progress (new facts, points \
                     settled, the designs coming closer), call debate with resume \"{id}\"; \
                     otherwise stop and decide between the designs, or ask the person. It \
                     was narrowed once already."
                ),
            };
            return (
                format!(
                    "The debate is paused after turn {turn} without agreement. \
                     {choices}{new_talk}\n\nThe last design by {}:\n{}\n\nThe last design by \
                     {}:\n{}",
                    speakers[0].1, designs[0], speakers[1].1, designs[1]
                ),
                false,
            );
        }
        turn += 1;
    }
}

/// Whether a debater's answer ends with the line that says more talk will
/// not bring agreement.
fn stuck(answer: &str) -> bool {
    let last = answer.trim_end().rsplit('\n').next().unwrap_or_default();
    last.trim()
        .trim_matches(|c: char| c == '`' || c == '*')
        .eq_ignore_ascii_case(STUCK)
}

/// The part of a debater's answer before `Design:`.
fn before_design(body: &str) -> &str {
    match body.find("Design:") {
        Some(at) => &body[..at],
        None => body,
    }
}

/// What a debater said to the other: before its `Requests:` and `Design:`,
/// or its start.
fn said(body: &str) -> String {
    let part = before_design(body);
    let part = match part.find("Requests:") {
        Some(at) => &part[..at],
        None => part,
    };
    match part.trim() {
        "" => "(only a design)".into(),
        part => part.chars().take(1_500).collect(),
    }
}

/// What a debater asks the lead agent to do: the lines after `Requests:`
/// and before `Design:`, without list marks; none for `none`.
fn requests(body: &str) -> Vec<String> {
    let part = before_design(body);
    let Some(at) = part.find("Requests:") else {
        return Vec::new();
    };
    part[at + "Requests:".len()..]
        .lines()
        .map(|line| line.trim().trim_start_matches(['-', '*']).trim())
        .filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case("none"))
        .map(|line| line.chars().take(500).collect())
        .collect()
}

/// The design of a debater's answer: after `Design:`, or all of it.
fn design_part(body: &str) -> &str {
    match body.find("Design:") {
        Some(at) => body[at + "Design:".len()..].trim(),
        None => body.trim(),
    }
}

/// The start of a numbered line of the talk, to show which one a reply is
/// to without repeating it: the whole line is in the talk already.
fn quote(line: &str) -> String {
    let text = line.split_once(' ').map_or(line, |(_, text)| text);
    let text = text.split_once(": ").map_or(text, |(_, said)| said);
    let mut start: String = text.chars().take(QUOTE_CHARS).collect();
    if text.chars().count() > QUOTE_CHARS {
        start.push('…');
    }
    start.replace('\n', " ")
}

/// What each speaker said since the lead agent's last answer from this
/// debate, for the answer: the lines before `shown` are in that earlier
/// answer, and repeating them at every pause would grow the lead agent's
/// context with each one.
/// Whether a debater's `history` with the `new` talk would fill most of
/// `llm`'s input window, estimated as compaction does.
async fn fills_window(llm: &Llm, thread: i64, history: &[Message], new: &str) -> bool {
    let Some(window) = llm.context_window().await else {
        return false;
    };
    let bytes =
        crate::compaction::request_bytes(Some(DEBATER.system), history, &[]) + new.len() as u64;
    let ratio = llm
        .bytes_per_token(thread)
        .unwrap_or(crate::compaction::FALLBACK_BYTES_PER_TOKEN);
    crate::compaction::due(crate::compaction::tokens(bytes, ratio), window)
}

fn talk_so_far(talk: &[String], shown: usize) -> String {
    match shown {
        0 => format!("\n\nThe talk:\n{}", talk.join("\n")),
        _ => format!(
            "\n\nThe talk since the last pause (#1 to #{shown} are in the earlier answers of \
             this debate):\n{}",
            talk[shown..].join("\n")
        ),
    }
}

/// The repository file of the project folder `project`, when it has one.
async fn repository_bytes(project: &str) -> Option<Vec<u8>> {
    tokio::fs::read(Path::new(project).join(REPOSITORY_FILE))
        .await
        .ok()
}

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn text_param<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    params[name]
        .as_str()
        .ok_or_else(|| invalid(format!("\"{name}\" must be a string")))
}

fn entries_param(value: &Value, name: &str) -> Result<Vec<String>, ErrorInfo> {
    serde_json::from_value(value.clone()).map_err(|_| {
        invalid(format!(
            "\"{name}\" must be a list of member names or provider/model"
        ))
    })
}

impl Core {
    /// The `members`, `allow` and `company` sections.
    async fn company_config(&self) -> Result<Config, ErrorInfo> {
        Config::load(&self.settings_path()?)
            .await
            .map_err(|error| ErrorInfo::new("settings_invalid", error))
    }

    /// The members a turn in the project `project` may call, with their
    /// clients: the allowed members of the settings, then the agent files'
    /// members. An agent file without a provider or a model takes the
    /// turn's, `lead` as chosen and `main` its model. `None` when there is
    /// none.
    pub(crate) async fn company(
        &self,
        settings: &settings::Settings,
        project: Option<&str>,
        lead: &crate::Choice,
        main: &str,
    ) -> Result<Option<Arc<Company>>, ErrorInfo> {
        let Some(store) = &self.store else {
            return Ok(None);
        };
        let config = self.company_config().await?;
        let repository = match project {
            Some(project) => repository_bytes(project).await,
            None => None,
        };
        let effective = effective(&config.allow, project, repository.as_deref());
        let mut warnings = Vec::new();
        match &effective.repository {
            Repository::NotApproved { .. } => warnings.push(format!(
                "the repository's {REPOSITORY_FILE} is new or changed and not approved, so it \
                 is not used; approve its content with /allow approve"
            )),
            Repository::Invalid { error, .. } => warnings.push(format!(
                "the repository's {REPOSITORY_FILE} is not used: {error}"
            )),
            _ => {}
        }
        let folder = store.files_folder().join("catalog");
        // Read when the first member needs them: most turns have none.
        let prices = std::sync::OnceLock::new();
        let prices = || prices.get_or_init(|| crate::catalog::kept(&folder, "models-dev"));
        let boards = std::sync::OnceLock::new();
        let boards = || boards.get_or_init(|| crate::catalog::kept_boards(&folder));
        let price_of = |llm: &Llm, model: &str| match llm.billing() {
            "theos" => None,
            _ => prices()
                .as_ref()
                .and_then(|prices| crate::catalog::price(prices, model))
                .map(|price| (price.input, price.output)),
        };
        let mut members = Vec::new();
        for entry in &effective.entries {
            let Some(chosen) = config.resolve(entry) else {
                warnings.push(format!(
                    "the allowed {entry} is no member and no provider/model"
                ));
                continue;
            };
            let choice = crate::Choice {
                provider: Some(chosen.provider.clone()),
                model: Some(chosen.model.clone()),
                effort: chosen.effort.clone(),
                summary: None,
                allowed_models: lead.allowed_models.clone(),
                ..Default::default()
            };
            let llm = match self.client(settings, &choice) {
                Ok(llm) => llm,
                Err(error) if error.code == crate::NOT_ALLOWED => continue,
                Err(error) => {
                    warnings.push(format!(
                        "the member {} is left out: {}",
                        chosen.name, error.message
                    ));
                    continue;
                }
            };
            let price = price_of(&llm, &chosen.model);
            let speed = store.model_speed(&chosen.model).await.unwrap_or_default();
            let theos_per_request = llm.theos_rate(&chosen.model).await;
            let scores = crate::catalog::scores(boards(), &chosen.model);
            members.push(Member {
                profile: Profile {
                    vendor: vendor(&chosen.model, &chosen.provider),
                    quality: qualities(&scores),
                    ranks: ranks(&scores),
                    billing: llm.billing(),
                    theos_per_request,
                    name: chosen.name,
                    role: chosen.role,
                    provider: chosen.provider,
                    model: chosen.model,
                    price,
                    tokens_per_second: speed.tokens_per_second,
                },
                effort: chosen.effort,
                llm,
                instructions: String::new(),
                tools: None,
            });
        }
        let folders = crate::plugins::Folders::of(
            "agents",
            &crate::plugins::data_folder(store),
            crate::plugins::home().as_deref(),
            project.map(Path::new),
        );
        for agent in agent_files(&folders, &mut warnings) {
            if members
                .iter()
                .any(|member| member.profile.name == agent.name)
            {
                warnings.push(format!(
                    "the agent file {} is left out: a member of the settings has its name",
                    agent.name
                ));
                continue;
            }
            let provider = agent.provider.clone().or_else(|| lead.provider.clone());
            let model = match (&agent.model, &agent.provider) {
                (Some(model), _) => Some(model.clone()),
                (None, None) => Some(main.to_string()),
                // Another provider's own default model.
                (None, Some(_)) => None,
            };
            let choice = crate::Choice {
                provider: provider.clone(),
                model,
                effort: agent.effort.clone(),
                summary: None,
                allowed_models: lead.allowed_models.clone(),
                ..Default::default()
            };
            let llm = match self.client(settings, &choice) {
                Ok(llm) => llm,
                Err(error) if error.code == crate::NOT_ALLOWED => continue,
                Err(error) => {
                    warnings.push(format!(
                        "the agent file {} is left out: {}",
                        agent.name, error.message
                    ));
                    continue;
                }
            };
            let config = MemberConfig {
                name: agent.name.clone(),
                provider: provider.unwrap_or_else(|| "default".to_string()),
                model: llm.model().to_string(),
                effort: agent.effort.clone(),
                role: agent.description.clone(),
            };
            if let Err(error) = check_member(&config) {
                warnings.push(format!(
                    "the agent file {} is left out: {error}",
                    agent.name
                ));
                continue;
            }
            let tools = agent.tools.as_ref().map(|listed| {
                let mut unknown = Vec::new();
                let tools = agent_tools(listed, &mut unknown);
                if !unknown.is_empty() {
                    warnings.push(format!(
                        "the agent file {} names tools inocode does not have: {}",
                        agent.name,
                        unknown.join(", ")
                    ));
                }
                tools
            });
            let price = price_of(&llm, &config.model);
            let speed = store.model_speed(&config.model).await.unwrap_or_default();
            let theos_per_request = llm.theos_rate(&config.model).await;
            let scores = crate::catalog::scores(boards(), &config.model);
            members.push(Member {
                profile: Profile {
                    vendor: vendor(&config.model, &config.provider),
                    quality: qualities(&scores),
                    ranks: ranks(&scores),
                    billing: llm.billing(),
                    theos_per_request,
                    name: config.name,
                    role: config.role,
                    provider: config.provider,
                    model: config.model,
                    price,
                    tokens_per_second: speed.tokens_per_second,
                },
                effort: config.effort,
                llm,
                instructions: agent.instructions,
                tools,
            });
        }
        if members.is_empty() && warnings.is_empty() {
            return Ok(None);
        }
        let lead = match self.client(settings, lead) {
            Ok(llm) => {
                let model = lead.model.clone().unwrap_or_else(|| main.to_string());
                let provider = lead.provider.clone().unwrap_or_default();
                let scores = crate::catalog::scores(boards(), &model);
                let price = price_of(&llm, &model);
                Some(Profile {
                    name: "you".into(),
                    role: "the lead of this turn".into(),
                    vendor: vendor(&model, &provider),
                    quality: qualities(&scores),
                    ranks: ranks(&scores),
                    billing: llm.billing(),
                    theos_per_request: llm.theos_rate(&model).await,
                    tokens_per_second: store
                        .model_speed(&model)
                        .await
                        .unwrap_or_default()
                        .tokens_per_second,
                    provider,
                    model,
                    price,
                })
            }
            Err(_) => None,
        };
        Ok(Some(Arc::new(Company {
            members,
            max_budget: config.max_budget(),
            warnings,
            debates: self.debates.clone(),
            lead,
        })))
    }

    /// The members, for `members/list`.
    pub async fn members(&self) -> Result<Value, ErrorInfo> {
        self.store()?;
        let config = self.company_config().await?;
        Ok(json!({ "members": config.members, "max_budget_tokens": config.max_budget() }))
    }

    /// Adds the member `{name, provider, model, effort?, role?}`.
    pub async fn add_member(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let member: MemberConfig =
            serde_json::from_value(params.clone()).map_err(|error| invalid(error.to_string()))?;
        self.check_provider(&member.provider).await?;
        let path = self.writable_settings().await?;
        settings::update(&path, |file| {
            let mut config = Config::from_value(&Value::Object(file.clone()))?;
            if config.member(&member.name).is_some() {
                return Err(format!("a member named {} already exists", member.name));
            }
            config.members.push(member.clone());
            write_members(file, &config)
        })
        .await
        .map_err(invalid)?;
        Ok(json!({ "member": member }))
    }

    /// Changes the fields `params` names of the member `name`; `effort`
    /// `null` returns it to the provider's default.
    pub async fn update_member(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let name = text_param(params, "name")?.to_string();
        let fields = params
            .as_object()
            .ok_or_else(|| invalid("the change is not an object"))?;
        if let Some(Value::String(provider)) = fields.get("provider") {
            self.check_provider(provider).await?;
        }
        let path = self.writable_settings().await?;
        let changed = settings::update(&path, |file| {
            let mut config = Config::from_value(&Value::Object(file.clone()))?;
            let index = config
                .members
                .iter()
                .position(|member| member.name == name)
                .ok_or_else(|| format!("no member is named {name}"))?;
            let mut value =
                serde_json::to_value(&config.members[index]).map_err(|e| e.to_string())?;
            for (field, new) in fields {
                if field == "name" {
                    continue;
                }
                if new.is_null() {
                    value.as_object_mut().expect("an object").remove(field);
                } else {
                    value[field] = new.clone();
                }
            }
            let member: MemberConfig =
                serde_json::from_value(value).map_err(|error| error.to_string())?;
            config.members[index] = member.clone();
            write_members(file, &config)?;
            Ok(member)
        })
        .await
        .map_err(invalid)?;
        Ok(json!({ "member": changed }))
    }

    /// Removes the member `name`; allow lists that name it no longer find it.
    pub async fn remove_member(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let name = text_param(params, "name")?.to_string();
        let path = self.writable_settings().await?;
        settings::update(&path, |file| {
            let mut config = Config::from_value(&Value::Object(file.clone()))?;
            let before = config.members.len();
            config.members.retain(|member| member.name != name);
            if config.members.len() == before {
                return Err(format!("no member is named {name}"));
            }
            write_members(file, &config)
        })
        .await
        .map_err(invalid)?;
        Ok(json!({ "removed": name }))
    }

    async fn check_provider(&self, provider: &str) -> Result<(), ErrorInfo> {
        match self.settings().await?.provider(provider) {
            Some(_) => Ok(()),
            None => Err(invalid(format!("unknown provider {provider}"))),
        }
    }

    /// The allow lists, and for `project` (a project folder) its lists, the
    /// repository file's state and the list in effect.
    pub async fn allow(&self, params: &Value) -> Result<Value, ErrorInfo> {
        self.store()?;
        let config = self.company_config().await?;
        let project = params.get("project").and_then(Value::as_str);
        let repository = match project {
            Some(project) => repository_bytes(project).await,
            None => None,
        };
        let effective = effective(&config.allow, project, repository.as_deref());
        let unknown: Vec<&String> = effective
            .entries
            .iter()
            .filter(|entry| config.resolve(entry).is_none())
            .collect();
        let mut result = json!({
            "default": config.allow.default,
            "effective": effective.entries,
            "source": effective.source,
            "unknown": unknown,
        });
        if let Some(project) = project {
            let content = repository
                .as_deref()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned());
            result["project"] = json!({
                "key": project,
                "list": config.allow.projects.get(project),
                "repository": {
                    "path": Path::new(project).join(REPOSITORY_FILE),
                    "status": effective.repository,
                    "content": content,
                },
            });
        }
        Ok(result)
    }

    /// Sets the default list (`{default: [...]}`) and/or a project's list
    /// (`{project, list: [...] | null}`; `null` removes it).
    pub async fn set_allow(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let default = match params.get("default") {
            Some(value) => Some(entries_param(value, "default")?),
            None => None,
        };
        let project = match params.get("project") {
            Some(_) => {
                let key = text_param(params, "project")?.to_string();
                let list = match params.get("list") {
                    Some(Value::Null) => None,
                    Some(value) => Some(entries_param(value, "list")?),
                    None => {
                        return Err(invalid("give the project's \"list\", or null to remove it"))
                    }
                };
                Some((key, list))
            }
            None => None,
        };
        if default.is_none() && project.is_none() {
            return Err(invalid("give \"default\", or \"project\" and \"list\""));
        }
        let path = self.writable_settings().await?;
        settings::update(&path, |file| {
            let mut config = Config::from_value(&Value::Object(file.clone()))?;
            if let Some(default) = &default {
                config.allow.default = default.clone();
            }
            if let Some((key, list)) = &project {
                match list {
                    Some(list) => {
                        config.allow.projects.insert(key.clone(), list.clone());
                    }
                    None => {
                        config.allow.projects.remove(key);
                    }
                }
            }
            write_allow(file, &config)
        })
        .await
        .map_err(invalid)?;
        let mut shown = json!({});
        if let Some((key, _)) = project {
            shown["project"] = json!(key);
        }
        self.allow(&shown).await
    }

    /// Approves the repository file of `project` as it is now: its SHA-256
    /// is kept, and the file is used while its content stays the same.
    /// `sha256`, when given, must be the content's, so that what is
    /// approved is what the person saw.
    pub async fn approve_repository(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let project = text_param(params, "project")?.to_string();
        let bytes = repository_bytes(&project)
            .await
            .ok_or_else(|| invalid(format!("{} has no {REPOSITORY_FILE}", project)))?;
        let sha256 = sha256(&bytes);
        if let Some(seen) = params.get("sha256").and_then(Value::as_str) {
            if seen != sha256 {
                return Err(ErrorInfo::new(
                    "changed",
                    "the file changed since it was shown; read it again before approving",
                ));
            }
        }
        if let Err(error) = serde_json::from_slice::<RepositoryFile>(&bytes) {
            return Err(invalid(format!(
                "{REPOSITORY_FILE} must be {{\"allow\": [names]}}: {error}"
            )));
        }
        let path = self.writable_settings().await?;
        let approved = sha256.clone();
        settings::update(&path, |file| {
            let mut config = Config::from_value(&Value::Object(file.clone()))?;
            config.allow.repository.insert(project.clone(), approved);
            write_allow(file, &config)
        })
        .await
        .map_err(invalid)?;
        self.allow(&json!({ "project": project })).await
    }

    /// `/members` in `thread`.
    pub(crate) async fn members_command(
        &self,
        thread: SessionId,
        sub: Option<&str>,
        values: &[String],
    ) -> Result<Value, ErrorInfo> {
        let value = |index: usize| values.get(index).map(String::as_str);
        match sub {
            Some("add") => {
                let model = value(1).unwrap_or_default();
                let (provider, model) = match model.split_once('/') {
                    Some((provider, model)) => (provider.to_string(), model.to_string()),
                    None => (self.thread_provider(thread).await?, model.to_string()),
                };
                self.add_member(&json!({
                    "name": value(0), "provider": provider, "model": model,
                    "role": value(2).unwrap_or_default(),
                }))
                .await
            }
            Some("set") => {
                let field = value(1).unwrap_or_default();
                let new = match (field, value(2).unwrap_or_default()) {
                    ("effort", "default") => Value::Null,
                    (_, text) => json!(text),
                };
                let mut patch = json!({ "name": value(0) });
                patch[field] = new;
                self.update_member(&patch).await
            }
            Some("remove") => self.remove_member(&json!({ "name": value(0) })).await,
            _ => {
                let store = self.store()?;
                let project = store.session_project(thread).await?.map(|(_, key)| key);
                let mut shown = self.members().await?;
                shown["allowed"] =
                    self.allow(&json!({ "project": project })).await?["effective"].clone();
                let delegated: Vec<Value> = store
                    .delegations(thread)
                    .await?
                    .into_iter()
                    .map(|(child, member, task, created)| {
                        json!({"thread_id": child.0, "member": member, "task": task, "created": created})
                    })
                    .collect();
                shown["delegated"] = json!(delegated);
                Ok(shown)
            }
        }
    }

    /// `/allow` in `thread`.
    pub(crate) async fn allow_command(
        &self,
        thread: SessionId,
        sub: Option<&str>,
        values: &[String],
    ) -> Result<Value, ErrorInfo> {
        let text = values.first().map(String::as_str).unwrap_or_default();
        let entries: Vec<&str> = text
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|entry| !entry.is_empty())
            .collect();
        let project = self
            .store()?
            .session_project(thread)
            .await?
            .map(|(_, key)| key);
        let needs_project = || {
            project.clone().ok_or_else(|| {
                ErrorInfo::new(
                    "no_project",
                    "this thread has no project folder; start it with a project",
                )
            })
        };
        match sub {
            Some("default") => {
                let entries: Vec<&str> = match entries.as_slice() {
                    ["none"] => Vec::new(),
                    _ => entries,
                };
                self.set_allow(&json!({ "default": entries })).await?;
                self.allow(&json!({ "project": project })).await
            }
            Some("project") => {
                let list = match entries.as_slice() {
                    ["default"] => Value::Null,
                    _ => json!(entries),
                };
                self.set_allow(&json!({ "project": needs_project()?, "list": list }))
                    .await
            }
            Some("approve") => {
                self.approve_repository(&json!({ "project": needs_project()? }))
                    .await
            }
            _ => self.allow(&json!({ "project": project })).await,
        }
    }
}

fn write_members(file: &mut serde_json::Map<String, Value>, config: &Config) -> Result<(), String> {
    let members = serde_json::to_value(&config.members).map_err(|error| error.to_string())?;
    file.insert("members".into(), members);
    Config::from_value(&Value::Object(file.clone())).map(drop)
}

fn write_allow(file: &mut serde_json::Map<String, Value>, config: &Config) -> Result<(), String> {
    let allow = serde_json::to_value(&config.allow).map_err(|error| error.to_string())?;
    file.insert("allow".into(), allow);
    Config::from_value(&Value::Object(file.clone())).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimate::Range;

    #[test]
    fn a_debater_agrees_only_with_the_verdict_line_last() {
        let asking = "line 1 looks wrong.\nRequests:\n- run `g++ test.cpp`\n- none\nDesign:\nx";
        assert_eq!(said(asking), "line 1 looks wrong.");
        assert_eq!(requests(asking), vec!["run `g++ test.cpp`".to_string()]);
        assert!(requests("Design:\nRequests: in the design is not a request").is_empty());
        let answer = "Design:\n1. Store the token.\n2. Check it.\nVERDICT: AGREE\n";
        let (agrees, body) = verdict(answer);
        assert!(agrees);
        assert_eq!(design_part(body), "1. Store the token.\n2. Check it.");
        assert_eq!(said(body), "(only a design)");
        let (agrees, body) =
            verdict("misses expiry. why no expiry?\nDesign:\nadd expiry\n**VERDICT: CHANGES**");
        assert!(!agrees);
        assert_eq!(design_part(body), "add expiry");
        assert_eq!(said(body), "misses expiry. why no expiry?");
        // A verdict anywhere but the last line, or none, is not agreement.
        assert!(!verdict("VERDICT: AGREE\nDesign: x").0);
        let answer = "same points again.\nDesign:\nkeep A\n`VERDICT: STUCK`";
        assert!(stuck(answer) && !verdict(answer).0);
        assert_eq!(design_part(verdict(answer).1), "keep A");
        assert!(!stuck("VERDICT: STUCK\nDesign: x\nVERDICT: CHANGES"));
        assert!(!verdict("Design: x").0);
        // The person reaches a debate only while it is going on.
        let thread = SessionId(-77);
        let debates = Debates::default();
        assert!(!debates.say(thread, "early".into(), None));
        let listening = Listening::open(&debates.heard, thread);
        assert!(debates.say(thread, "use Redis".into(), Some(2)));
        assert_eq!(listening.heard(), vec![("use Redis".to_string(), Some(2))]);
        assert!(listening.heard().is_empty());
        drop(listening);
        assert!(!debates.say(thread, "late".into(), None));
        // A reply shows the start of the line it answers, not all of it.
        let mut talk = Talk::default();
        talk.add(
            Some(1),
            format!("doubter: {}", "x".repeat(100)),
            "doubter says:\nall".into(),
        );
        talk.add(None, "the person: go".into(), "the person: go".into());
        assert!(talk.short[0].starts_with("#1 doubter: "));
        assert_eq!(
            quote(&talk.short[0]),
            format!("{}…", "x".repeat(QUOTE_CHARS))
        );
        // Each debater gets the lines it did not say, whole.
        assert_eq!(
            talk.new_for(0, 0),
            "#1 doubter says:\nall\n\n#2 the person: go"
        );
        assert_eq!(talk.new_for(1, 0), "#2 the person: go");
        assert_eq!(design_part(verdict("Design: x").1), "x");
    }

    #[test]
    fn an_agent_file_gives_its_fields_and_tools_as_inocode_names_them() {
        let agent = AgentFile::parse(
            "file-name",
            "---
name: checker
description: \"Checks the tests\"
tools: Read, Bash, mcp__docs__find
model: inherit
provider: zai
---
Run the tests.
",
        );
        assert_eq!(agent.name, "checker");
        assert_eq!(agent.description, "Checks the tests");
        assert_eq!(agent.instructions, "Run the tests.");
        assert_eq!(agent.model, None);
        assert_eq!(agent.provider.as_deref(), Some("zai"));
        let mut unknown = Vec::new();
        let tools = agent_tools(agent.tools.as_deref().expect("tools"), &mut unknown);
        assert_eq!(tools, ["job", "mcp__docs__find", "read", "shell"]);
        assert!(unknown.is_empty());
        let listed = AgentFile::parse(
            "plain",
            "---
tools:
  - Grep
  - write
  - Teleport
---
body",
        );
        assert_eq!(listed.name, "plain");
        let tools = agent_tools(listed.tools.as_deref().expect("tools"), &mut unknown);
        assert_eq!(tools, ["find", "write"]);
        assert_eq!(unknown, ["Teleport"]);
        let bare = AgentFile::parse("bare", "Only instructions.");
        assert_eq!(
            (bare.tools, bare.instructions.as_str()),
            (None, "Only instructions.")
        );
    }

    #[test]
    fn agent_files_of_the_project_come_first_and_a_name_is_kept_once() {
        let root = crate::test_output::tempdir().expect("root");
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            std::fs::write(path, text).expect("write");
        };
        write(
            "home/.claude/agents/a.md",
            "---
description: user claude a
---
",
        );
        write(
            "data/agents/b.md",
            "---
description: user b
---
",
        );
        write(
            "project/.claude/agents/a.md",
            "---
description: project a
---
",
        );
        write("project/.inocode/agents/c.md", "c");
        write("project/.claude/agents/notes.txt", "x");
        let folders = crate::plugins::Folders::of(
            "agents",
            &root.path().join("data"),
            Some(&root.path().join("home")),
            Some(&root.path().join("project")),
        );
        let mut warnings = Vec::new();
        let found: Vec<(String, String)> = agent_files(&folders, &mut warnings)
            .into_iter()
            .map(|agent| (agent.name, agent.description))
            .collect();
        assert_eq!(
            found,
            [
                ("c".to_string(), String::new()),
                ("a".to_string(), "project a".to_string()),
                ("b".to_string(), "user b".to_string()),
            ]
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn named_files_overlap_however_they_are_written() {
        assert!(overlap(".", "src/main.rs"));
        assert!(overlap("", "a"));
        assert!(overlap("src/x/../a.rs", "src/a.rs"));
        assert!(overlap("./src/", "src/a.rs"));
        assert!(overlap("/proj/src/a.rs", "src/a.rs"));
        assert!(overlap("/proj/src", "src/a.rs"));
        assert!(overlap("C:\\proj\\src\\a.rs", "src/a.rs"));
        assert!(!overlap("src/a.rs", "src/b.rs"));
        assert!(!overlap("/proj/src/a.rs", "lib/a.rs"));
    }

    fn profile(
        name: &str,
        vendor: &str,
        price: Option<(f64, f64)>,
        coding: Option<f64>,
    ) -> Profile {
        Profile {
            name: name.into(),
            role: String::new(),
            provider: "p".into(),
            model: name.into(),
            vendor: vendor.into(),
            price,
            billing: "api",
            theos_per_request: None,
            ranks: Vec::new(),
            quality: coding
                .map(|quality| ("coding", quality))
                .into_iter()
                .collect(),
            tokens_per_second: None,
        }
    }

    #[test]
    fn the_roster_tells_how_each_member_is_paid_for_and_its_best_rank() {
        let mut member = profile("m", "v", Some((3.0, 15.0)), Some(0.9));
        assert_eq!(cost_text(&member), "$3/$15 per 1M in/out");
        member.billing = "plan_included";
        assert_eq!(
            cost_text(&member),
            "in the person's subscription (list price $3/$15 per 1M in/out)"
        );
        member.billing = "theos";
        member.price = None;
        assert_eq!(
            cost_text(&member),
            "paid in DeepAI Theos per request, rate not read yet"
        );
        member.theos_per_request = Some("2.5".into());
        assert_eq!(cost_text(&member), "2.5 DeepAI Theos per request");
        member.theos_per_request = Some("0".into());
        assert_eq!(cost_text(&member), "free");

        let score = |rank, of| crate::catalog::Score {
            use_: "coding",
            metric: "m".into(),
            value: 1.0,
            unit: String::new(),
            rank,
            of,
            observed_at: None,
            source_url: None,
        };
        assert_eq!(
            ranks(&[score(9, 40), score(4, 120), score(0, 5)]),
            [("coding", 4, 120)]
        );
    }

    #[test]
    fn the_lead_reads_its_own_cost_and_scores_below_the_members() {
        let mut lead = profile("you", "v", None, Some(0.5));
        lead.billing = "theos";
        lead.theos_per_request = Some("0".into());
        let company = Company {
            members: Vec::new(),
            max_budget: 1,
            warnings: Vec::new(),
            debates: Default::default(),
            lead: Some(lead),
        };
        assert_eq!(
            company.roster(),
            "You (name | role | provider/model | vendor | cost | scores | speed): \
             you | no role | p/you | vendor v | free | coding 0.50 | speed not measured"
        );
    }

    fn allow(default: &[&str]) -> AllowConfig {
        AllowConfig {
            default: default.iter().map(|entry| entry.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_project_list_replaces_the_default_and_the_repository_needs_its_exact_content_approved() {
        let mut config = allow(&["cheap", "claude/claude-haiku-5-5"]);
        assert_eq!(
            effective(&config, Some("/p"), None),
            Effective {
                entries: vec!["cheap".into(), "claude/claude-haiku-5-5".into()],
                source: "default",
                repository: Repository::Absent,
            }
        );
        // The repository's file is not used before its content is approved.
        let file = br#"{"allow": ["glm", "cheap"]}"#;
        let found = effective(&config, Some("/p"), Some(file));
        assert_eq!(found.source, "default");
        assert_eq!(
            found.repository,
            Repository::NotApproved {
                sha256: sha256(file)
            }
        );
        config.allow_repository("/p", file);
        let found = effective(&config, Some("/p"), Some(file));
        assert_eq!(
            (found.source, found.entries.clone()),
            ("project", vec!["glm".into(), "cheap".into()])
        );
        // Changed content asks again.
        let changed = br#"{"allow": ["glm", "cheap", "expensive"]}"#;
        assert!(matches!(
            effective(&config, Some("/p"), Some(changed)).repository,
            Repository::NotApproved { .. }
        ));
        // The person's list for the folder comes first, then the file's.
        config
            .projects
            .insert("/p".into(), vec!["local".into(), "glm".into()]);
        assert_eq!(
            effective(&config, Some("/p"), Some(file)).entries,
            ["local", "glm", "cheap"]
        );
        // An empty list for a folder allows nothing there.
        config.projects.insert("/q".into(), Vec::new());
        assert!(effective(&config, Some("/q"), None).entries.is_empty());
        // Another folder keeps the default.
        assert_eq!(effective(&config, Some("/r"), Some(file)).source, "default");
        // Approved content that is not a list is not used.
        let broken = br#"["glm"]"#;
        config.allow_repository("/s", broken);
        assert!(matches!(
            effective(&config, Some("/s"), Some(broken)).repository,
            Repository::Invalid { .. }
        ));
    }

    impl AllowConfig {
        fn allow_repository(&mut self, project: &str, bytes: &[u8]) {
            self.repository.insert(project.into(), sha256(bytes));
        }
    }

    #[test]
    fn entries_name_members_or_provider_models() {
        let config = Config::from_value(&json!({
            "members": [{"name": "glm", "provider": "zai", "model": "glm-5.3", "role": "strict reviewer"}]
        }))
        .unwrap();
        assert_eq!(config.resolve("glm").unwrap().role, "strict reviewer");
        let plain = config.resolve("claude/claude-haiku-5-5").unwrap();
        assert_eq!(
            (plain.provider.as_str(), plain.model.as_str()),
            ("claude", "claude-haiku-5-5")
        );
        assert!(config.resolve("nobody").is_none());
        assert!(Config::from_value(&json!({"members": [
            {"name": "a", "provider": "p", "model": "m"},
            {"name": "a", "provider": "p", "model": "n"}
        ]}))
        .is_err());
        assert!(Config::from_value(
            &json!({"members": [{"name": "a b", "provider": "p", "model": "m"}]})
        )
        .is_err());
        assert!(Config::from_value(
            &json!({"members": [{"name": "a", "provider": "p", "model": "m", "effort": "huge"}]})
        )
        .is_err());
    }

    #[test]
    fn the_cheapest_member_good_enough_for_the_difficulty_is_picked() {
        let profiles = vec![
            profile("big", "anthropic", Some((5.0, 25.0)), Some(0.95)),
            profile("mid", "openai", Some((1.0, 4.0)), Some(0.6)),
            profile("small", "google", Some((0.1, 0.4)), Some(0.2)),
        ];
        assert_eq!(pick(&profiles, "coding", "easy").unwrap().name, "small");
        assert_eq!(pick(&profiles, "coding", "medium").unwrap().name, "mid");
        assert_eq!(pick(&profiles, "coding", "hard").unwrap().name, "big");
        // None reaches the threshold: the best is taken.
        let weak = vec![
            profile("a", "x", Some((1.0, 1.0)), Some(0.3)),
            profile("b", "y", Some((9.0, 9.0)), Some(0.4)),
        ];
        assert_eq!(pick(&weak, "coding", "hard").unwrap().name, "b");
        // No score: the general one, else 0.5; no price: the median price.
        let unknown = vec![
            profile("known", "x", Some((1.0, 1.0)), Some(0.6)),
            profile("unknown", "y", None, None),
            profile("cheap", "z", Some((0.5, 0.5)), Some(0.1)),
        ];
        assert_eq!(pick(&unknown, "coding", "medium").unwrap().name, "unknown");
        assert!(pick(&[], "coding", "easy").is_none());
    }

    #[test]
    fn a_reviewer_of_another_vendor_with_a_strict_role_comes_first() {
        let mut strict_other = profile("glm", "zai", Some((0.6, 2.2)), Some(0.5));
        strict_other.role = "常に他社のコードを疑うレビュー役".into();
        let other = profile("gpt", "openai", Some((1.0, 4.0)), Some(0.9));
        let mut strict_same = profile("opus", "anthropic", Some((5.0, 25.0)), Some(0.99));
        strict_same.role = "strict reviewer".into();
        let same = profile("haiku", "anthropic", Some((1.0, 5.0)), Some(0.7));
        let all = vec![
            same.clone(),
            strict_same.clone(),
            other.clone(),
            strict_other.clone(),
        ];
        assert_eq!(pick_reviewer(&all, "anthropic").unwrap().name, "glm");
        let without = vec![same.clone(), strict_same.clone(), other];
        assert_eq!(pick_reviewer(&without, "anthropic").unwrap().name, "gpt");
        let same_only = vec![same.clone(), strict_same];
        assert_eq!(pick_reviewer(&same_only, "anthropic").unwrap().name, "opus");
        assert_eq!(pick_reviewer(&[same], "anthropic").unwrap().name, "haiku");
    }

    #[test]
    fn delegated_tasks_run_together_only_when_independent_and_apart() {
        let call = |independent: bool, files: &[&str]| {
            (
                independent,
                files
                    .iter()
                    .map(|file| file.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        assert!(together(&[call(true, &["a.rs"]), call(true, &["b.rs"])]));
        assert!(!together(&[call(true, &["a.rs"])]));
        assert!(!together(&[call(true, &["a.rs"]), call(false, &["b.rs"])]));
        assert!(!together(&[call(true, &["a.rs"]), call(true, &[])]));
        assert!(!together(&[
            call(true, &["src/a.rs"]),
            call(true, &["./SRC\\a.rs"])
        ]));
        assert!(!together(&[
            call(true, &["src"]),
            call(true, &["src/b.rs"])
        ]));
        assert!(together(&[
            call(true, &["src/a.rs"]),
            call(true, &["src/ab.rs"]),
            call(true, &["docs"])
        ]));
        assert_eq!(
            plan(r#"{"task": "t", "independent": true, "files": ["x"]}"#),
            call(true, &["x"])
        );
        assert_eq!(plan("not json"), call(false, &[]));
    }

    #[test]
    fn the_budget_defaults_to_the_estimate_and_never_passes_the_maximum() {
        let range = |low, high| Range {
            low,
            mid: low,
            high,
        };
        assert_eq!(budget(None, None, 1_000), Ok(1_000));
        assert_eq!(budget(None, Some(range(100, 400)), 1_000), Ok(400));
        assert_eq!(budget(None, Some(range(100, 4_000)), 1_000), Ok(1_000));
        assert_eq!(budget(Some(500), Some(range(100, 4_000)), 1_000), Ok(500));
        assert!(budget(Some(2_000), None, 1_000)
            .unwrap_err()
            .contains("maximum of 1000"));
        assert!(budget(Some(50), Some(range(100, 400)), 1_000)
            .unwrap_err()
            .contains("at least 100 tokens"));
        assert!(budget(Some(0), None, 1_000).is_err());
    }

    #[test]
    fn qualities_are_the_mean_rank_share_per_use() {
        let score = |use_: &'static str, rank: usize, of: usize| crate::catalog::Score {
            use_,
            metric: "m".into(),
            value: 1.0,
            unit: String::new(),
            rank,
            of,
            observed_at: None,
            source_url: None,
        };
        let found = qualities(&[
            score("coding", 1, 11),
            score("coding", 11, 11),
            score("general", 1, 1),
        ]);
        assert_eq!(found, [("coding", 0.5), ("general", 1.0)]);
        assert_eq!(vendor("glm-5.3", "zai-key"), "zai");
        assert_eq!(vendor("my-local", "ollama"), "ollama");
    }
}
