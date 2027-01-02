//! Where this inocode keeps its data, so that a copy built from the source
//! never opens the data of the installed one. The GUI compiles this file
//! too, since both must find the same folder and port. Design and limits:
//! docs/evidence/dev-environment.md.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Names the data folder in place of the one this program would choose.
pub const VARIABLE: &str = "INOCODE_HOME";

/// The loopback port of the installed inocode when its settings name none.
pub const INSTALLED_PORT: u16 = 8787;

static NAMED: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Reads [`VARIABLE`] and takes it out of this process's environment:
/// commands the server runs inherit that, and an inocode built and started
/// by one of them would open this one's data. Call it before any thread
/// starts.
pub fn take_named() {
    let named = named();
    std::env::remove_var(VARIABLE);
    let _ = NAMED.set(named);
}

fn named() -> Option<PathBuf> {
    let path = std::env::var_os(VARIABLE).filter(|path| !path.is_empty())?;
    std::path::absolute(path).ok()
}

/// The folder of the database, the settings and the credentials: the one
/// [`VARIABLE`] names, `.inocode-dev` beside the build folder for a program
/// in one, else `~/.inocode`.
pub fn folder() -> Option<PathBuf> {
    NAMED
        .get()
        .cloned()
        .unwrap_or_else(named)
        .or_else(|| {
            build_folder(&std::env::current_exe().ok()?)?
                .parent()
                .map(development)
        })
        .or_else(installed)
}

fn development(workspace: &Path) -> PathBuf {
    workspace.join(".inocode-dev")
}

/// The data folder of the installed inocode, `~/.inocode`.
pub fn installed() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|home| PathBuf::from(home).join(".inocode"))
}

/// Whether the data is not that of the installed inocode.
pub fn separate() -> bool {
    folder() != installed()
}

/// The loopback port when the settings name none. Each separate folder has
/// its own, so that a window never reaches the server of another folder.
pub fn default_port() -> u16 {
    match folder() {
        Some(folder) if separate() => port_of(&folder),
        _ => INSTALLED_PORT,
    }
}

fn port_of(folder: &Path) -> u16 {
    let hash = folder
        .to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    20_000 + (hash % 10_000) as u16
}

/// The folder Cargo builds into that holds `program`, by the tag Cargo
/// writes there.
fn build_folder(program: &Path) -> Option<&Path> {
    program.ancestors().skip(1).find(|folder| {
        std::fs::read_to_string(folder.join("CACHEDIR.TAG"))
            .is_ok_and(|tag| tag.contains("created by cargo"))
    })
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn a_program_in_a_build_folder_has_data_of_its_own() {
        let program = std::env::current_exe().unwrap();
        let build = build_folder(&program).expect("tests run from the build folder");
        assert!(program.starts_with(build));
        let folder = development(build.parent().unwrap());
        assert_ne!(Some(&folder), installed().as_ref());
        assert_ne!(port_of(&folder), INSTALLED_PORT);
    }

    #[test]
    fn a_program_elsewhere_is_the_installed_one() {
        let elsewhere = std::env::temp_dir().join("InoCode").join("inocode-server");
        assert_eq!(build_folder(&elsewhere), None);
    }

    #[test]
    fn folders_have_ports_of_their_own() {
        let (one, other) = (Path::new("/a/.inocode-dev"), Path::new("/b/.inocode-dev"));
        assert_eq!(port_of(one), port_of(one));
        assert_ne!(port_of(one), port_of(other));
        assert!((20_000..30_000).contains(&port_of(one)));
    }
}
