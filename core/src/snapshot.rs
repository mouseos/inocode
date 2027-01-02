//! The files the model's `edit`, `edits` and `write` change, kept as they
//! were before the first change in each turn, so that they can be put back
//! (docs/evidence/file-snapshots.md). Files only a shell command or someone
//! else changed are not kept.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sha2::Digest;

use crate::store::{SessionId, Store};
use crate::ErrorInfo;

/// The turns of a thread whose files are kept; older ones are let go.
pub(crate) const TURNS_KEPT: i64 = 100;

/// How long the files of a thread are kept after the last one was.
pub(crate) const DAYS_KEPT: i64 = 30;

/// The files changed in one turn of a thread, kept the first time each is
/// changed.
pub struct FileHistory {
    session: SessionId,
    /// The number of the turn's first message.
    turn: i64,
    kept: std::sync::Mutex<HashSet<PathBuf>>,
}

impl FileHistory {
    pub(crate) fn new(session: SessionId, turn: i64) -> Self {
        Self {
            session,
            turn,
            kept: std::sync::Mutex::new(HashSet::new()),
        }
    }

    pub(crate) fn turn(&self) -> i64 {
        self.turn
    }

    /// Keeps `path` as it is now, or that it does not exist, unless it was
    /// kept already in this turn.
    pub(crate) async fn keep(&self, store: &Store, path: &Path) -> Result<(), String> {
        if self.kept.lock().is_ok_and(|kept| kept.contains(path)) {
            return Ok(());
        }
        let failed = |error: String| {
            format!(
                "Nothing was changed: {} could not be kept to be put back later: {error}",
                path.display()
            )
        };
        let blob = match std::fs::read(path) {
            Ok(bytes) => Some(save_blob(&blobs(store), &bytes).map_err(failed)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(failed(error.to_string())),
        };
        store
            .add_file_backup(
                self.session,
                self.turn,
                path.to_string_lossy().into_owned(),
                blob,
            )
            .await
            .map_err(|error| failed(error.message))?;
        if let Ok(mut kept) = self.kept.lock() {
            kept.insert(path.to_path_buf());
        }
        Ok(())
    }
}

/// Where the kept files are, each once, named by the SHA-256 of its bytes.
fn blobs(store: &Store) -> PathBuf {
    store.files_folder().join("file-history")
}

fn save_blob(folder: &Path, bytes: &[u8]) -> Result<String, String> {
    let name = format!("{:x}", sha2::Sha256::digest(bytes));
    let path = folder.join(&name);
    if path.exists() {
        return Ok(name);
    }
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    // Written whole under another name first, so a half-written file never
    // has the name of its bytes.
    let partial = folder.join(format!("{name}.partial"));
    std::fs::write(&partial, bytes).map_err(|error| error.to_string())?;
    std::fs::rename(&partial, &path).map_err(|error| error.to_string())?;
    Ok(name)
}

/// For each file kept in or after the turn `turn`, how it was the first
/// time it was kept then (`None`: it did not exist).
fn earliest(rows: &[(i64, String, Option<String>)]) -> Vec<(&str, Option<&str>)> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter(|(_, path, _)| seen.insert(path.as_str()))
        .map(|(_, path, blob)| (path.as_str(), blob.as_deref()))
        .collect()
}

/// Puts back each file kept in the turn `turn` or after it as it was the
/// first time it was kept: written again, or deleted when it did not exist.
/// Returns how many files were deleted.
pub(crate) async fn restore(
    store: &Store,
    session: SessionId,
    turn: i64,
) -> Result<usize, ErrorInfo> {
    let rows = store.file_backups(session, turn).await?;
    let folder = blobs(store);
    let failed = |path: &str, error: std::io::Error| {
        ErrorInfo::new("snapshot", format!("{path} was not put back: {error}"))
    };
    let mut removed = 0;
    for (path, blob) in earliest(&rows) {
        match blob {
            Some(blob) => {
                let bytes =
                    std::fs::read(folder.join(blob)).map_err(|error| failed(path, error))?;
                if let Some(parent) = Path::new(path).parent() {
                    std::fs::create_dir_all(parent).map_err(|error| failed(path, error))?;
                }
                std::fs::write(path, bytes).map_err(|error| failed(path, error))?;
            }
            None => match std::fs::remove_file(path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(failed(path, error)),
            },
        }
    }
    Ok(removed)
}

