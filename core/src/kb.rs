//! The project knowledge base the screen's knowledge and evidence tabs show
//! (docs/evidence/kb-screens.md): an overview, pages, their tags and links,
//! checklists by role, and relaxations of the project's rules. Failure
//! records, candidates and prohibitions are the existing lessons, note
//! candidates and rules. Everything is kept by project, the project being
//! the folder the screen names as `cwd`.

use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::rules::Actor;
use crate::store::{load_note, normalize_tag, now, store_error, Note, NoteId, NoteKind};
use crate::store::{ProjectId, SessionId, Store};
use crate::{Activity, Core, ErrorInfo};

/// The role every project's checklist has: the thread's own agent.
const LEAD: &str = "リード";
/// What the overview is called where it links to pages.
const OVERVIEW: &str = "概要";
const WHENS: [&str; 3] = ["beforeStart", "afterChange", "beforeReport"];
/// Who ticks an item: the person, or the model saying it did it. Items the
/// harness ticks from what it observed (`machine`) are not kept: nothing
/// observes them.
const CHECKS: [&str; 2] = ["user", "self"];
const SCOPES: [&str; 3] = ["request", "session", "always"];
const EFFECTS: [&str; 2] = ["allowOnly", "disable"];
const SNIPPET_CHARS: usize = 80;
const READ_BUDGET: Duration = Duration::from_secs(10);

fn invalid(message: impl Into<String>) -> ErrorInfo {
    ErrorInfo::new("invalid_params", message)
}

fn conflict(message: impl std::fmt::Display) -> ErrorInfo {
    ErrorInfo::new("conflict", format!("conflict: {message}"))
}

fn field<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.get(name).filter(|value| !value.is_null())
}

fn text<'a>(params: &'a Value, name: &str) -> Result<&'a str, ErrorInfo> {
    field(params, name)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("requires a \"{name}\" string")))
}

/// An id the screen sends as a string of digits; a number is taken too.
fn number(params: &Value, name: &str) -> Result<i64, ErrorInfo> {
    let value = field(params, name);
    value
        .and_then(Value::as_i64)
        .or_else(|| value.and_then(Value::as_str).and_then(|id| id.parse().ok()))
        .ok_or_else(|| invalid(format!("requires the \"{name}\" id")))
}

fn thread_of(params: &Value) -> Option<SessionId> {
    let value = field(params, "threadId").or_else(|| field(params, "thread_id"))?;
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .map(SessionId)
}

fn stamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

fn rev(n: i64) -> String {
    format!("r{n}")
}

/// Full-width ASCII letters and digits fold to their half-width forms
/// before [`normalize_tag`], so `#ＡＰＩ` and `#api` are one tag.
fn tag_key(tag: &str) -> String {
    let folded: String = tag
        .chars()
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{3000}' => ' ',
            _ => c,
        })
        .collect();
    normalize_tag(&folded)
}

fn is_quote(line: &str) -> bool {
    line.trim_start().starts_with("> quote:")
}

/// The `#tags` of a text, each once, as written.
pub(crate) fn tags(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in body.lines().filter(|line| !is_quote(line)) {
        for word in line.split_whitespace() {
            let Some(tag) = word.strip_prefix('#') else {
                continue;
            };
            let tag = tag.trim_end_matches(|c: char| ",.、。;:)）".contains(c));
            if tag_key(tag).is_empty() || tag.starts_with('#') {
                continue;
            }
            if !out.iter().any(|seen| tag_key(seen) == tag_key(tag)) {
                out.push(tag.to_string());
            }
        }
    }
    out
}

/// The pages a text links to as `[title]`, each once; `[text](url)` is a
/// web link, not a page.
pub(crate) fn links(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in body.lines().filter(|line| !is_quote(line)) {
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            let after = &rest[open + 1..];
            let Some(close) = after.find(']') else { break };
            let inner = &after[..close];
            let next = &after[close + 1..];
            if !inner.trim().is_empty() && !inner.contains('[') && !next.starts_with('(') {
                let title = inner.trim().to_string();
                if !out.contains(&title) {
                    out.push(title);
                }
            }
            rest = next;
        }
    }
    out
}

/// The `> quote:<source>: <text>` lines of a page. Sources are not kept
/// here, so a quote is not checked against one.
fn quotes(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.trim_start().strip_prefix("> quote:"))
        .map(|rest| {
            let (source, quoted) = rest.split_once(": ").unwrap_or(("", rest));
            json!({ "sourceRef": source.trim(), "sourceTitle": source.trim(), "text": quoted.trim() })
        })
        .collect()
}

fn snippet(body: &str) -> String {
    let words: Vec<&str> = body
        .lines()
        .filter(|line| !is_quote(line))
        .flat_map(str::split_whitespace)
        .filter(|word| !word.starts_with('#'))
        .collect();
    words.join(" ").chars().take(SNIPPET_CHARS).collect()
}

/// A page as it now is: its latest version.
struct Page {
    id: i64,
    title: String,
    confirmed: bool,
    rev: i64,
    body: String,
    by: String,
    at: i64,
}

fn live_pages(db: &Connection, project: ProjectId) -> Result<Vec<Page>, ErrorInfo> {
    let mut statement = db
        .prepare_cached(
            "SELECT p.id, p.title, p.confirmed, r.rev, r.body, r.author, r.at
             FROM kb_pages p JOIN kb_page_revs r ON r.page_id = p.id
             WHERE p.project_id = ?1 AND p.deleted IS NULL
               AND r.rev = (SELECT MAX(rev) FROM kb_page_revs WHERE page_id = p.id)
             ORDER BY r.at DESC, p.id DESC",
        )
        .map_err(store_error)?;
    let rows = statement
        .query_map([project.0], |row| {
            Ok(Page {
                id: row.get(0)?,
                title: row.get(1)?,
                confirmed: row.get::<_, i64>(2)? != 0,
                rev: row.get(3)?,
                body: row.get(4)?,
                by: row.get(5)?,
                at: row.get(6)?,
            })
        })
        .map_err(store_error)?;
    rows.collect::<Result<_, _>>().map_err(store_error)
}

