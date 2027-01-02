//! The project's files that go missing during a turn, however they were
//! removed: before the first call that can remove files, each file gets a
//! second name (a hard link) outside the project, so its contents outlive
//! its removal and take no space while it is still there. Design and
//! limits: docs/evidence/gone-files.md.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::Digest;

use crate::conversation::ToolSpec;
use crate::store::{SessionId, Store};
use crate::ErrorInfo;

pub(crate) const PUT_BACK: &str = "put_back";

/// More files than this are not linked at the start of a turn's first
/// call, nor are they when it takes longer than [`TAKE_TIME`].
const FILES: usize = 50_000;
const TAKE_TIME: Duration = Duration::from_secs(10);
/// The folder for the links on a drive other than the store's.
const BASE: &str = ".inocode-kept";
/// How long a folder of links that nothing names is left alone: it may
/// belong to a turn that another process runs.
const STRAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Files named to the model and the person; the rest is counted.
const NAMED: usize = 20;
const LISTED: usize = 200;

/// The folders of links of the turns this process runs.
static LIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

/// A file that is no longer where it was.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Gone {
    /// Relative to the project folder, with `/`.
    pub path: String,
    pub size: u64,
}

/// The files of a project as they were before a turn's first call that can
/// remove files.
#[derive(Debug, Clone)]
pub(crate) struct Kept {
    root: PathBuf,
    /// Holds the links, each under its path relative to `root`.
    folder: PathBuf,
    /// The size of each file.
    files: Arc<BTreeMap<PathBuf, u64>>,
}

/// The folders under `root` that `.gitignore` does not exclude. `.git` is
/// left out: git replaces its own files all the time.
fn folders(root: &Path) -> impl Iterator<Item = PathBuf> {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .git_global(false)
        .ignore(false)
        .follow_links(false)
        .filter_entry(|entry| {
            entry.file_name() != ".git" && entry.file_type().is_some_and(|kind| kind.is_dir())
        })
        .build()
        .flatten()
        .map(ignore::DirEntry::into_path)
}

/// Every file directly in those folders, also one that `.gitignore` names,
/// such as `.env`. `None` when there are too many or it takes too long.
fn files(root: &Path, started: Instant) -> Option<BTreeMap<PathBuf, u64>> {
    let mut found = BTreeMap::new();
    for folder in folders(root) {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let path = entry.path();
            if let Ok(relative) = path.strip_prefix(root) {
                let size = entry.metadata().map_or(0, |metadata| metadata.len());
                found.insert(relative.to_path_buf(), size);
            }
        }
        if found.len() > FILES || started.elapsed() > TAKE_TIME {
            return None;
        }
    }
    Some(found)
}

/// Where the links of a project may go: links work only within one drive.
fn bases(store_files: &Path, root: &Path) -> Vec<PathBuf> {
    // Another database must not take this one's links for strays.
    let whose = format!(
        "{:x}",
        sha2::Sha256::digest(store_files.to_string_lossy().as_bytes())
    );
    let top = root.ancestors().last().unwrap_or(root);
    let mut bases = vec![store_files.join("gone")];
    for folder in [Some(top), root.parent()].into_iter().flatten() {
        bases.push(folder.join(BASE).join(&whose[..12]));
    }
    // A command that empties the project must not reach the links.
    bases.retain(|base| !base.starts_with(root));
    bases
}

