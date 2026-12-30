//! The one folder the unit tests write under.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// It is emptied when a run starts: Windows does not remove a test's folder
/// while a file in it is still open, and what stays would pile up. The lock
/// keeps a second run from emptying it under the first: it waits until the
/// first process has ended.
pub(crate) fn folder() -> &'static Path {
    static OUTPUT: OnceLock<(PathBuf, File)> = OnceLock::new();
    let (folder, _lock) = OUTPUT.get_or_init(|| {
        let folder = std::env::temp_dir().join("inocode-core-tests");
        let lock = File::create(folder.with_extension("lock")).expect("output lock");
        lock.lock().expect("lock the output folder");
        match std::fs::remove_dir_all(&folder) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                panic!("empty {}: {error}", folder.display())
            }
            _ => {}
        }
        std::fs::create_dir_all(&folder).expect("output folder");
        (folder, lock)
    });
    folder
}

pub(crate) fn tempdir() -> std::io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(folder())
}