fn overview(db: &Connection, project: ProjectId) -> Result<Option<(String, i64, i64)>, ErrorInfo> {
    db.query_row(
        "SELECT text, rev, updated FROM kb_overviews WHERE project_id = ?1",
        [project.0],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(store_error)
}

/// The texts that link to pages: every page, and the overview.
/// A note a model proposed as an addition to the project's overview.
fn is_overview(note: &crate::store::Note) -> bool {
    note.kind == NoteKind::Knowledge
        && note
            .tags
            .iter()
            .any(|tag| tag == crate::history_lessons::OVERVIEW_TAG)
}

fn linking(db: &Connection, project: ProjectId) -> Result<Vec<(String, Vec<String>)>, ErrorInfo> {
    let mut out: Vec<(String, Vec<String>)> = live_pages(db, project)?
        .into_iter()
        .map(|page| (page.title, links(&page.body)))
        .collect();
    if let Some((text, _, _)) = overview(db, project)? {
        out.push((OVERVIEW.to_string(), links(&text)));
    }
    Ok(out)
}

/// The number of the person's latest message in `session`: a relaxation
/// for the request lasts until the person writes again.
fn latest_request(db: &Connection, session: SessionId) -> Result<i64, ErrorInfo> {
    db.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1 AND role = 'user'",
        [session.0],
        |row| row.get(0),
    )
    .map_err(store_error)
}

struct Relaxation {
    id: i64,
    scope: String,
    effect: String,
    allow: Value,
    by: String,
    session: Option<SessionId>,
    since: Option<i64>,
    at: i64,
    revoked: Option<i64>,
}

fn relaxations(db: &Connection, rule: NoteId) -> Result<Vec<Relaxation>, ErrorInfo> {
    let mut statement = db
        .prepare_cached(
            "SELECT id, scope, effect, allow, author, session_id, since_seq, at, revoked_at
             FROM kb_relaxations WHERE rule_id = ?1 ORDER BY id",
        )
        .map_err(store_error)?;
    let rows = statement
        .query_map([rule.0], |row| {
            Ok(Relaxation {
                id: row.get(0)?,
                scope: row.get(1)?,
                effect: row.get(2)?,
                allow: serde_json::from_str(&row.get::<_, String>(3)?).unwrap_or(Value::Null),
                by: row.get(4)?,
                session: row.get::<_, Option<i64>>(5)?.map(SessionId),
                since: row.get(6)?,
                at: row.get(7)?,
                revoked: row.get(8)?,
            })
        })
        .map_err(store_error)?;
    rows.collect::<Result<_, _>>().map_err(store_error)
}

/// Whether a relaxation is still in force somewhere: not revoked, and for
/// the request, no newer message from the person.
fn in_force(db: &Connection, relaxation: &Relaxation) -> Result<bool, ErrorInfo> {
    if relaxation.revoked.is_some() {
        return Ok(false);
    }
    match (relaxation.scope.as_str(), relaxation.session) {
        ("request", Some(session)) => {
            Ok(latest_request(db, session)? == relaxation.since.unwrap_or(0))
        }
        _ => Ok(true),
    }
}