impl Kept {
    /// Links every file of `root`; `named` are the links still needed from
    /// earlier turns. Says why when the files cannot be kept.
    fn take(
        store_files: &Path,
        root: &Path,
        turn: &str,
        named: &HashSet<PathBuf>,
    ) -> Result<Self, String> {
        let started = Instant::now();
        let found = files(root, started)
            .ok_or_else(|| format!("the project folder has more than {FILES} files"))?;
        let mut why = "no folder on its drive can hold them".to_string();
        for base in bases(store_files, root) {
            let folder = base.join(turn);
            let linked = link_all(root, &folder, &found, started);
            match linked {
                Ok(()) => {
                    if let Ok(mut live) = LIVE.lock() {
                        live.insert(folder.clone());
                    }
                    sweep(&base, named);
                    return Ok(Self {
                        root: root.to_path_buf(),
                        folder,
                        files: Arc::new(found),
                    });
                }
                Err(error) => {
                    why = error;
                    let _ = std::fs::remove_dir_all(&folder);
                    // Only an empty folder made for this attempt goes.
                    let _ = std::fs::remove_dir(&base);
                    let _ = base.parent().map(std::fs::remove_dir);
                }
            }
        }
        Err(why)
    }

    /// The files that are gone: no longer at their place, nor moved or
    /// copied to another place in the project.
    fn gone(&self) -> Vec<Gone> {
        let now = files(&self.root, Instant::now());
        let missing: Vec<(&PathBuf, u64)> = self
            .files
            .iter()
            .filter(|(path, _)| now.as_ref().is_none_or(|now| !now.contains_key(*path)))
            .filter(|(path, _)| !self.root.join(path).exists())
            .map(|(path, size)| (path, *size))
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }
        let mut new: HashMap<u64, Vec<PathBuf>> = HashMap::new();
        for (path, size) in now.unwrap_or_default() {
            if !self.files.contains_key(&path) {
                new.entry(size).or_default().push(self.root.join(path));
            }
        }
        // By identity first, so that a copy is not taken for a file that
        // another new path really is.
        let mut places: HashMap<FileId, usize> = HashMap::new();
        for path in new.values().flatten() {
            if let Some(id) = file_id(path) {
                *places.entry(id).or_default() += 1;
            }
        }
        let rest: Vec<(&PathBuf, u64)> = missing
            .into_iter()
            .filter(|(path, _)| {
                file_id(&self.folder.join(path)).is_none_or(|id| !places.contains_key(&id))
            })
            .collect();
        rest.into_iter()
            .filter(|(path, size)| {
                let Some(candidates) = new.get_mut(size) else {
                    return true;
                };
                let link = self.folder.join(path);
                match candidates.iter().position(|new| same_bytes(&link, new)) {
                    Some(at) => {
                        candidates.swap_remove(at);
                        false
                    }
                    None => true,
                }
            })
            .map(|(path, size)| Gone {
                path: shown(path),
                size,
            })
            .collect()
    }

    /// Lets go of the links except those of the files in `gone`.
    fn settle(&self, gone: &[Gone]) {
        if let Ok(mut live) = LIVE.lock() {
            live.remove(&self.folder);
        }
        if gone.is_empty() {
            let _ = std::fs::remove_dir_all(&self.folder);
            remove_empty(self.folder.parent());
            return;
        }
        let needed: HashSet<PathBuf> = gone
            .iter()
            .map(|gone| self.folder.join(&gone.path))
            .collect();
        clear(&self.folder, &needed);
    }

    /// The stored records that let `gone` be put back: each place and its
    /// link.
    fn records(&self, gone: &[Gone]) -> Vec<(String, String)> {
        gone.iter()
            .map(|gone| {
                let text = |folder: &Path| folder.join(&gone.path).to_string_lossy().into_owned();
                (text(&self.root), text(&self.folder))
            })
            .collect()
    }
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn link_all(
    root: &Path,
    folder: &Path,
    found: &BTreeMap<PathBuf, u64>,
    started: Instant,
) -> Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let mut last = PathBuf::new();
    for path in found.keys() {
        let to = folder.join(path);
        if let Some(parent) = to.parent().filter(|parent| **parent != last) {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            last = parent.to_path_buf();
        }
        match std::fs::hard_link(root.join(path), &to) {
            Ok(()) => {}
            // Gone since it was listed.
            Err(_) if !root.join(path).exists() => {}
            Err(error) => return Err(format!("{}: {error}", shown(path))),
        }
        if started.elapsed() > TAKE_TIME {
            return Err("keeping its files takes too long".into());
        }
    }
    Ok(())
}

