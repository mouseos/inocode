//! What the person marks on threads (read or unread, the section a thread
//! is in), the calls the reviewer refused, and emptying the memory
//! (docs/evidence/gui-thread-features.md).

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::store::{now, store_error, SessionId, Store};
use crate::ErrorInfo;

/// Whether a thread is unread: marked so, or with a reply after the place
/// it was read to.
pub(crate) fn unread(read_seq: i64, marked: bool, latest_reply: i64) -> bool {
    marked || latest_reply > read_seq
}

pub(crate) fn revision(read_seq: i64, marked: bool, latest_reply: i64) -> String {
    format!("{read_seq}.{}.{latest_reply}", u8::from(marked))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Section {
    pub section_id: i64,
    pub name: String,
}

/// A call the reviewer refused in a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Denial {
    pub denial_id: i64,
    pub tool: String,
    pub arguments: String,
    pub reason: String,
    pub created: i64,
    /// When the person allowed it after all.
    pub approved: Option<i64>,
}

fn unknown_thread() -> ErrorInfo {
    ErrorInfo::new("unknown_thread", "no thread has this id")
}

fn unknown_section(id: i64) -> ErrorInfo {
    ErrorInfo::new("unknown_section", format!("no section has the id {id}"))
}

fn denial_row(row: &rusqlite::Row) -> rusqlite::Result<Denial> {
    Ok(Denial {
        denial_id: row.get(0)?,
        tool: row.get(1)?,
        arguments: row.get(2)?,
        reason: row.get(3)?,
        created: row.get(4)?,
        approved: row.get(5)?,
    })
}

const DENIAL_SELECT: &str =
    "SELECT id, tool, arguments, reason, created, approved FROM review_denials";

