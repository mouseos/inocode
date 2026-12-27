//! Threads made from another harness's conversations
//! (docs/evidence/harness-import.md): where each came from, so it is not
//! imported twice, and whether the person chose to have lessons and rules
//! drawn from it.

use std::collections::HashSet;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};

use crate::conversation::{Body, Message};
use crate::store::{
    encode, indexed_text, new_session_id, now, store_error, ProjectId, SessionId, Store,
};
use crate::ErrorInfo;

/// Whether lessons and rules are drawn from an imported thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extraction {
    /// Not asked yet: asked when the thread is first used.
    Undecided,
    Declined,
    Done,
}

impl Extraction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Undecided => "undecided",
            Self::Declined => "declined",
            Self::Done => "done",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "declined" => Self::Declined,
            "done" => Self::Done,
            _ => Self::Undecided,
        }
    }
}

/// Where an imported thread came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// The harness, as [`crate::import_history::Harness::id`] names it.
    pub source: String,
    /// The conversation's id there.
    pub origin: String,
    pub extraction: Extraction,
}

impl Store {
    /// A new thread in `project` titled `title`, holding `bodies`, recorded
    /// as imported from the conversation `origin` of `source`.
    pub async fn import_thread(
        &self,
        source: &str,
        origin: &str,
        project: Option<ProjectId>,
        title: &str,
        bodies: Vec<Body>,
    ) -> Result<SessionId, ErrorInfo> {
        let (source, origin, title) = (source.to_string(), origin.to_string(), title.to_string());
        let session = self
            .write(move |db| {
                let tx = db.transaction().map_err(store_error)?;
                let id = new_session_id(&tx)?;
                tx.execute(
                    "INSERT INTO sessions(id, project_id, title, created) VALUES (?1, ?2, ?3, ?4)",
                    params![id, project.map(|project| project.0), title, now()],
                )
                .map_err(store_error)?;
                tx.execute(
                    "INSERT INTO imports(session_id, source, origin, extraction, created)
                     VALUES (?1, ?2, ?3, 'undecided', ?4)",
                    params![id, source, origin, now()],
                )
                .map_err(store_error)?;
                tx.commit().map_err(store_error)?;
                Ok(SessionId(id))
            })
            .await?;
        let messages = bodies
            .into_iter()
            .enumerate()
            .map(|(index, body)| Message {
                id: format!("import-{index}"),
                body,
            })
            .collect();
        self.append(session, messages).await?;
        Ok(session)
    }

    pub(crate) async fn github_chats(&self) -> Result<Option<String>, ErrorInfo> {
        self.read(Duration::from_secs(30), |db| {
            db.query_row("SELECT state FROM github_chats", [], |row| row.get(0))
                .optional()
                .map_err(store_error)
        })
        .await
    }

    pub(crate) async fn set_github_chats(&self, state: String) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            db.execute(
                "INSERT INTO github_chats(id, state) VALUES (1, ?1)
                 ON CONFLICT(id) DO UPDATE SET state = ?1",
                [state],
            )
            .map(drop)
            .map_err(store_error)
        })
        .await
    }

    /// Adds `messages`, each with the time it was written, to `session`.
    pub(crate) async fn extend_thread(
        &self,
        session: SessionId,
        messages: Vec<(i64, Message)>,
    ) -> Result<(), ErrorInfo> {
        self.write(move |db| {
            let tx = db.transaction().map_err(store_error)?;
            let mut seq: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?1",
                    [session.0],
                    |row| row.get(0),
                )
                .map_err(store_error)?;
            for (created, message) in &messages {
                seq += 1;
                let (role, body) = encode(&tx, message)?;
                tx.execute(
                    "INSERT INTO messages(session_id, seq, role, body, text, created)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![session.0, seq, role, body, indexed_text(message), created],
                )
                .map_err(store_error)?;
            }
            tx.commit().map_err(store_error)
        })
        .await
    }

    /// The conversations imported so far, as `(source, origin)`.
    pub async fn imported(&self) -> Result<HashSet<(String, String)>, ErrorInfo> {
        self.read(Duration::from_secs(30), |db| {
            let mut statement = db
                .prepare_cached("SELECT source, origin FROM imports")
                .map_err(store_error)?;
            let rows = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }

    /// The threads imported from other harnesses, with the harness and the
    /// conversation each came from.
    pub async fn imported_threads(&self) -> Result<Vec<(SessionId, (String, String))>, ErrorInfo> {
        self.read(Duration::from_secs(30), |db| {
            let mut statement = db
                .prepare_cached("SELECT session_id, source, origin FROM imports")
                .map_err(store_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((SessionId(row.get(0)?), (row.get(1)?, row.get(2)?)))
                })
                .map_err(store_error)?;
            rows.collect::<Result<_, _>>().map_err(store_error)
        })
        .await
    }

    /// Where `session` was imported from; `None` for a thread made here.
    pub async fn import_of(&self, session: SessionId) -> Result<Option<Imported>, ErrorInfo> {
        self.read(Duration::from_secs(5), move |db| {
            db.query_row(
                "SELECT source, origin, extraction FROM imports WHERE session_id = ?1",
                [session.0],
                |row| {
                    Ok(Imported {
                        source: row.get(0)?,
                        origin: row.get(1)?,
                        extraction: Extraction::parse(&row.get::<_, String>(2)?),
                    })
                },
            )
            .optional()
            .map_err(store_error)
        })
        .await
    }

    /// Keeps the person's choice on drawing lessons and rules from the
    /// imported `session`; `false` when it was not imported.
    pub async fn set_extraction(
        &self,
        session: SessionId,
        extraction: Extraction,
    ) -> Result<bool, ErrorInfo> {
        self.write(move |db| {
            let changed = db
                .execute(
                    "UPDATE imports SET extraction = ?2 WHERE session_id = ?1",
                    params![session.0, extraction.as_str()],
                )
                .map_err(store_error)?;
            Ok(changed > 0)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Speaker;

    #[tokio::test]
    async fn an_imported_thread_keeps_where_it_came_from_and_the_choice_on_it() {
        let dir = crate::test_output::tempdir().expect("dir");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let body = Body::User {
            from: Speaker::Person,
            parts: vec!["hello".into()],
            images: Vec::new(),
        };
        let session = store
            .import_thread("codex", "c-1", None, "hello", vec![body.clone()])
            .await
            .expect("imported");
        let stored = store.since(session, 0, 10).await.expect("messages");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].message.body, body);
        assert_eq!(store.session_title(session).await.expect("title"), "hello");
        assert!(store
            .imported()
            .await
            .expect("imported")
            .contains(&("codex".to_string(), "c-1".to_string())));
        let imported = store
            .import_of(session)
            .await
            .expect("of")
            .expect("imported");
        assert_eq!(imported.extraction, Extraction::Undecided);
        assert!(store
            .set_extraction(session, Extraction::Declined)
            .await
            .expect("set"));
        assert_eq!(
            store.import_of(session).await.unwrap().unwrap().extraction,
            Extraction::Declined
        );
        assert!(store
            .import_thread("codex", "c-1", None, "again", Vec::new())
            .await
            .is_err());
        assert!(store.delete_session(session).await.expect("deleted"));
        assert!(store.imported().await.expect("imported").is_empty());
    }
}