/// Whether a call in `session` whose argument texts are `texts` is let
/// past `rule` by a relaxation in force.
pub(crate) fn relaxed(
    db: &Connection,
    rule: NoteId,
    session: Option<SessionId>,
    texts: &[String],
) -> Result<bool, ErrorInfo> {
    for relaxation in relaxations(db, rule)? {
        let here =
            relaxation.scope == "always" || (session.is_some() && relaxation.session == session);
        if !here || !in_force(db, &relaxation)? {
            continue;
        }
        let allowed = match relaxation.effect.as_str() {
            "disable" => true,
            _ => relaxation.allow["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|command| crate::rules::fires(command, texts)),
        };
        if allowed {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A rule's strength, the tool and patterns it is enforced on, and the
/// state of that enforcement.
type RuleRow = (String, Option<String>, Option<String>, Option<String>);

fn rule_row(db: &Connection, rule: NoteId) -> Result<Option<RuleRow>, ErrorInfo> {
    db.query_row(
        "SELECT strength, trigger_tool, patterns, enforcement FROM rules WHERE note_id = ?1",
        [rule.0],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .optional()
    .map_err(store_error)
}

/// What a rule fires on, as the screen writes it: `commands` for the
/// command shell, else the tool and its patterns.
fn match_of(tool: Option<String>, patterns: Option<String>) -> Value {
    let patterns: Vec<String> = patterns
        .and_then(|patterns| serde_json::from_str(&patterns).ok())
        .unwrap_or_default();
    match tool {
        Some(tool) if tool == crate::shell::SHELL => json!({ "commands": patterns }),
        Some(tool) => json!({ "tool": tool, "patterns": patterns }),
        None => Value::Null,
    }
}

/// `{commands: [...]}` or `{tool, patterns}` as the tool and patterns a
/// rule fires on.
fn match_from(value: Option<&Value>) -> Result<Option<(String, Vec<String>)>, ErrorInfo> {
    let Some(value) = value else { return Ok(None) };
    let strings = |value: &Value| -> Result<Vec<String>, ErrorInfo> {
        let list: Vec<String> = value
            .as_array()
            .ok_or_else(|| invalid("a match needs a list of texts"))?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| invalid("a match needs a list of texts"))
            })
            .collect::<Result<_, _>>()?;
        if list.iter().any(|pattern| pattern.starts_with("re:")) {
            return Err(invalid(
                "a match is text a call contains; regular expressions (re:) are not supported",
            ));
        }
        Ok(list
            .into_iter()
            .filter(|pattern| !pattern.trim().is_empty())
            .collect())
    };
    let (tool, patterns) = match (value.get("commands"), value.get("tool")) {
        (Some(commands), None) => (crate::shell::SHELL.to_string(), strings(commands)?),
        (None, Some(Value::String(tool))) => (
            tool.clone(),
            strings(value.get("patterns").unwrap_or(&Value::Null))?,
        ),
        _ => {
            return Err(invalid(
                "a match is {commands: [...]} or {tool, patterns: [...]}",
            ))
        }
    };
    Ok((!patterns.is_empty()).then_some((tool, patterns)))
}

/// A rule's text as a title and a reason: the first line, and the rest.
fn reason_of(note: &Note) -> String {
    note.body
        .split_once('\n')
        .map(|(_, rest)| rest.trim().to_string())
        .unwrap_or_default()
}

fn prohibition(db: &Connection, note: &Note) -> Result<Value, ErrorInfo> {
    let (strength, tool, patterns, _) = rule_row(db, note.id)?.unwrap_or_default();
    let segmented: Option<String> = db
        .query_row(
            "SELECT segmented_by FROM rules WHERE note_id = ?1",
            [note.id.0],
            |row| row.get(0),
        )
        .optional()
        .map_err(store_error)?;
    let mut shown = Vec::new();
    for relaxation in relaxations(db, note.id)? {
        let active = in_force(db, &relaxation)?;
        shown.push(json!({
            "id": relaxation.id.to_string(),
            "at": stamp(relaxation.at),
            "scope": relaxation.scope,
            "effect": relaxation.effect,
            "allow": relaxation.allow,
            "by": relaxation.by,
            "quote": "",
            "threadId": relaxation.session.map(|session| session.0.to_string()),
            "revokedAt": relaxation.revoked.map(stamp),
            "active": active,
        }));
    }
    Ok(json!({
        "id": note.id.0.to_string(),
        "title": note.title,
        "reason": reason_of(note),
        "strength": if strength == "must" { "block" } else { "warn" },
        "match": match_of(tool, patterns),
        "role": Value::Null,
        "status": if note.status == "active" { "active" } else { "retracted" },
        "expires": Value::Null,
        "irreversible": false,
        "origin": { "kind": if segmented.as_deref() == Some("person") { "ui" } else { "document" } },
        "relaxations": shown,
    }))
}

/// The project's rules, and the shared ones, as prohibitions; `active`
/// leaves out the retracted ones. Candidates wait in the candidate list.
fn prohibitions(
    db: &Connection,
    project: ProjectId,
    active: bool,
) -> Result<Vec<Value>, ErrorInfo> {
    let ids: Vec<i64> = {
        let mut statement = db
            .prepare_cached(
                "SELECT id FROM notes WHERE kind = 'rule' AND superseded_by IS NULL
                   AND status IN ('active', 'retired') AND (project_id IS ?1 OR project_id IS NULL)
                 ORDER BY id DESC",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map([project.0], |row| row.get(0))
            .map_err(store_error)?;
        rows.collect::<Result<_, _>>().map_err(store_error)?
    };
    let mut out = Vec::new();
    for id in ids {
        let Some(note) = load_note(db, NoteId(id))? else {
            continue;
        };
        if active && note.status != "active" {
            continue;
        }
        out.push(prohibition(db, &note)?);
    }
    Ok(out)
}

/// A note of `kind` that the project may see: its own or a shared one.
fn own_note(
    db: &Connection,
    project: ProjectId,
    id: i64,
    kind: NoteKind,
) -> Result<Note, ErrorInfo> {
    load_note(db, NoteId(id))?
        .filter(|note| note.kind == kind && note.superseded_by.is_none())
        .filter(|note| note.project.is_none() || note.project == Some(project))
        .ok_or_else(|| invalid(format!("this project has no {} {id}", kind.as_str())))
}

/// The roles a project's checklist has: the lead, the members, and any
/// other role its items were written for.
fn roles(
    db: &Connection,
    project: ProjectId,
    members: &[String],
) -> Result<Vec<String>, ErrorInfo> {
    let mut out = vec![LEAD.to_string()];
    for member in members {
        if !out.contains(member) {
            out.push(member.clone());
        }
    }
    let mut statement = db
        .prepare_cached(
            "SELECT DISTINCT role FROM kb_checklist WHERE project_id = ?1 ORDER BY role",
        )
        .map_err(store_error)?;
    let rows = statement
        .query_map([project.0], |row| row.get::<_, String>(0))
        .map_err(store_error)?;
    for role in rows {
        let role = role.map_err(store_error)?;
        if !out.contains(&role) {
            out.push(role);
        }
    }
    Ok(out)
}

fn items(db: &Connection, project: ProjectId, role: Option<&str>) -> Result<Vec<Value>, ErrorInfo> {
    let mut statement = db
        .prepare_cached(
            "SELECT id, role, text, at_when, check_by, origin, done, done_at FROM kb_checklist
             WHERE project_id = ?1 AND (?2 IS NULL OR role = ?2) ORDER BY role, position, id",
        )
        .map_err(store_error)?;
    let rows = statement
        .query_map(params![project.0, role], |row| {
            let done = row.get::<_, i64>(6)? != 0;
            let check: String = row.get(4)?;
            Ok(json!({
                "id": row.get::<_, i64>(0)?.to_string(),
                "role": row.get::<_, String>(1)?,
                "text": row.get::<_, String>(2)?,
                "when": row.get::<_, String>(3)?,
                "check": check,
                "origin": row.get::<_, Option<String>>(5)?
                    .and_then(|origin| serde_json::from_str::<Value>(&origin).ok()),
                "done": done,
                "doneBy": if done { json!(if check == "self" { "model" } else { "user" }) } else { Value::Null },
                "doneAt": row.get::<_, Option<i64>>(7)?.map(stamp),
            }))
        })
        .map_err(store_error)?;
    rows.collect::<Result<_, _>>().map_err(store_error)
}

/// One request of the screen against one project's knowledge base.
struct Kb<'a> {
    store: &'a Store,
    project: ProjectId,
}

impl Kb<'_> {
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection, ProjectId) -> Result<T, ErrorInfo> + Send + 'static,
    ) -> Result<T, ErrorInfo> {
        let project = self.project;
        self.store
            .read(READ_BUDGET, move |db| work(db, project))
            .await
    }

    async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction, ProjectId) -> Result<T, ErrorInfo> + Send + 'static,
    ) -> Result<T, ErrorInfo> {
        let project = self.project;
        self.store
            .write(move |db| {
                let tx = db.transaction().map_err(store_error)?;
                let result = work(&tx, project)?;
                tx.commit().map_err(store_error)?;
                Ok(result)
            })
            .await
    }

    async fn overview_read(&self) -> Result<Value, ErrorInfo> {
        self.read(|db, project| {
            Ok(match overview(db, project)? {
                Some((text, n, updated)) => {
                    json!({ "text": text, "rev": rev(n), "updatedAt": stamp(updated) })
                }
                None => json!({ "text": "", "rev": rev(0), "updatedAt": Value::Null }),
            })
        })
        .await
    }

    async fn overview_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let written = text(params, "text")?.to_string();
        let base = text(params, "baseRev")?.to_string();
        self.write(move |db, project| {
            let current = overview(db, project)?.map_or(0, |(_, n, _)| n);
            if base != rev(current) {
                return Err(conflict(format!("the overview is now {}", rev(current))));
            }
            db.execute(
                "INSERT INTO kb_overviews(project_id, text, rev, updated) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id) DO UPDATE SET text = ?2, rev = ?3, updated = ?4",
                params![project.0, written, current + 1, now()],
            )
            .map_err(store_error)?;
            Ok(json!({ "rev": rev(current + 1) }))
        })
        .await
    }

    async fn page_list(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let query = field(params, "query")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let tag = field(params, "tag").and_then(Value::as_str).map(tag_key);
        let limit = match field(params, "limit") {
            None => 50,
            Some(limit) => limit
                .as_u64()
                .filter(|limit| (1..=500).contains(limit))
                .ok_or_else(|| invalid("\"limit\" must be 1 to 500"))?
                as usize,
        };
        self.read(move |db, project| {
            let pages: Vec<Value> = live_pages(db, project)?
                .into_iter()
                .filter(|page| {
                    let tags = tags(&page.body);
                    let by_tag = tag
                        .as_ref()
                        .is_none_or(|tag| tags.iter().any(|t| tag_key(t) == *tag));
                    let by_query = query.as_ref().is_none_or(|query| {
                        page.title.to_lowercase().contains(query)
                            || page.body.to_lowercase().contains(query)
                    });
                    by_tag && by_query
                })
                .take(limit)
                .map(|page| {
                    json!({
                        "title": page.title,
                        "tags": tags(&page.body),
                        "by": page.by,
                        "confirmed": page.confirmed,
                        "updatedAt": stamp(page.at),
                        "snippet": snippet(&page.body),
                    })
                })
                .collect();
            Ok(json!({ "pages": pages, "nextCursor": Value::Null }))
        })
        .await
    }

    async fn page_read(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let title = text(params, "title")?.trim().to_string();
        self.read(move |db, project| {
            let pages = live_pages(db, project)?;
            let page = pages
                .iter()
                .find(|page| page.title == title)
                .ok_or_else(|| invalid(format!("there is no page \"{title}\"")))?;
            let revs: Vec<Value> = {
                let mut statement = db
                    .prepare_cached(
                        "SELECT rev, author, at FROM kb_page_revs WHERE page_id = ?1 ORDER BY rev DESC",
                    )
                    .map_err(store_error)?;
                let rows = statement
                    .query_map([page.id], |row| {
                        Ok(json!({ "rev": rev(row.get(0)?), "by": row.get::<_, String>(1)?,
                                   "at": stamp(row.get(2)?) }))
                    })
                    .map_err(store_error)?;
                rows.collect::<Result<_, _>>().map_err(store_error)?
            };
            let backlinks: Vec<String> = linking(db, project)?
                .into_iter()
                .filter(|(from, to)| *from != title && to.contains(&title))
                .map(|(from, _)| from)
                .collect();
            Ok(json!({
                "title": page.title,
                "body": page.body,
                "tags": tags(&page.body),
                "links": link_list(&page.body, &pages),
                "backlinks": backlinks,
                "quotes": quotes(&page.body),
                "revs": revs,
                "rev": rev(page.rev),
                "confirmed": page.confirmed,
            }))
        })
        .await
    }

    async fn page_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let title = text(params, "title")?.trim().to_string();
        if title.is_empty() || title.contains('\n') {
            return Err(invalid("a page needs a title of one line"));
        }
        let body = text(params, "body")?.to_string();
        let base = field(params, "baseRev")
            .and_then(Value::as_str)
            .filter(|base| !base.is_empty())
            .map(str::to_string);
        match field(params, "by").and_then(Value::as_str) {
            None | Some("user") => {}
            Some(other) => {
                return Err(invalid(format!(
                    "pages are written by the user, not {other}"
                )))
            }
        }
        let confirm = field(params, "confirm").and_then(Value::as_bool) == Some(true);
        self.write(move |db, project| {
            let existing: Option<(i64, i64)> = db
                .query_row(
                    "SELECT p.id, MAX(r.rev) FROM kb_pages p JOIN kb_page_revs r ON r.page_id = p.id
                     WHERE p.project_id = ?1 AND p.title = ?2 AND p.deleted IS NULL GROUP BY p.id",
                    params![project.0, title],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(store_error)?;
            let (page, next) = match (existing, base) {
                (Some(_), None) => return Err(conflict(format!("a page \"{title}\" already exists"))),
                (None, Some(_)) => return Err(invalid(format!("there is no page \"{title}\""))),
                (Some((_, current)), Some(base)) if base != rev(current) => {
                    return Err(conflict(format!("the page is now {}", rev(current))))
                }
                (Some((page, current)), Some(_)) => {
                    db.execute("UPDATE kb_pages SET confirmed = ?1 WHERE id = ?2", params![confirm, page])
                        .map_err(store_error)?;
                    (page, current + 1)
                }
                (None, None) => {
                    db.execute(
                        "INSERT INTO kb_pages(project_id, title, confirmed) VALUES (?1, ?2, ?3)",
                        params![project.0, title, confirm],
                    )
                    .map_err(store_error)?;
                    (db.last_insert_rowid(), 1)
                }
            };
            db.execute(
                "INSERT INTO kb_page_revs(page_id, rev, body, author, at) VALUES (?1, ?2, ?3, 'user', ?4)",
                params![page, next, body, now()],
            )
            .map_err(store_error)?;
            let pages = live_pages(db, project)?;
            Ok(json!({
                "title": title,
                "rev": rev(next),
                "tags": tags(&body),
                "links": link_list(&body, &pages),
                "quoteErrors": [],
            }))
        })
        .await
    }

    async fn page_delete(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let title = text(params, "title")?.trim().to_string();
        self.write(move |db, project| {
            let changed = db
                .execute(
                    "UPDATE kb_pages SET deleted = ?1 WHERE project_id = ?2 AND title = ?3 AND deleted IS NULL",
                    params![now(), project.0, title],
                )
                .map_err(store_error)?;
            match changed {
                0 => Err(invalid(format!("there is no page \"{title}\""))),
                _ => Ok(json!({ "movedTo": "trash" })),
            }
        })
        .await
    }

    /// The tags of the pages starting with `prefix`, most used first.
    async fn tag_list(&self, prefix: String) -> Result<Vec<(String, u64)>, ErrorInfo> {
        let prefix = tag_key(&prefix);
        self.read(move |db, project| {
            let mut counts: Vec<(String, u64)> = Vec::new();
            for page in live_pages(db, project)? {
                for tag in tags(&page.body) {
                    if !tag_key(&tag).starts_with(&prefix) {
                        continue;
                    }
                    match counts
                        .iter_mut()
                        .find(|(seen, _)| tag_key(seen) == tag_key(&tag))
                    {
                        Some((_, count)) => *count += 1,
                        None => counts.push((tag, 1)),
                    }
                }
            }
            counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            Ok(counts)
        })
        .await
    }

    async fn index(&self, members: Vec<String>) -> Result<Value, ErrorInfo> {
        let tags = self.tag_list(String::new()).await?;
        self.read(move |db, project| {
            let pages: Vec<String> = live_pages(db, project)?.into_iter().map(|page| page.title).collect();
            let mut unresolved: Vec<(String, Vec<String>)> = Vec::new();
            for (from, to) in linking(db, project)? {
                for title in to.into_iter().filter(|title| !pages.contains(title)) {
                    match unresolved.iter_mut().find(|(seen, _)| *seen == title) {
                        Some((_, froms)) => froms.push(from.clone()),
                        None => unresolved.push((title, vec![from.clone()])),
                    }
                }
            }
            let active: Vec<Value> = prohibitions(db, project, true)?
                .into_iter()
                .map(|p| {
                    let relaxed = p["relaxations"]
                        .as_array()
                        .is_some_and(|all| all.iter().any(|r| r["active"] == true));
                    json!({ "id": p["id"], "title": p["title"], "strength": p["strength"], "relaxed": relaxed })
                })
                .collect();
            let mut open = Vec::new();
            for role in roles(db, project, &members)? {
                let listed = items(db, project, Some(&role))?;
                if listed.is_empty() {
                    continue;
                }
                let undone = listed.iter().filter(|item| item["done"] != true).count();
                open.push(json!({ "role": role, "open": undone, "total": listed.len() }));
            }
            Ok(json!({
                "tags": tags.iter().map(|(tag, count)| json!({ "tag": tag, "count": count })).collect::<Vec<_>>(),
                "unresolvedLinks": unresolved
                    .into_iter()
                    .map(|(title, from)| json!({ "title": title, "fromPages": from }))
                    .collect::<Vec<_>>(),
                "activeProhibitions": active,
                "openChecklist": open,
                "pageCount": pages.len(),
            }))
        })
        .await
    }

    /// The project's lessons as failure records: the ones in use, or with
    /// `retired`, the retired ones.
    async fn failure_list(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let query = field(params, "query")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        let status = match field(params, "status").and_then(Value::as_str) {
            None | Some("verified") | Some("active") => "active",
            Some("retired") => "retired",
            Some(other) => return Err(invalid(format!("unknown status {other}"))),
        };
        let notes = self
            .store
            .notes_of(Some(self.project), vec![NoteKind::Lesson], 500)
            .await?;
        let failures: Vec<Value> = notes
            .iter()
            .filter(|note| note.status == status)
            .filter(|note| {
                query.as_ref().is_none_or(|query| {
                    [&note.title, &note.condition, &note.body]
                        .iter()
                        .any(|text| text.to_lowercase().contains(query))
                })
            })
            .map(|note| {
                json!({
                    "id": note.id.0.to_string(),
                    "title": note.title,
                    "conditions": note.condition,
                    "body": note.body,
                    "summary": note.summary,
                    "status": if note.status == "active" { "verified" } else { "retired" },
                    "tags": note.tags,
                })
            })
            .collect();
        Ok(json!({ "failures": failures }))
    }

    /// The lessons, procedures and rules a model proposed for this project
    /// or for every project, waiting for the person.
    async fn candidate_list(&self) -> Result<Value, ErrorInfo> {
        let notes = self.store.candidates(500).await?;
        let candidates: Vec<Value> = notes
            .iter()
            .filter(|note| note.project.is_none() || note.project == Some(self.project))
            .map(|note| {
                let (kind, sub) = match note.kind {
                    NoteKind::Lesson => ("failureCase", "failures"),
                    NoteKind::Rule => ("rule", "prohibitions"),
                    _ if is_overview(note) => ("overviewAppend", "overview"),
                    _ => ("procedure", "failures"),
                };
                json!({
                    "id": note.id.0.to_string(),
                    "kind": kind,
                    "op": "add",
                    "title": note.title,
                    "status": "candidate",
                    "requiresApproval": true,
                    "by": note.source,
                    "at": stamp(note.created),
                    "target": { "tab": "knowledge", "sub": sub, "ref": note.title },
                    "payload": {
                        "title": note.title,
                        "body": note.body,
                        "text": note.body,
                        "conditions": note.condition,
                        "summary": note.summary,
                    },
                })
            })
            .collect();
        Ok(json!({ "candidates": candidates }))
    }

    async fn candidate_decide(&self, params: &Value, approve: bool) -> Result<Value, ErrorInfo> {
        let id = number(params, "id")?;
        let note = self.store.note(NoteId(id)).await?;
        let note = note
            .filter(|note| note.project.is_none() || note.project == Some(self.project))
            .filter(|note| note.status == "candidate")
            .ok_or_else(|| invalid(format!("this project has no candidate {id}")))?;
        if approve && is_overview(&note) {
            // Added to the overview, which the work reads; the note itself is not used again.
            let addition = note.body.trim().to_string();
            self.write(move |db, project| {
                let (text, current) = overview(db, project)?
                    .map_or((String::new(), 0), |(text, n, _)| (text, n));
                let text = match text.trim_end() {
                    "" => addition,
                    before => format!("{before}\n\n{addition}"),
                };
                db.execute(
                    "INSERT INTO kb_overviews(project_id, text, rev, updated) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(project_id) DO UPDATE SET text = ?2, rev = ?3, updated = ?4",
                    params![project.0, text, current + 1, now()],
                )
                .map_err(store_error)?;
                Ok(())
            })
            .await?;
            self.store.set_status(note.id, "retired").await?;
            return Ok(json!({ "status": "registered", "id": note.id.0.to_string(),
                              "target": { "tab": "knowledge", "sub": "overview", "ref": OVERVIEW } }));
        }
        self.store
            .set_status(note.id, if approve { "active" } else { "retired" })
            .await?;
        Ok(match approve {
            true => {
                let sub = if note.kind == NoteKind::Rule {
                    "prohibitions"
                } else {
                    "failures"
                };
                json!({ "status": "registered", "id": id.to_string(),
                        "target": { "tab": "knowledge", "sub": sub, "ref": note.title } })
            }
            false => json!({ "status": "denied" }),
        })
    }

    async fn prohibition_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let title = text(params, "title")?.trim().to_string();
        if title.is_empty() || title.contains('\n') {
            return Err(invalid("a prohibition needs a title of one line"));
        }
        let reason = field(params, "reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let strength = match text(params, "strength")? {
            "block" => "must",
            "warn" => "should",
            other => return Err(invalid(format!("strength is block or warn, not {other}"))),
        };
        for unsupported in ["role", "expires"] {
            if field(params, unsupported).is_some() {
                return Err(invalid(format!(
                    "a prohibition's {unsupported} is not supported"
                )));
            }
        }
        if field(params, "irreversible").and_then(Value::as_bool) == Some(true) {
            return Err(invalid(
                "marking a prohibition irreversible is not supported",
            ));
        }
        let matched = match_from(field(params, "match"))?;
        let id = match field(params, "id") {
            None => None,
            Some(_) => Some(number(params, "id")?),
        };
        let body = match reason.is_empty() {
            true => title.clone(),
            false => format!("{title}\n{reason}"),
        };
        let id = match id {
            Some(id) => id,
            None => self.store.add_rule(Some(self.project), &body).await?.0,
        };
        self.write(move |db, project| {
            let old = own_note(db, project, id, NoteKind::Rule)?;
            if old.body != body {
                db.execute(
                    "UPDATE notes SET title = ?1, body = ?2, updated = ?3 WHERE id = ?4",
                    params![crate::rules::title_of(&body), body, now(), id],
                )
                .map_err(store_error)?;
                crate::rules::record_event(db, old.id, "edited", Actor::Person, &old.body)?;
            }
            let (_, old_tool, old_patterns, old_enforcement) =
                rule_row(db, old.id)?.unwrap_or_default();
            let (tool, patterns, enforcement) = match &matched {
                Some((tool, patterns)) => {
                    let patterns = serde_json::to_string(patterns)
                        .map_err(|error| ErrorInfo::new("store", error.to_string()))?;
                    // An enforcement a model proposed stays a proposal while
                    // the person leaves its trigger as it was.
                    let unchanged = old_tool.as_deref() == Some(tool)
                        && old_patterns.as_deref() == Some(&patterns);
                    let enforcement = match (strength, old_enforcement.as_deref()) {
                        ("must", Some("candidate")) if unchanged => Some("candidate"),
                        ("must", _) => Some("active"),
                        _ => None,
                    };
                    (Some(tool.clone()), Some(patterns), enforcement)
                }
                None => (None, None, None),
            };
            db.execute(
                "UPDATE rules SET strength = ?1, trigger_tool = ?2, patterns = ?3,
                                  action = CASE WHEN ?2 IS NULL THEN NULL ELSE 'block' END,
                                  enforcement = ?4 WHERE note_id = ?5",
                params![strength, tool, patterns, enforcement, id],
            )
            .map_err(store_error)?;
            Ok(json!({ "id": id.to_string() }))
        })
        .await
    }

    async fn prohibition_retract(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let id = number(params, "id")?;
        self.write(move |db, project| {
            let note = own_note(db, project, id, NoteKind::Rule)?;
            db.execute(
                "UPDATE notes SET status = 'retired', updated = ?1 WHERE id = ?2",
                params![now(), id],
            )
            .map_err(store_error)?;
            crate::rules::record_event(db, note.id, "retracted", Actor::Person, "")?;
            Ok(json!({}))
        })
        .await
    }

    async fn relaxation_add(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let rule = number(params, "prohibitionId")?;
        let effect = text(params, "effect")?.to_string();
        if !EFFECTS.contains(&effect.as_str()) {
            return Err(invalid(format!(
                "effect is allowOnly or disable, not {effect}"
            )));
        }
        let scope = field(params, "scope")
            .and_then(Value::as_str)
            .unwrap_or("request")
            .to_string();
        if !SCOPES.contains(&scope.as_str()) {
            return Err(invalid(format!(
                "scope is request, session or always, not {scope}"
            )));
        }
        match field(params, "by").and_then(Value::as_str) {
            None | Some("user-ui") => {}
            Some(other) => {
                return Err(invalid(format!(
                    "a relaxation is made on the screen (user-ui), not by {other}"
                )))
            }
        }
        let allow = match effect.as_str() {
            "allowOnly" => {
                let commands: Vec<String> = field(params, "allow")
                    .and_then(|allow| allow.get("commands"))
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .filter(|c| !c.trim().is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if commands.is_empty() {
                    return Err(invalid(
                        "allowOnly needs allow: {commands: [...]} with the commands let through",
                    ));
                }
                json!({ "commands": commands })
            }
            _ => json!({}),
        };
        let session = match scope.as_str() {
            "always" => None,
            _ => {
                let thread = thread_of(params).ok_or_else(|| {
                    invalid(format!("a relaxation for the {scope} needs the thread"))
                })?;
                if !self.store.session_exists(thread).await? {
                    return Err(crate::unknown_thread());
                }
                Some(thread)
            }
        };
        self.write(move |db, project| {
            let note = own_note(db, project, rule, NoteKind::Rule)?;
            let since = match (scope.as_str(), session) {
                ("request", Some(session)) => Some(latest_request(db, session)?),
                _ => None,
            };
            db.execute(
                "INSERT INTO kb_relaxations(rule_id, scope, effect, allow, author, session_id, since_seq, at)
                 VALUES (?1, ?2, ?3, ?4, 'user-ui', ?5, ?6, ?7)",
                params![note.id.0, scope, effect, allow.to_string(), session.map(|s| s.0), since, now()],
            )
            .map_err(store_error)?;
            let id = db.last_insert_rowid();
            crate::rules::record_event(db, note.id, "relaxation_added", Actor::Person, &id.to_string())?;
            Ok(json!({ "id": id.to_string() }))
        })
        .await
    }

    async fn relaxation_revoke(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let id = match field(params, "relaxationId") {
            Some(_) => number(params, "relaxationId")?,
            None => number(params, "id")?,
        };
        self.write(move |db, project| {
            let rule: Option<i64> = db
                .query_row(
                    "SELECT rule_id FROM kb_relaxations WHERE id = ?1 AND revoked_at IS NULL",
                    [id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(store_error)?;
            let rule =
                rule.ok_or_else(|| invalid(format!("there is no relaxation {id} in force")))?;
            let note = own_note(db, project, rule, NoteKind::Rule)?;
            db.execute(
                "UPDATE kb_relaxations SET revoked_at = ?1 WHERE id = ?2",
                params![now(), id],
            )
            .map_err(store_error)?;
            crate::rules::record_event(
                db,
                note.id,
                "relaxation_revoked",
                Actor::Person,
                &id.to_string(),
            )?;
            Ok(json!({}))
        })
        .await
    }

    /// The person takes a failure record out: the lesson is retired, with
    /// the reason kept in its events.
    async fn reject(&self, params: &Value) -> Result<Value, ErrorInfo> {
        match text(params, "kind")? {
            "failureCase" | "failure" => {}
            other => {
                return Err(invalid(format!(
                    "records of kind {other} cannot be rejected here"
                )))
            }
        }
        let id = number(params, "id")?;
        let reason = field(params, "reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.write(move |db, project| {
            let note = own_note(db, project, id, NoteKind::Lesson)?;
            db.execute(
                "UPDATE notes SET status = 'retired', updated = ?1 WHERE id = ?2",
                params![now(), id],
            )
            .map_err(store_error)?;
            crate::rules::record_event(db, note.id, "rejected", Actor::Person, &reason)?;
            Ok(json!({}))
        })
        .await
    }

    async fn checklist_list(
        &self,
        role: Option<String>,
        members: Vec<String>,
    ) -> Result<Value, ErrorInfo> {
        self.read(move |db, project| {
            let roles = roles(db, project, &members)?;
            let role = role.unwrap_or_else(|| roles[0].clone());
            Ok(json!({ "roles": roles, "items": items(db, project, Some(&role))? }))
        })
        .await
    }

    async fn checklist_set_done(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let id = number(params, "itemId")?;
        let done = field(params, "done")
            .and_then(Value::as_bool)
            .ok_or_else(|| invalid("requires \"done\", true or false"))?;
        self.write(move |db, project| {
            let changed = db
                .execute(
                    "UPDATE kb_checklist SET done = ?1, done_at = CASE WHEN ?1 THEN ?2 ELSE NULL END
                     WHERE id = ?3 AND project_id = ?4",
                    params![done, now(), id, project.0],
                )
                .map_err(store_error)?;
            match changed {
                0 => Err(invalid(format!("this project has no checklist item {id}"))),
                _ => Ok(json!({})),
            }
        })
        .await
    }

    /// Replaces the items of one role: items with an id keep their state,
    /// items without one are new, and the role's other items are removed.
    async fn checklist_write(&self, params: &Value) -> Result<Value, ErrorInfo> {
        let role = text(params, "role")?.trim().to_string();
        if role.is_empty() {
            return Err(invalid("requires a role"));
        }
        let listed = field(params, "items")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("requires \"items\", a list"))?;
        let mut wanted = Vec::with_capacity(listed.len());
        for item in listed {
            let id = match field(item, "id") {
                Some(Value::String(id)) if id.is_empty() => None,
                Some(_) => Some(number(item, "id")?),
                None => None,
            };
            let text = text(item, "text")?.trim().to_string();
            if text.is_empty() {
                return Err(invalid("a checklist item needs a text"));
            }
            let when = field(item, "when")
                .and_then(Value::as_str)
                .unwrap_or("beforeReport")
                .to_string();
            if !WHENS.contains(&when.as_str()) {
                return Err(invalid(format!("when is {}, not {when}", WHENS.join(", "))));
            }
            let check = field(item, "check")
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_string();
            if !CHECKS.contains(&check.as_str()) {
                return Err(invalid(format!("check is user or self, not {check}")));
            }
            let origin = field(item, "origin").map(Value::to_string);
            wanted.push((id, text, when, check, origin));
        }
        self.write(move |db, project| {
            let existing: Vec<i64> = {
                let mut statement = db
                    .prepare_cached("SELECT id FROM kb_checklist WHERE project_id = ?1 AND role = ?2")
                    .map_err(store_error)?;
                let rows = statement.query_map(params![project.0, role], |row| row.get(0)).map_err(store_error)?;
                rows.collect::<Result<_, _>>().map_err(store_error)?
            };
            let kept: Vec<i64> = wanted.iter().filter_map(|item| item.0).collect();
            if let Some(stranger) = kept.iter().find(|id| !existing.contains(id)) {
                return Err(invalid(format!("the role {role} has no checklist item {stranger}")));
            }
            for gone in existing.iter().filter(|id| !kept.contains(id)) {
                db.execute("DELETE FROM kb_checklist WHERE id = ?1", [gone]).map_err(store_error)?;
            }
            let mut ids = Vec::with_capacity(wanted.len());
            for (position, (id, text, when, check, origin)) in wanted.into_iter().enumerate() {
                let id = match id {
                    Some(id) => {
                        db.execute(
                            "UPDATE kb_checklist SET position = ?1, text = ?2, at_when = ?3, check_by = ?4,
                                                     origin = ?5 WHERE id = ?6",
                            params![position as i64, text, when, check, origin, id],
                        )
                        .map_err(store_error)?;
                        id
                    }
                    None => {
                        db.execute(
                            "INSERT INTO kb_checklist(project_id, role, position, text, at_when, check_by, origin)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![project.0, role, position as i64, text, when, check, origin],
                        )
                        .map_err(store_error)?;
                        db.last_insert_rowid()
                    }
                };
                ids.push(json!({ "id": id.to_string() }));
            }
            Ok(json!({ "items": ids }))
        })
        .await
    }

    /// Every item of the project's checklist, for the slash command.
    async fn all_items(&self) -> Result<Vec<Value>, ErrorInfo> {
        self.read(|db, project| items(db, project, None)).await
    }
}

