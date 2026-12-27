//! The server as the Android app starts it: the app's requests and answers
//! come over standard input and output (docs/evidence/phone-standalone.md).

use std::fs::File;
use std::io::{self, BufReader};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::{Arc, OnceLock};

use inocode_core::phone::Bridge;

/// Set by the app: standard input and output are the bridge.
const STARTED_BY_THE_APP: &str = "INOCODE_PHONE";

static BRIDGE: OnceLock<Arc<Bridge>> = OnceLock::new();

pub(crate) fn bridge() -> Option<Arc<Bridge>> {
    BRIDGE.get().cloned()
}

/// Takes the two pipes for the bridge. Programs the server starts inherit
/// standard input and output, so these are given over to nothing and to the
/// log, and the commands of the same user cannot open the server's own
/// files under `/proc`.
pub(crate) fn meet_the_app() -> io::Result<()> {
    if std::env::var_os(STARTED_BY_THE_APP).is_none() {
        return Ok(());
    }
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let out = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let nothing = File::open("/dev/null")?;
    // SAFETY: plain system calls on open descriptors; no Rust object owns 0 and 1.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::dup2(nothing.as_raw_fd(), 0) < 0
            || libc::dup2(2, 1) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    // Without the app nothing would keep the server alive or stop it.
    let bridge = Bridge::new(BufReader::new(input), out, || std::process::exit(0));
    inocode_core::phone::set_own(Arc::clone(&bridge));
    let _ = BRIDGE.set(bridge);
    Ok(())
}