impl Store {
    /// Marks `session` read up to its latest message, or unread. With
    /// `expected`, refused (`stale_revision`) unless that is the thread's
    /// revision as `thread/list` gives it. Gives the new revision.
    pub async fn mark_read(
        &self,
        session: SessionId,
        read: bool,
        expected: Option<String>,
    ) -> Result<String, ErrorInfo> {
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            let state = |tx: &rusqlite::Transaction| {
                tx.query_row(
                    "SELECT COALESCE(s.read_seq, 0), s.marked_unread,
                            COALESCE((SELECT MAX(seq) FROM messages
                                      WHERE session_id = s.id AND role = 'assistant'), 0),
                            COALESCE((SELECT MAX(seq) FROM messages WHERE session_id = s.id), 0)
                     FROM sessions s WHERE s.id = ?1",
                    [session.0],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, bool>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(store_error)?
                .ok_or_else(unknown_thread)
            };
            let (read_seq, marked, reply, latest) = state(&tx)?;
            if let Some(expected) = expected {
                if expected != revision(read_seq, marked, reply) {
                    return Err(ErrorInfo::new(
                        "stale_revision",
                        "the thread changed since its read state was listed",
                    ));
                }
            }
            match read {
                true => tx.execute(
                    "UPDATE sessions SET read_seq = ?1, marked_unread = 0 WHERE id = ?2",
                    params![latest, session.0],
                ),
                false => tx.execute(
                    "UPDATE sessions SET marked_unread = 1 WHERE id = ?1",
                    [session.0],
                ),
            }
            .map_err(store_error)?;
            let (read_seq, marked, reply, _) = state(&tx)?;
            tx.commit().map_err(store_error)?;
            Ok(revision(read_seq, marked, reply))
        })
        .await
    }

    pub async fn sections(&self) -> Result<Vec<Section>, ErrorInfo> {
        self.read(std::time::Duration::from_secs(5), |db| {
            let mut statement = db
                .prepare("SELECT id, name FROM sections ORDER BY id")
                .map_err(store_error)?;
            let sections = statement
                .query_map([], |row| {
                    Ok(Section {
                        section_id: row.get(0)?,
                        name: row.get(1)?,
                    })
                })
                .map_err(store_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(store_error)?;
            Ok(sections)
        })
        .await
    }

    pub async fn create_section(&self, name: &str) -> Result<Section, ErrorInfo> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(ErrorInfo::new("invalid_params", "a section needs a name"));
        }
        self.write(move |db| {
            db.execute(
                "INSERT INTO sections(name, created) VALUES (?1, ?2)",
                params![name, now()],
            )
            .map_err(store_error)?;
            Ok(Section {
                section_id: db.last_insert_rowid(),
                name,
            })
        })
        .await
    }

    /// Puts `session` in `section`, or in none.
    pub async fn move_to_section(
        &self,
        session: SessionId,
        section: Option<i64>,
    ) -> Result<Option<Section>, ErrorInfo> {
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            let found = match section {
                None => None,
                Some(id) => Some(
                    tx.query_row("SELECT name FROM sections WHERE id = ?1", [id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()
                    .map_err(store_error)?
                    .map(|name| Section {
                        section_id: id,
                        name,
                    })
                    .ok_or_else(|| unknown_section(id))?,
                ),
            };
            let moved = tx
                .execute(
                    "UPDATE sessions SET section_id = ?1 WHERE id = ?2",
                    params![section, session.0],
                )
                .map_err(store_error)?;
            if moved == 0 {
                return Err(unknown_thread());
            }
            tx.commit().map_err(store_error)?;
            Ok(found)
        })
        .await
    }

    /// Keeps a call the reviewer refused; gives its id.
    pub(crate) async fn add_denial(
        &self,
        session: SessionId,
        tool: &str,
        arguments: &str,
        reason: &str,
    ) -> Result<i64, ErrorInfo> {
        let (tool, arguments, reason) =
            (tool.to_string(), arguments.to_string(), reason.to_string());
        self.write(move |db| {
            db.execute(
                "INSERT INTO review_denials(session_id, tool, arguments, reason, created)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session.0, tool, arguments, reason, now()],
            )
            .map_err(store_error)?;
            Ok(db.last_insert_rowid())
        })
        .await
    }

    /// Whether the reviewer refused a call of `session` between the person's
    /// last two messages and the person has not allowed it: the last message
    /// was written after a refusal.
    pub(crate) async fn answered_a_denial(&self, session: SessionId) -> Result<bool, ErrorInfo> {
        let spoken = self.person_messages(session).await?;
        let [.., (_, before), (_, last)] = spoken[..] else {
            return Ok(false);
        };
        self.read(std::time::Duration::from_secs(5), move |db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_denials WHERE session_id = ?1
                 AND approved IS NULL AND created BETWEEN ?2 AND ?3)",
                params![session.0, before, last],
                |row| row.get(0),
            )
            .map_err(store_error)
        })
        .await
    }

    /// The refusal `id` of `session`, or with `None` its latest one not yet
    /// allowed.
    pub(crate) async fn denial(
        &self,
        session: SessionId,
        id: Option<i64>,
    ) -> Result<Option<Denial>, ErrorInfo> {
        self.read(std::time::Duration::from_secs(5), move |db| {
            match id {
                Some(id) => db.query_row(
                    &format!("{DENIAL_SELECT} WHERE session_id = ?1 AND id = ?2"),
                    params![session.0, id],
                    denial_row,
                ),
                None => db.query_row(
                    &format!(
                        "{DENIAL_SELECT} WHERE session_id = ?1 AND approved IS NULL
                         ORDER BY id DESC LIMIT 1"
                    ),
                    [session.0],
                    denial_row,
                ),
            }
            .optional()
            .map_err(store_error)
        })
        .await
    }

    /// Records that the person allowed refusal `id` after all; `false` when
    /// it already was.
    pub(crate) async fn approve_denial(&self, id: i64) -> Result<bool, ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "UPDATE review_denials SET approved = ?1 WHERE id = ?2 AND approved IS NULL",
                params![now(), id],
            )
            .map(|changed| changed == 1)
            .map_err(store_error)
        })
        .await
    }

    /// Deletes every lesson and method in every project and the shared
    /// ones, with their tags, links and events; gives how many went.
    pub async fn reset_memory(&self) -> Result<usize, ErrorInfo> {
        self.write(|db| {
            let tx = db.transaction().map_err(store_error)?;
            const GONE: &str = "SELECT id FROM notes WHERE kind IN ('lesson', 'procedure')";
            tx.execute(
                &format!("UPDATE notes SET superseded_by = NULL WHERE superseded_by IN ({GONE})"),
                [],
            )
            .map_err(store_error)?;
            for sql in [
                format!("DELETE FROM tags WHERE note_id IN ({GONE})"),
                format!("DELETE FROM links WHERE src IN ({GONE}) OR dst IN ({GONE})"),
                format!("DELETE FROM note_events WHERE note_id IN ({GONE})"),
                // The search index keeps its own copy of each note's text;
                // an external-content index is told which rows go.
                "INSERT INTO notes_fts(notes_fts, rowid, title, summary, keywords, condition, body, tags)
                 SELECT 'delete', id, title, summary, keywords, condition, body, tags
                 FROM notes WHERE kind IN ('lesson', 'procedure')"
                    .to_string(),
            ] {
                tx.execute(&sql, []).map_err(store_error)?;
            }
            let deleted = tx
                .execute("DELETE FROM notes WHERE kind IN ('lesson', 'procedure')", [])
                .map_err(store_error)?;
            tx.commit().map_err(store_error)?;
            Ok(deleted)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{AssistantPart, Body, Message, Origin, Speaker, StopReason};
    use crate::store::{NewNote, NoteKind, Source};
    use crate::ProviderKind;

    async fn store(dir: &tempfile::TempDir) -> Store {
        Store::open(dir.path().join("inocode.db"))
            .await
            .expect("open")
    }

    fn message(id: &str, assistant: bool) -> Message {
        let body = match assistant {
            true => Body::Assistant {
                origin: Origin {
                    format: ProviderKind::Anthropic,
                    model: "m".to_string(),
                },
                stop: StopReason::Completed,
                parts: vec![AssistantPart::Text {
                    text: "reply".to_string(),
                }],
            },
            false => Body::User {
                from: Speaker::Person,
                parts: vec!["ask".to_string()],
                images: Vec::new(),
            },
        };
        Message {
            id: id.to_string(),
            body,
        }
    }

    async fn summary(store: &Store, session: SessionId) -> crate::store_threads::ThreadSummary {
        store
            .session_summary(session)
            .await
            .expect("summary")
            .expect("thread")
    }

    #[tokio::test]
    async fn a_reply_makes_a_thread_unread_until_it_is_read() {
        let dir = crate::test_output::tempdir().unwrap();
        let store = store(&dir).await;
        let thread = store.start_session(None, "t").await.unwrap();
        assert!(!summary(&store, thread).await.unread);
        store
            .append(thread, vec![message("u", false), message("a", true)])
            .await
            .unwrap();
        let listed = summary(&store, thread).await;
        assert!(listed.unread);
        let stale = store
            .mark_read(thread, true, Some("9.9.9".to_string()))
            .await
            .unwrap_err();
        assert_eq!(stale.code, "stale_revision");
        let revision = store
            .mark_read(thread, true, Some(listed.read_revision))
            .await
            .unwrap();
        let listed = summary(&store, thread).await;
        assert!(!listed.unread);
        assert_eq!(listed.read_revision, revision);
        store.mark_read(thread, false, None).await.unwrap();
        assert!(summary(&store, thread).await.unread);
        let missing = store.mark_read(SessionId(999_999), true, None).await;
        assert_eq!(missing.unwrap_err().code, "unknown_thread");
    }

    #[tokio::test]
    async fn threads_move_between_sections() {
        let dir = crate::test_output::tempdir().unwrap();
        let store = store(&dir).await;
        let thread = store.start_session(None, "t").await.unwrap();
        assert_eq!(
            store.create_section("  ").await.unwrap_err().code,
            "invalid_params"
        );
        let pinned = store.create_section("Pinned").await.unwrap();
        assert_eq!(store.sections().await.unwrap(), vec![pinned.clone()]);
        let moved = store
            .move_to_section(thread, Some(pinned.section_id))
            .await
            .unwrap();
        assert_eq!(moved, Some(pinned.clone()));
        assert_eq!(
            summary(&store, thread).await.section,
            Some((pinned.section_id, "Pinned".to_string()))
        );
        let unknown = store
            .move_to_section(thread, Some(pinned.section_id + 1))
            .await;
        assert_eq!(unknown.unwrap_err().code, "unknown_section");
        assert_eq!(store.move_to_section(thread, None).await.unwrap(), None);
        assert_eq!(summary(&store, thread).await.section, None);
    }

    #[tokio::test]
    async fn a_refusal_is_allowed_once() {
        let dir = crate::test_output::tempdir().unwrap();
        let store = store(&dir).await;
        let thread = store.start_session(None, "t").await.unwrap();
        assert_eq!(store.denial(thread, None).await.unwrap(), None);
        let first = store
            .add_denial(thread, "shell", "{\"a\":1}", "no")
            .await
            .unwrap();
        let second = store
            .add_denial(thread, "shell", "{\"a\":2}", "no")
            .await
            .unwrap();
        let latest = store.denial(thread, None).await.unwrap().unwrap();
        assert_eq!(latest.denial_id, second);
        assert!(store.approve_denial(second).await.unwrap());
        assert!(!store.approve_denial(second).await.unwrap());
        let next = store.denial(thread, None).await.unwrap().unwrap();
        assert_eq!(next.denial_id, first);
        let other = store.start_session(None, "o").await.unwrap();
        assert_eq!(store.denial(other, Some(first)).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_message_after_a_refusal_answers_it_until_the_next_message() {
        let dir = crate::test_output::tempdir().unwrap();
        let store = store(&dir).await;
        let thread = store.start_session(None, "t").await.unwrap();
        let say = |text: &str| Message {
            id: text.to_string(),
            body: Body::User {
                from: Speaker::Person,
                parts: vec![text.to_string()],
                images: Vec::new(),
            },
        };
        let pause = || tokio::time::sleep(std::time::Duration::from_millis(5));
        store.append(thread, vec![say("clean up")]).await.unwrap();
        pause().await;
        let refused = store.add_denial(thread, "shell", "{}", "no").await.unwrap();
        assert!(!store.answered_a_denial(thread).await.unwrap());
        pause().await;
        store.append(thread, vec![say("do it")]).await.unwrap();
        assert!(store.answered_a_denial(thread).await.unwrap());
        store.approve_denial(refused).await.unwrap();
        assert!(!store.answered_a_denial(thread).await.unwrap());
        store.add_denial(thread, "shell", "{}", "no").await.unwrap();
        pause().await;
        store.append(thread, vec![say("go on")]).await.unwrap();
        assert!(store.answered_a_denial(thread).await.unwrap());
        pause().await;
        store.append(thread, vec![say("next")]).await.unwrap();
        assert!(!store.answered_a_denial(thread).await.unwrap());
    }

    #[tokio::test]
    async fn resetting_the_memory_keeps_other_notes() {
        let dir = crate::test_output::tempdir().unwrap();
        let store = store(&dir).await;
        let note = |kind, title: &str| NewNote {
            project: None,
            kind,
            title: title.to_string(),
            summary: String::new(),
            keywords: String::new(),
            condition: String::new(),
            body: String::new(),
            source: Source::Person,
            tags: vec!["kept".to_string()],
        };
        let lesson = store
            .add_note(note(NoteKind::Lesson, "lesson"))
            .await
            .unwrap();
        let method = store
            .add_note(note(NoteKind::Procedure, "method"))
            .await
            .unwrap();
        let fact = store
            .add_note(note(NoteKind::Knowledge, "fact"))
            .await
            .unwrap();
        store.link(fact, lesson, "related").await.unwrap();
        assert_eq!(store.reset_memory().await.unwrap(), 2);
        assert_eq!(store.note(lesson).await.unwrap(), None);
        assert_eq!(store.note(method).await.unwrap(), None);
        assert!(store.note(fact).await.unwrap().is_some());
    }
}