fn link_list(body: &str, pages: &[Page]) -> Vec<Value> {
    links(body)
        .into_iter()
        .map(|title| {
            let exists = pages.iter().any(|page| page.title == title);
            json!({ "title": title, "exists": exists })
        })
        .collect()
}

impl Core {
    /// `kb/*` requests of the screen, each with the project folder `cwd`.
    /// A change is announced as `kb_changed {cwd, area}` on the
    /// `thread/status/subscribe` stream.
    pub async fn kb_request(&self, method: &str, params: &Value) -> Result<Value, ErrorInfo> {
        let store = self.store()?;
        let cwd = text(params, "cwd")?.to_string();
        if cwd.trim().is_empty() {
            return Err(invalid("requires the project folder \"cwd\""));
        }
        let kb = Kb {
            store,
            project: store.project(&cwd).await?,
        };
        let member_names = || async {
            let members = self.members().await?;
            Ok::<Vec<String>, ErrorInfo>(
                members["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|member| member["name"].as_str().map(str::to_string))
                    .collect(),
            )
        };
        let (result, area) = match method {
            "kb/project/get" => {
                let name = std::path::Path::new(&cwd)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| cwd.clone());
                (json!({ "name": name, "ready": true }), None)
            }
            "kb/overview/read" => (kb.overview_read().await?, None),
            "kb/overview/write" => (kb.overview_write(params).await?, Some("overview")),
            "kb/index/get" => (kb.index(member_names().await?).await?, None),
            "kb/failure/list" => (kb.failure_list(params).await?, None),
            "kb/candidate/list" => (kb.candidate_list().await?, None),
            "kb/candidate/approve" => (kb.candidate_decide(params, true).await?, Some("candidate")),
            "kb/candidate/reject" => (kb.candidate_decide(params, false).await?, Some("candidate")),
            "kb/reject" => (kb.reject(params).await?, Some("failure")),
            "kb/prohibition/list" => {
                let active = field(params, "status").and_then(Value::as_str) == Some("active");
                let list = kb
                    .read(move |db, project| prohibitions(db, project, active))
                    .await?;
                (json!({ "prohibitions": list }), None)
            }
            "kb/prohibition/write" => (kb.prohibition_write(params).await?, Some("prohibition")),
            "kb/prohibition/retract" => {
                (kb.prohibition_retract(params).await?, Some("prohibition"))
            }
            "kb/relaxation/add" => (kb.relaxation_add(params).await?, Some("relaxation")),
            "kb/relaxation/revoke" => (kb.relaxation_revoke(params).await?, Some("relaxation")),
            "kb/page/list" => (kb.page_list(params).await?, None),
            "kb/page/read" => (kb.page_read(params).await?, None),
            "kb/page/write" => (kb.page_write(params).await?, Some("page")),
            "kb/page/delete" => (kb.page_delete(params).await?, Some("page")),
            "kb/tag/list" => {
                let prefix = field(params, "prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let tags: Vec<Value> = kb
                    .tag_list(prefix)
                    .await?
                    .into_iter()
                    .map(|(tag, count)| json!({ "tag": tag, "count": count }))
                    .collect();
                (json!({ "tags": tags }), None)
            }
            "kb/checklist/list" => {
                let role = field(params, "role")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (kb.checklist_list(role, member_names().await?).await?, None)
            }
            "kb/checklist/setDone" => (kb.checklist_set_done(params).await?, Some("checklist")),
            "kb/checklist/write" => (kb.checklist_write(params).await?, Some("checklist")),
            _ => {
                return Err(ErrorInfo::new(
                    "method_not_found",
                    format!("unknown method {method}"),
                ))
            }
        };
        if let Some(area) = area {
            let _ = self.activity.send((
                crate::NO_THREAD,
                Activity::Notice("kb_changed", json!({ "cwd": cwd, "area": area })),
            ));
        }
        Ok(result)
    }

    /// Every checklist item of the project in `cwd`.
    pub(crate) async fn kb_items(&self, cwd: &str) -> Result<Vec<Value>, ErrorInfo> {
        let store = self.store()?;
        Kb {
            store,
            project: store.project(cwd).await?,
        }
        .all_items()
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_links_and_quotes_are_read_from_a_page() {
        let body = "#調査 #ＡＰＩ\n[WAL の設定] を見る。[web](https://x) #api\n> quote:src_1: database is locked [no]\n## heading";
        assert_eq!(tags(body), ["調査", "ＡＰＩ"]);
        assert_eq!(links(body), ["WAL の設定"]);
        assert_eq!(
            quotes(body),
            [
                json!({ "sourceRef": "src_1", "sourceTitle": "src_1", "text": "database is locked [no]" })
            ]
        );
        assert_eq!(
            snippet(body),
            "[WAL の設定] を見る。[web](https://x) heading"
        );
        assert_eq!(tag_key("#ＡＰＩ"), tag_key("api"));
    }

    #[test]
    fn a_match_is_commands_or_a_tool_and_its_patterns() {
        assert_eq!(
            match_from(Some(&json!({ "commands": ["taskkill /IM"] }))).unwrap(),
            Some((
                crate::shell::SHELL.to_string(),
                vec!["taskkill /IM".to_string()]
            ))
        );
        assert_eq!(
            match_of(Some("edit".into()), Some("[\"secret\"]".into())),
            json!({ "tool": "edit", "patterns": ["secret"] })
        );
        assert!(match_from(Some(&json!({ "commands": ["re:(?i)x"] }))).is_err());
        assert_eq!(
            match_from(Some(&json!({ "commands": [""] }))).unwrap(),
            None
        );
        assert!(match_from(Some(&json!({ "other": 1 }))).is_err());
    }

    fn person(text: &str) -> crate::conversation::Message {
        crate::conversation::Message {
            id: text.to_string(),
            body: crate::conversation::Body::User {
                from: crate::conversation::Speaker::Person,
                parts: vec![text.to_string()],
                images: Vec::new(),
            },
        }
    }

    /// A blocking prohibition lets a relaxed command through: for the request
    /// until the person writes again, for the thread only in that thread, and
    /// until revoked everywhere; a revoked relaxation lets nothing through.
    #[test]
    fn relaxations_let_their_commands_past_a_rule_while_in_force() {
        use crate::rules::Decision;
        let dir = crate::test_output::tempdir().expect("dir");
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(async {
                let store = Store::open(dir.path().join("kb.db")).await.expect("open");
                let project = store.project("p").await.expect("project");
                let kb = Kb {
                    store: &store,
                    project,
                };
                let written = kb
                    .prohibition_write(
                        &json!({ "title": "Do not kill by name", "strength": "block",
                                                "match": { "commands": ["taskkill /IM"] } }),
                    )
                    .await
                    .expect("prohibition");
                let rule = written["id"].as_str().unwrap().to_string();
                let thread = store
                    .start_session(Some(project), "t")
                    .await
                    .expect("thread");
                let other = store
                    .start_session(Some(project), "o")
                    .await
                    .expect("thread");
                store
                    .append(thread, vec![person("first")])
                    .await
                    .expect("append");
                let call = |command: &str| json!({ "command": command }).to_string();
                let check = |session: SessionId, command: String| {
                    let store = store.clone();
                    async move {
                        store
                            .check_in(
                                Some(project),
                                Some(session),
                                crate::shell::SHELL,
                                &command,
                                None,
                            )
                            .await
                            .expect("check")
                    }
                };
                let blocked = |decision: Decision| matches!(decision, Decision::Block(_));
                assert!(blocked(check(thread, call("taskkill /IM app.exe")).await));

                let relaxation = |scope: &str, session: Option<SessionId>| {
                    json!({ "prohibitionId": rule, "effect": "allowOnly", "scope": scope,
                            "allow": { "commands": ["taskkill /IM app.exe"] }, "by": "user-ui",
                            "thread_id": session.map(|s| s.0) })
                };
                kb.relaxation_add(&relaxation("request", Some(thread)))
                    .await
                    .expect("relax");
                assert!(!blocked(check(thread, call("taskkill /IM app.exe")).await));
                assert!(blocked(check(thread, call("taskkill /IM other.exe")).await));
                assert!(blocked(check(other, call("taskkill /IM app.exe")).await));
                store
                    .append(thread, vec![person("next")])
                    .await
                    .expect("append");
                assert!(blocked(check(thread, call("taskkill /IM app.exe")).await));

                kb.relaxation_add(&relaxation("session", Some(thread)))
                    .await
                    .expect("relax");
                assert!(!blocked(check(thread, call("taskkill /IM app.exe")).await));
                assert!(blocked(check(other, call("taskkill /IM app.exe")).await));

                let always = kb
                    .relaxation_add(&relaxation("always", None))
                    .await
                    .expect("relax");
                assert!(!blocked(check(other, call("taskkill /IM app.exe")).await));
                kb.relaxation_revoke(&json!({ "id": always["id"] }))
                    .await
                    .expect("revoke");
                assert!(blocked(check(other, call("taskkill /IM app.exe")).await));

                let listed = kb
                    .read(|db, project| prohibitions(db, project, true))
                    .await
                    .expect("list");
                let states: Vec<(Value, Value)> = listed[0]["relaxations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| (r["scope"].clone(), r["active"].clone()))
                    .collect();
                assert_eq!(
                    states,
                    [
                        (json!("request"), json!(false)),
                        (json!("session"), json!(true)),
                        (json!("always"), json!(false)),
                    ]
                );
                let events: Vec<String> = store
                    .events(NoteId(rule.parse().unwrap()))
                    .await
                    .expect("events")
                    .into_iter()
                    .map(|event| event.event)
                    .collect();
                assert!(events.contains(&"relaxed".to_string()), "{events:?}");
            });
    }
}