/// Lets go of the kept files of the turns of `session` beyond the latest
/// [`TURNS_KEPT`], and of every thread whose files were last kept more
/// than [`DAYS_KEPT`] days ago; the files no turn keeps any more are
/// deleted.
pub(crate) async fn trim(store: &Store, session: SessionId) -> Result<(), ErrorInfo> {
    let let_go = store
        .trim_file_backups(session, TURNS_KEPT, DAYS_KEPT * 24 * 60 * 60 * 1000)
        .await?;
    if !let_go {
        return Ok(());
    }
    let used = store.file_backup_blobs().await?;
    let Ok(entries) = std::fs::read_dir(blobs(store)) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !used.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// The most of a diff's text kept, in bytes; the rest is cut at a line's
/// end (docs/evidence/turn-diff.md).
pub(crate) const DIFF_TEXT_MAX: usize = 256 * 1024;

/// What changed in the files of a turn.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Diff {
    pub files: Vec<ChangedFile>,
    /// The unified diff, at most [`DIFF_TEXT_MAX`] bytes.
    pub text: String,
    /// Whether `text` was cut.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ChangedFile {
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub status: &'static str,
    /// Lines added and removed; `None` for a binary file.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

/// What changed in the files kept in the turn `turn`: from how each was
/// before the turn to how it was when a later turn kept it, or to how it is
/// now when none did. Paths under `folder` are shown relative to it.
pub(crate) async fn diff(
    store: &Store,
    session: SessionId,
    folder: &Path,
    turn: i64,
) -> Result<Diff, ErrorInfo> {
    let rows = store.file_backups(session, turn).await?;
    let mut later: HashMap<&str, Option<&str>> = HashMap::new();
    for (seq, path, blob) in &rows {
        if *seq > turn {
            later.entry(path.as_str()).or_insert(blob.as_deref());
        }
    }
    let kept = blobs(store);
    let mut changes = Vec::new();
    for (seq, path, before) in &rows {
        if *seq != turn {
            continue;
        }
        let before = before.as_ref().map(|blob| kept.join(blob));
        let after = match later.get(path.as_str()) {
            Some(blob) => blob.map(|blob| kept.join(blob)),
            None => Some(PathBuf::from(path)).filter(|path| path.is_file()),
        };
        let same = match (&before, &after) {
            (None, None) => true,
            (Some(a), Some(b)) => std::fs::read(a).ok() == std::fs::read(b).ok(),
            _ => false,
        };
        if !same {
            let shown = Path::new(path)
                .strip_prefix(folder)
                .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.clone());
            changes.push((shown, before, after));
        }
    }
    changes.sort_by(|a, b| a.0.cmp(&b.0));
    let mut files = Vec::new();
    let mut text = Vec::new();
    for (shown, before, after) in changes {
        let (added, removed, patch) =
            file_diff(&shown, before.as_deref(), after.as_deref()).await?;
        files.push(ChangedFile {
            path: shown,
            status: match (&before, &after) {
                (None, _) => "added",
                (_, None) => "deleted",
                _ => "modified",
            },
            added,
            removed,
        });
        text.extend_from_slice(&patch);
    }
    let truncated = text.len() > DIFF_TEXT_MAX;
    if truncated {
        let end = text[..DIFF_TEXT_MAX]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |line_end| line_end + 1);
        text.truncate(end);
    }
    Ok(Diff {
        files,
        text: String::from_utf8_lossy(&text).into_owned(),
        truncated,
    })
}

/// The lines added and removed (`None` for a binary file) and the patch,
/// with `shown` as its path, from `before` to `after` (`None`: no file).
async fn file_diff(
    shown: &str,
    before: Option<&Path>,
    after: Option<&Path>,
) -> Result<(Option<u64>, Option<u64>, Vec<u8>), ErrorInfo> {
    let side = |path: Option<&Path>| {
        path.map_or_else(
            || "/dev/null".to_string(),
            |path| path.display().to_string(),
        )
    };
    let (a, b) = (side(before), side(after));
    let counts = git_diff(&["--numstat", "--", &a, &b]).await?;
    let counts = String::from_utf8_lossy(&counts);
    let mut parts = counts.split('\t');
    let (added, removed) = (
        parts.next().and_then(|n| n.trim().parse().ok()),
        parts.next().and_then(|n| n.trim().parse().ok()),
    );
    let patch = git_diff(&["--", &a, &b]).await?;
    Ok((added, removed, relabel(&patch, shown)))
}