/// Deletes the links under `folder` that are not `needed`, and the folders
/// that are then empty.
fn clear(folder: &Path, needed: &HashSet<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            clear(&path, needed);
        } else if !needed.contains(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = std::fs::remove_dir(folder);
}

/// Deletes the folders from `folder` up to the base while they are empty.
fn remove_empty(folder: Option<&Path>) {
    let mut next = folder;
    for _ in 0..2 {
        match next {
            Some(folder) if std::fs::remove_dir(folder).is_ok() => next = folder.parent(),
            _ => return,
        }
    }
}

/// Lets go of what ended turns left under `base` and nothing names.
fn sweep(base: &Path, named: &HashSet<PathBuf>) {
    for entry in std::fs::read_dir(base).into_iter().flatten().flatten() {
        let folder = entry.path();
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > STRAY));
        let live = LIVE.lock().map_or(true, |live| live.contains(&folder));
        if old && !live {
            clear(&folder, named);
        }
    }
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let (mut a, mut b) = (std::io::BufReader::new(a), std::io::BufReader::new(b));
    let (mut left, mut right) = (vec![0; 64 * 1024], vec![0; 64 * 1024]);
    loop {
        let Ok(read) = a.read(&mut left) else {
            return false;
        };
        if read == 0 {
            return matches!(b.read(&mut right[..1]), Ok(0));
        }
        if b.read_exact(&mut right[..read]).is_err() || left[..read] != right[..read] {
            return false;
        }
    }
}

type FileId = (u64, u64);

/// What stays the same when a file is moved on its drive.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).ok()?;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: the structure is plain data, filled by the call, and the
    // handle is open for the length of the call.
    let information = unsafe {
        let mut information: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(file.as_raw_handle(), &mut information) == 0 {
            return None;
        }
        information
    };
    Some((
        u64::from(information.dwVolumeSerialNumber),
        u64::from(information.nFileIndexHigh) << 32 | u64::from(information.nFileIndexLow),
    ))
}

/// Watches a turn's project folder for files that go missing.
pub(crate) struct Watch {
    session: SessionId,
    turn: i64,
    root: PathBuf,
    kept: Option<Kept>,
    /// Keeping failed once; it is not tried again in the turn.
    failed: bool,
    told: BTreeSet<String>,
    gone: Vec<Gone>,
}

impl Watch {
    pub(crate) fn new(session: SessionId, turn: i64, root: PathBuf) -> Self {
        Self {
            session,
            turn,
            root,
            kept: None,
            failed: false,
            told: BTreeSet::new(),
            gone: Vec::new(),
        }
    }

    /// The files gone at the last look.
    pub(crate) fn gone(&self) -> &[Gone] {
        &self.gone
    }

    /// Keeps the files before a call that can remove some, once in a turn.
    /// Says why when they cannot be kept.
    pub(crate) async fn before(&mut self, store: &Store) -> Result<(), String> {
        if self.kept.is_some() || self.failed {
            return Ok(());
        }
        self.failed = true;
        let named: HashSet<PathBuf> = store
            .kept_gone_files()
            .await
            .map_err(|error| error.message)?;
        let (files, root) = (store.files_folder(), self.root.clone());
        // A rewind gives a turn's number out again, so the time tells them apart.
        let turn = format!("{}-{}-{}", self.session.0, self.turn, crate::store::now());
        let taken =
            tokio::task::spawn_blocking(move || Kept::take(&files, &root, &turn, &named)).await;
        self.kept = Some(taken.map_err(|error| error.to_string())??);
        self.failed = false;
        Ok(())
    }

