//! Whether a newer release of inocode is published. Only tells; nothing is
//! downloaded or replaced.

use serde_json::{json, Value};
use std::time::Duration;

use crate::ErrorInfo;

/// The repository whose GitHub releases are inocode's releases.
const RELEASES: &str = "https://api.github.com/repos/mouseos/inocode/releases/latest";

/// This build's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `{current, latest, newer, url}`: `latest` and `url` are null while no
/// release is published.
pub async fn check() -> Result<Value, ErrorInfo> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("inocode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| ErrorInfo::new("update", error.to_string()))?;
    let response = client
        .get(RELEASES)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|error| ErrorInfo::new("update", error.to_string()))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(answer(None, None));
    }
    if !response.status().is_success() {
        return Err(ErrorInfo::new(
            "update",
            format!("GitHub answered {}", response.status()),
        ));
    }
    let release: Value = response
        .json()
        .await
        .map_err(|error| ErrorInfo::new("update", error.to_string()))?;
    let tag = release["tag_name"].as_str().map(str::to_string);
    let url = release["html_url"].as_str().map(str::to_string);
    Ok(answer(tag, url))
}

fn answer(tag: Option<String>, url: Option<String>) -> Value {
    let newer = tag.as_deref().is_some_and(|tag| is_newer(tag, VERSION));
    json!({ "current": VERSION, "latest": tag, "newer": newer, "url": url })
}

/// Whether the release `tag` (`v1.2.3` or `1.2.3`) is after `current`.
/// A tag that is not three numbers is never newer.
fn is_newer(tag: &str, current: &str) -> bool {
    fn numbers(version: &str) -> Option<[u64; 3]> {
        let version = version.trim().trim_start_matches('v');
        let core = version.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|part| part.parse::<u64>().ok());
        let parsed = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(parsed)
    }
    match (numbers(tag), numbers(current)) {
        (Some(tag), Some(current)) => tag > current,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_version_is_newer() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.0.9", "0.1.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("v0.2", "0.1.0"));
    }

    #[test]
    fn no_release_is_not_newer() {
        let answer = answer(None, None);
        assert_eq!(answer["newer"], false);
        assert!(answer["latest"].is_null());
        assert_eq!(answer["current"], VERSION);
    }
}