/// `git diff --no-index`, which ends with 1 when the files differ.
async fn git_diff(arguments: &[&str]) -> Result<Vec<u8>, ErrorInfo> {
    let output = tokio::process::Command::new("git")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.safecrlf=false",
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
        ])
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "nul" } else { "/dev/null" },
        )
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| ErrorInfo::new("snapshot", format!("git diff: {error}")))?;
    match output.status.code() {
        Some(0 | 1) => Ok(output.stdout),
        _ => Err(ErrorInfo::new(
            "snapshot",
            format!(
                "git diff: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        )),
    }
}

/// The patch's header lines name the kept copies; they are made to name
/// `shown` instead.
fn relabel(patch: &[u8], shown: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(patch.len());
    let mut in_header = true;
    for line in patch.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b"@@") {
            in_header = false;
        }
        let replaced = if !in_header {
            None
        } else if line.starts_with(b"diff --git ") {
            Some(format!("diff --git a/{shown} b/{shown}\n"))
        } else if line.starts_with(b"--- ") && !line.starts_with(b"--- /dev/null") {
            Some(format!("--- a/{shown}\n"))
        } else if line.starts_with(b"+++ ") && !line.starts_with(b"+++ /dev/null") {
            Some(format!("+++ b/{shown}\n"))
        } else if line.starts_with(b"Binary files ") {
            Some(format!("Binary files a/{shown} and b/{shown} differ\n"))
        } else {
            None
        };
        match replaced {
            Some(text) => out.extend_from_slice(text.as_bytes()),
            None => out.extend_from_slice(line),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn setup() -> (tempfile::TempDir, Store, SessionId, PathBuf) {
        let dir = crate::test_output::tempdir().expect("dir");
        let store = Store::open(dir.path().join("inocode.db"))
            .await
            .expect("store");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        let session = store.start_session(None, "t").await.expect("session");
        (dir, store, session, project)
    }

    fn message(text: &str) -> crate::conversation::Message {
        crate::conversation::Message {
            id: text.to_string(),
            body: crate::conversation::Body::User {
                from: crate::conversation::Speaker::Person,
                parts: vec![text.to_string()],
                images: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn the_kept_files_are_put_back_and_files_made_since_deleted() {
        let (_dir, store, session, project) = setup().await;
        std::fs::create_dir_all(project.join("src")).expect("src");
        let (kept, made) = (project.join("src/kept.txt"), project.join("src/new.txt"));
        std::fs::write(&kept, "before\r\n").expect("write");
        let turn = store.add_snapshot(session).await.expect("turn");
        let history = FileHistory::new(session, turn);
        history.keep(&store, &kept).await.expect("keep");
        std::fs::write(&kept, "after").expect("write");
        history.keep(&store, &kept).await.expect("keep again");
        std::fs::write(&kept, "after again").expect("write");
        history.keep(&store, &made).await.expect("keep");
        std::fs::write(&made, "new").expect("write");
        let untouched = project.join("by-shell.txt");
        std::fs::write(&untouched, "made by a shell").expect("write");

        let removed = restore(&store, session, turn).await.expect("restore");

        assert_eq!(removed, 1);
        assert_eq!(std::fs::read(&kept).expect("read"), b"before\r\n");
        assert!(!made.exists());
        assert!(untouched.exists(), "a file no tool changed is not touched");
    }

    #[tokio::test]
    async fn a_later_turn_puts_back_only_what_it_changed() {
        let (_dir, store, session, project) = setup().await;
        let file = project.join("a.txt");
        std::fs::write(&file, "one").expect("write");
        let first = store.add_snapshot(session).await.expect("turn");
        FileHistory::new(session, first)
            .keep(&store, &file)
            .await
            .expect("keep");
        std::fs::write(&file, "two").expect("write");
        store
            .append(session, vec![message("next")])
            .await
            .expect("message");
        let second = store.add_snapshot(session).await.expect("turn");
        assert!(second > first);
        FileHistory::new(session, second)
            .keep(&store, &file)
            .await
            .expect("keep");
        std::fs::write(&file, "three").expect("write");

        restore(&store, session, second).await.expect("restore");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "two");
        restore(&store, session, first).await.expect("restore");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "one");
    }

    #[tokio::test]
    async fn a_diff_lists_each_changed_file_and_cuts_a_long_text() {
        let (_dir, store, session, project) = setup().await;
        let (kept, gone, bin, long) = (
            project.join("kept.txt"),
            project.join("gone.txt"),
            project.join("new.bin"),
            project.join("long.txt"),
        );
        std::fs::write(&kept, "one\ntwo\n").expect("write");
        std::fs::write(&gone, "here\n").expect("write");
        let turn = store.add_snapshot(session).await.expect("turn");
        let history = FileHistory::new(session, turn);
        for path in [&kept, &gone, &bin] {
            history.keep(&store, path).await.expect("keep");
        }
        assert_eq!(
            diff(&store, session, &project, turn)
                .await
                .expect("diff")
                .files,
            []
        );

        std::fs::write(&kept, "one\nthree\n").expect("write");
        std::fs::remove_file(&gone).expect("remove");
        std::fs::write(&bin, [0u8, 1, 2]).expect("write");
        let changed = diff(&store, session, &project, turn).await.expect("diff");
        let summary: Vec<_> = changed
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.status, file.added, file.removed))
            .collect();
        assert_eq!(
            summary,
            [
                ("gone.txt", "deleted", Some(0), Some(1)),
                ("kept.txt", "modified", Some(1), Some(1)),
                ("new.bin", "added", None, None),
            ]
        );
        assert!(
            changed.text.contains("--- a/kept.txt\n+++ b/kept.txt\n"),
            "{}",
            changed.text
        );
        assert!(changed.text.contains("-two\n+three\n"), "{}", changed.text);
        assert!(!changed.truncated);

        history.keep(&store, &long).await.expect("keep");
        std::fs::write(&long, "line\n".repeat(DIFF_TEXT_MAX / 4)).expect("write");
        let cut = diff(&store, session, &project, turn).await.expect("diff");
        assert!(cut.truncated);
        assert!(cut.text.len() <= DIFF_TEXT_MAX && cut.text.ends_with('\n'));
    }

    #[tokio::test]
    async fn files_with_the_same_bytes_are_kept_once() {
        let (_dir, store, session, project) = setup().await;
        let (a, b) = (project.join("a.txt"), project.join("b.txt"));
        std::fs::write(&a, "same").expect("write");
        std::fs::write(&b, "same").expect("write");
        let turn = store.add_snapshot(session).await.expect("turn");
        let history = FileHistory::new(session, turn);
        history.keep(&store, &a).await.expect("keep");
        history.keep(&store, &b).await.expect("keep");
        let count = std::fs::read_dir(blobs(&store)).expect("blobs").count();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn turns_beyond_the_latest_hundred_are_let_go_with_their_files() {
        let (_dir, store, session, project) = setup().await;
        let file = project.join("a.txt");
        let mut turns = Vec::new();
        for n in 0..=TURNS_KEPT {
            std::fs::write(&file, format!("version {n}")).expect("write");
            let turn = store.add_snapshot(session).await.expect("turn");
            FileHistory::new(session, turn)
                .keep(&store, &file)
                .await
                .expect("keep");
            store
                .append(session, vec![message("go on")])
                .await
                .expect("message");
            turns.push(turn);
        }
        trim(&store, session).await.expect("trim");
        assert!(
            store
                .file_backups(session, turns[0])
                .await
                .expect("rows")
                .len() as i64
                == TURNS_KEPT
        );
        let blob = format!("{:x}", sha2::Sha256::digest(b"version 0"));
        assert!(!blobs(&store).join(blob).exists());
        let kept = format!("{:x}", sha2::Sha256::digest(b"version 1"));
        assert!(blobs(&store).join(kept).exists());
    }
}