    async fn look(&mut self, store: &Store) -> Result<(), String> {
        let Some(kept) = self.kept.clone() else {
            return Ok(());
        };
        let records = kept.clone();
        let gone = tokio::task::spawn_blocking(move || kept.gone())
            .await
            .map_err(|error| error.to_string())?;
        if gone != self.gone {
            let back: Vec<Gone> = self
                .gone
                .iter()
                .filter(|before| !gone.contains(before))
                .cloned()
                .collect();
            let back = records.records(&back).into_iter().map(|(_, kept)| kept);
            store
                .set_gone_files(
                    self.session,
                    self.turn,
                    records.records(&gone),
                    back.collect(),
                )
                .await
                .map_err(|error| error.message)?;
            self.gone = gone;
        }
        Ok(())
    }

    /// What the model is told after a call when files went missing that it
    /// was not told of before.
    pub(crate) async fn after(&mut self, store: &Store) -> Result<Option<String>, String> {
        self.look(store).await?;
        let new: Vec<&Gone> = self
            .gone
            .iter()
            .filter(|gone| !self.told.contains(&gone.path))
            .collect();
        if new.is_empty() {
            return Ok(None);
        }
        let text = format!(
            "{} that were in the project folder when this turn started are gone from it: {}. \
             inocode kept them. If the person did not ask for them to go, call the put_back tool \
             now and say what happened. If the person did, go on; their disk space is freed when \
             the person lets the kept files go.",
            counted(new.len()),
            names(&new)
        );
        self.told.extend(new.iter().map(|gone| gone.path.clone()));
        Ok(Some(text))
    }

    /// Puts files back at the model's call: those named, or all.
    pub(crate) async fn put_back(
        &mut self,
        store: &Store,
        arguments: &str,
    ) -> Result<String, String> {
        #[derive(serde::Deserialize)]
        struct Arguments {
            paths: Option<Vec<String>>,
        }
        let Arguments { paths } = serde_json::from_str(arguments)
            .map_err(|error| format!("invalid arguments: {error}"))?;
        self.look(store).await?;
        let Some(kept) = &self.kept else {
            return Err("no file is gone".into());
        };
        let wanted: Vec<String> = match paths {
            Some(paths) => paths.iter().map(|path| path.replace('\\', "/")).collect(),
            None => self.gone.iter().map(|gone| gone.path.clone()).collect(),
        };
        if let Some(unknown) = wanted
            .iter()
            .find(|path| !self.gone.iter().any(|gone| gone.path == **path))
        {
            return Err(format!("{unknown} is not one of the files that are gone"));
        }
        let pairs: Vec<(PathBuf, PathBuf)> = wanted
            .iter()
            .map(|path| (kept.folder.join(path), kept.root.join(path)))
            .collect();
        for (link, place) in &pairs {
            put(link, place, false).map_err(|error| format!("{}: {error}", place.display()))?;
        }
        self.look(store).await?;
        // A file that goes missing again is told again.
        for path in &wanted {
            self.told.remove(path);
        }
        Ok(format!("Put back {}.", counted(wanted.len())))
    }

    /// Ends the watch with the turn: the files still gone, and lets go of
    /// what is kept of the others.
    pub(crate) async fn finish(&mut self, store: &Store) -> Result<Option<Value>, String> {
        let looked = self.look(store).await;
        let Some(kept) = self.kept.take() else {
            return looked.map(|()| None);
        };
        let gone = std::mem::take(&mut self.gone);
        let left = gone.clone();
        let settled = tokio::task::spawn_blocking(move || kept.settle(&left)).await;
        looked?;
        settled.map_err(|error| error.to_string())?;
        Ok((!gone.is_empty()).then(|| report(self.turn, &gone)))
    }
}

fn counted(files: usize) -> String {
    match files {
        1 => "1 file".into(),
        files => format!("{files} files"),
    }
}

fn names(gone: &[&Gone]) -> String {
    let named: Vec<&str> = gone
        .iter()
        .take(NAMED)
        .map(|gone| gone.path.as_str())
        .collect();
    match gone.len().saturating_sub(NAMED) {
        0 => named.join(", "),
        more => format!("{} and {more} more", named.join(", ")),
    }
}

