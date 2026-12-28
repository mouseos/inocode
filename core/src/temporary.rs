//! Clears the threads' temporary folders, which commands get as TMP: what
//! has not changed for [`KEPT`] is deleted, except in a thread that is at
//! work. Design and approval: docs/evidence/temporary-files.md.

use std::fs::Metadata;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::store::SessionId;

/// How long an entry of a temporary folder stays after its last change.
const KEPT: Duration = Duration::from_secs(3 * 24 * 60 * 60);

/// Deletes the old entries of every thread's temporary folder under `logs`,
/// except for the threads `busy` names. What could not be read or deleted is
/// returned, each with why.
pub(crate) fn clear(logs: &Path, now: SystemTime, busy: impl Fn(SessionId) -> bool) -> Vec<String> {
    let Some(before) = now.checked_sub(KEPT) else {
        return Vec::new();
    };
    let mut failed = Vec::new();
    for thread in std::fs::read_dir(logs).into_iter().flatten().flatten() {
        let Some(session) = thread
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("thread-"))
            .and_then(|id| id.parse().ok())
            .map(SessionId)
        else {
            continue;
        };
        let folder = thread.path().join("tmp");
        // A link in the folder's place would lead to files of the person.
        if ![thread.path(), folder.clone()]
            .iter()
            .all(|path| path.symlink_metadata().is_ok_and(|found| found.is_dir()))
        {
            continue;
        }
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let done = match changed_since(&path, before) {
                Ok(true) => Ok(()),
                Ok(false) if busy(session) => Ok(()),
                Ok(false) => remove(&path),
                Err(error) => Err(error),
            };
            match done {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    failed.push(format!("{}: {error}", path.display()));
                }
                _ => {}
            }
        }
    }
    failed
}

/// Whether `path`, or anything below it, changed at `time` or later. Links
/// are not followed.
fn changed_since(path: &Path, time: SystemTime) -> std::io::Result<bool> {
    let found = path.symlink_metadata()?;
    if last_change(&found)? >= time {
        return Ok(true);
    }
    if found.is_dir() {
        for entry in std::fs::read_dir(path)? {
            if changed_since(&entry?.path(), time)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// When the entry was last written or put where it is: a copied or unpacked
/// file can carry an old modification time.
fn last_change(found: &Metadata) -> std::io::Result<SystemTime> {
    let modified = found.modified()?;
    #[cfg(unix)]
    let placed = {
        use std::os::unix::fs::MetadataExt;
        SystemTime::UNIX_EPOCH + Duration::from_secs(found.ctime().try_into().unwrap_or(0))
    };
    #[cfg(not(unix))]
    let placed = found.created()?;
    Ok(modified.max(placed))
}

fn remove(path: &Path) -> std::io::Result<()> {
    let found = path.symlink_metadata()?;
    if found.is_dir() {
        return std::fs::remove_dir_all(path);
    }
    // Windows removes a link to a folder as a folder.
    std::fs::remove_file(path).or_else(|error| match found.is_symlink() {
        true => std::fs::remove_dir(path),
        false => Err(error),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_old_entries_of_idle_threads_are_deleted() {
        let dir = crate::test_output::tempdir().expect("dir");
        let logs = dir.path().join("logs");
        let temp = |thread: &str| logs.join(thread).join("tmp");
        for thread in ["thread-1", "thread-2", "other"] {
            std::fs::create_dir_all(temp(thread).join("work")).expect("folder");
            std::fs::write(temp(thread).join("work").join("a.bin"), "x").expect("file");
            std::fs::write(temp(thread).join("b.txt"), "x").expect("file");
        }
        let log = logs.join("thread-1").join("1.log");
        std::fs::write(&log, "x").expect("log");
        let count = |thread: &str| std::fs::read_dir(temp(thread)).expect("tmp").count();
        let busy = |session: SessionId| session == SessionId(2);

        let soon = SystemTime::now() + KEPT / 2;
        assert_eq!(clear(&logs, soon, busy), Vec::<String>::new());
        assert_eq!(count("thread-1"), 2);

        let later = SystemTime::now() + KEPT + Duration::from_secs(60);
        assert_eq!(clear(&logs, later, busy), Vec::<String>::new());
        assert_eq!(count("thread-1"), 0);
        assert_eq!(count("thread-2"), 2);
        assert_eq!(count("other"), 2);
        assert!(log.exists());
    }

    #[test]
    fn a_folder_stays_while_something_in_it_is_new() {
        let dir = crate::test_output::tempdir().expect("dir");
        let deep = dir.path().join("work").join("deep");
        std::fs::create_dir_all(&deep).expect("folder");
        let between = SystemTime::now() + Duration::from_secs(60);
        let file = std::fs::File::create(deep.join("new.bin")).expect("file");
        file.set_modified(between + Duration::from_secs(60))
            .expect("time");
        assert!(changed_since(&dir.path().join("work"), between).expect("read"));
    }

    /// A link to a folder; on Windows a junction, which needs no rights.
    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("link");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, target])
            .output()
            .expect("mklink")
            .status
            .success());
    }

    #[test]
    fn links_are_removed_and_never_followed() {
        let dir = crate::test_output::tempdir().expect("dir");
        let own = dir.path().join("own");
        std::fs::create_dir_all(&own).expect("folder");
        std::fs::write(own.join("kept.txt"), "x").expect("file");
        let logs = dir.path().join("logs");
        std::fs::create_dir_all(logs.join("thread-1").join("tmp")).expect("folder");
        std::fs::create_dir_all(logs.join("thread-2")).expect("folder");
        let link = logs.join("thread-1").join("tmp").join("link");
        link_folder(&own, &link);
        link_folder(&own, &logs.join("thread-2").join("tmp"));
        let later = SystemTime::now() + KEPT + Duration::from_secs(60);
        assert_eq!(clear(&logs, later, |_| false), Vec::<String>::new());
        assert!(link.symlink_metadata().is_err());
        assert!(own.join("kept.txt").exists());
    }
}