/// The files gone in a turn as screens get them.
fn report(turn: i64, gone: &[Gone]) -> Value {
    json!({
        "seq": turn,
        "count": gone.len(),
        "bytes": gone.iter().map(|gone| gone.size).sum::<u64>(),
        "files": &gone[..gone.len().min(LISTED)],
    })
}

/// Offered only while files are gone.
pub(crate) fn spec() -> ToolSpec {
    ToolSpec {
        name: PUT_BACK.into(),
        description: "Put back files that went missing from the project folder in this turn, \
            from what inocode kept of them: those named in paths, relative to the project \
            folder, or all of them without paths."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {"paths": {"type": "array", "items": {"type": "string"}}}
        }),
    }
}

/// Puts the kept file at its place, where nothing may be. `move_it` gives
/// the link up for it.
fn put(link: &Path, place: &Path, move_it: bool) -> std::io::Result<()> {
    if let Some(parent) = place.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Linking, unlike renaming, never replaces a file that is there.
    std::fs::hard_link(link, place)?;
    if move_it {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

/// What the person does with the files gone in a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoneAction {
    PutBack,
    LetGo,
}

/// The files of `thread` that are gone and kept, by turn; `until` is the
/// last message of the turn.
pub(crate) async fn list(
    store: &Store,
    thread: SessionId,
    root: &Path,
) -> Result<Vec<Value>, ErrorInfo> {
    let rows = store.gone_files(thread).await?;
    let root = root.to_path_buf();
    let turns = tokio::task::spawn_blocking(move || {
        let mut turns: BTreeMap<(i64, Option<i64>), Vec<Gone>> = BTreeMap::new();
        for row in rows {
            let Ok(metadata) = std::fs::metadata(&row.kept) else {
                continue;
            };
            let place = PathBuf::from(row.path);
            if !place.exists() {
                turns
                    .entry((row.turn, row.next_turn))
                    .or_default()
                    .push(Gone {
                        path: shown(place.strip_prefix(&root).unwrap_or(&place)),
                        size: metadata.len(),
                    });
            }
        }
        turns
    })
    .await
    .map_err(failed)?;
    Ok(turns
        .iter()
        .map(|((turn, next), gone)| {
            let mut turn = report(*turn, gone);
            turn["until"] = json!(next.map(|next| next - 1));
            turn
        })
        .collect())
}

fn failed(error: impl std::fmt::Display) -> ErrorInfo {
    ErrorInfo::new("gone_files", error.to_string())
}

/// Puts back or lets go of the files gone in the turns `turns` of `thread`.
/// A file whose place is taken again is left kept.
pub(crate) async fn act(
    store: &Store,
    thread: SessionId,
    turns: std::ops::RangeInclusive<i64>,
    action: GoneAction,
) -> Result<Value, ErrorInfo> {
    let rows = store.gone_files(thread).await?;
    let (done, not_done) = tokio::task::spawn_blocking(move || {
        let mut done = Vec::new();
        let mut not_done = Vec::new();
        for row in rows {
            let (place, link) = (PathBuf::from(row.path), PathBuf::from(&row.kept));
            if !turns.contains(&row.turn) || !link.exists() {
                continue;
            }
            let result = match action {
                GoneAction::PutBack => put(&link, &place, true),
                GoneAction::LetGo => std::fs::remove_file(&link),
            };
            match result {
                Ok(()) => {
                    let mut folder = link.parent();
                    while let Some(empty) = folder.filter(|f| std::fs::remove_dir(f).is_ok()) {
                        folder = empty.parent();
                    }
                    done.push(row.kept);
                }
                Err(error) => not_done.push(format!("{}: {error}", place.display())),
            }
        }
        (done, not_done)
    })
    .await
    .map_err(failed)?;
    let count = done.len();
    store.set_gone_files(thread, 0, Vec::new(), done).await?;
    let key = match action {
        GoneAction::PutBack => "put_back",
        GoneAction::LetGo => "let_go",
    };
    Ok(json!({ "thread_id": thread.0, key: count, "failed": not_done }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn paths(gone: &[Gone]) -> Vec<&str> {
        gone.iter().map(|gone| gone.path.as_str()).collect()
    }

    #[test]
    fn a_removed_file_is_gone_and_a_moved_copied_or_rewritten_one_is_not() {
        let base = crate::test_output::tempdir().unwrap();
        let root = base.path().join("project");
        for (path, text) in [
            ("a.png", "a"),
            ("twin1.png", "twin"),
            ("twin2.png", "twin"),
            ("moved.png", "moved"),
            ("copied.png", "copied"),
            ("rewritten.txt", "old"),
            (".env", "KEY"),
            ("target/out.bin", "built"),
            (".gitignore", ".env\ntarget/\n"),
        ] {
            write(&root, path, text);
        }
        let kept = Kept::take(&base.path().join("store"), &root, "1-1", &HashSet::new()).unwrap();
        assert!(kept.gone().is_empty());
        for path in [
            "a.png",
            "twin2.png",
            ".env",
            "target/out.bin",
            "rewritten.txt",
        ] {
            std::fs::remove_file(root.join(path)).unwrap();
        }
        write(&root, "rewritten.txt", "new");
        std::fs::create_dir(root.join("sorted")).unwrap();
        std::fs::rename(root.join("moved.png"), root.join("sorted/m.png")).unwrap();
        std::fs::copy(root.join("copied.png"), root.join("sorted/c.png")).unwrap();
        std::fs::remove_file(root.join("copied.png")).unwrap();
        let gone = kept.gone();
        assert_eq!(paths(&gone), [".env", "a.png", "twin2.png"]);

        kept.settle(&gone);
        assert!(!kept.folder.join("moved.png").exists());
        put(&kept.folder.join("a.png"), &root.join("a.png"), true).unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.png")).unwrap(), "a");
        // A file made at the place since is not replaced.
        write(&root, ".env", "MINE");
        assert!(put(&kept.folder.join(".env"), &root.join(".env"), true).is_err());
        assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "MINE");
    }

    #[test]
    fn a_read_only_file_stays_as_it_is_when_its_link_goes() {
        let base = crate::test_output::tempdir().unwrap();
        let root = base.path().join("project");
        write(&root, "sub/fixed.txt", "x");
        let file = root.join("sub/fixed.txt");
        let was = std::fs::metadata(&file).unwrap().permissions();
        let mut fixed = was.clone();
        fixed.set_readonly(true);
        std::fs::set_permissions(&file, fixed).unwrap();
        let kept = Kept::take(&base.path().join("store"), &root, "1-1", &HashSet::new()).unwrap();
        kept.settle(&[]);
        assert!(!kept.folder.exists());
        assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
        std::fs::set_permissions(&file, was).unwrap();
    }

    #[test]
    fn the_links_are_never_inside_the_project() {
        let root = Path::new(if cfg!(windows) { "D:\\work" } else { "/work" });
        assert!(!bases(&root.join("home"), root)
            .iter()
            .any(|base| base.starts_with(root)));
    }

    #[test]
    fn what_ended_turns_left_is_cleared_unless_it_is_named() {
        let base = crate::test_output::tempdir().unwrap();
        let folder = base.path().join("1-1");
        write(&folder, "sub/needed.txt", "x");
        write(&folder, "sub/other.txt", "x");
        write(&folder, "gone/other.txt", "x");
        let needed = HashSet::from([folder.join("sub/needed.txt")]);
        // Too young to be a stray.
        sweep(base.path(), &needed);
        assert!(folder.join("gone/other.txt").exists());
        clear(&folder, &needed);
        assert!(folder.join("sub/needed.txt").exists());
        assert!(!folder.join("sub/other.txt").exists() && !folder.join("gone").exists());
    }
}
