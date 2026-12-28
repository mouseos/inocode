//! What the plugin store shows of a plugin beside its name: its category,
//! who makes it, its picture and its contents
//! (docs/evidence/plugin-store.md).

use std::collections::HashSet;
use std::io::Cursor;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use reqwest::Url;
use serde_json::{json, Value};

/// The longest side of the pictures given out.
const ICON_SIDE: u32 = 128;
/// The largest picture read.
const ICON_BYTES: usize = 4 << 20;
/// The head of a page read for its icons.
const PAGE_BYTES: usize = 512 << 10;
/// How long one request to a plugin's site may take.
const SITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Sites asked for a picture at the same time.
const SITES_AT_ONCE: usize = 6;
const REDIRECTS: usize = 5;

/// The store's category of a catalog's `category`. Claude's and Codex's
/// catalogs name the same things differently.
pub(crate) fn category(named: &str) -> &'static str {
    match named.to_ascii_lowercase().as_str() {
        "development" | "developer tools" | "testing" | "migration" => "development",
        "productivity" | "automation" | "business & operations" => "productivity",
        "design" | "creativity" => "design",
        "communication" => "communication",
        "data" | "database" | "data & analytics" => "data",
        "operations" | "monitoring" | "deployment" => "operations",
        "security" => "security",
        "finance" => "finance",
        "education" | "learning" | "math" | "education & research" | "scientific research" => {
            "education"
        }
        _ => "other",
    }
}

fn first(values: &[Option<&Value>]) -> String {
    values
        .iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

/// `author` is a name or an object that holds one.
fn author(of: &Value) -> Option<&Value> {
    let author = of.get("author")?;
    author.get("name").or(Some(author))
}

/// How the store shows a plugin (`interface` of `plugin/list`), from what
/// its catalog says of it and from its manifest.
pub(crate) fn interface(listed: &Value, manifest: &Value, name: &str, description: &str) -> Value {
    let own = manifest.get("interface").unwrap_or(&Value::Null);
    let short = first(&[own.get("shortDescription")]);
    json!({
        "displayName": match first(&[
            listed.get("displayName"),
            own.get("displayName"),
            manifest.get("displayName"),
        ]) {
            shown if shown.is_empty() => name.to_string(),
            shown => shown,
        },
        "shortDescription": if short.is_empty() { description.to_string() } else { short },
        "category": category(&first(&[listed.get("category"), own.get("category")])),
        "developerName": first(&[own.get("developerName"), author(listed), author(manifest)]),
        "websiteUrl": first(&[
            own.get("websiteURL"),
            listed.get("homepage"),
            manifest.get("homepage"),
            listed.pointer("/source/url"),
        ]),
        "logo": !pictures(manifest, true).is_empty(),
    })
}

/// The site of the service whose MCP server is among `servers`:
/// `https://linear.app` for `https://mcp.linear.app/mcp`.
pub(crate) fn site_of_server(servers: &[(String, Value)]) -> Option<String> {
    servers.iter().find_map(|(_, settings)| {
        let url = Url::parse(settings.get("url")?.as_str()?).ok()?;
        let host = url.domain()?;
        let host = ["mcp.", "api."]
            .iter()
            .find_map(|service| host.strip_prefix(service))
            .filter(|rest| rest.contains('.'))
            .unwrap_or(host);
        Some(format!("https://{host}"))
    })
}

/// The pictures a manifest names, the one to use first.
pub(crate) fn pictures(manifest: &Value, dark: bool) -> Vec<&str> {
    let keys: &[&str] = match dark {
        true => &["logoDark", "logo", "composerIcon"],
        false => &["logo", "composerIcon"],
    };
    let own = manifest.get("interface").unwrap_or(&Value::Null);
    keys.iter()
        .filter_map(|key| own.get(key).and_then(Value::as_str))
        .collect()
}

/// `bytes` as a PNG of at most `ICON_SIDE` pixels a side, in RGBA.
fn small_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    reader.limits(limits);
    let picture = reader.decode().ok()?;
    let picture = match picture.width().max(picture.height()) > ICON_SIDE {
        true => picture.thumbnail(ICON_SIDE, ICON_SIDE),
        false => picture,
    };
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(picture.into_rgba8())
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

pub(crate) fn picture_at(file: &Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(file).ok()?.len();
    (size <= ICON_BYTES as u64)
        .then(|| std::fs::read(file).ok())
        .flatten()
        .and_then(|bytes| small_png(&bytes))
}

/// The files whose sites gave no picture in this process.
static WITHOUT: Mutex<Option<HashSet<std::path::PathBuf>>> = Mutex::new(None);
static SITES: OnceLock<tokio::sync::Semaphore> = OnceLock::new();

/// The picture of the site `website`, kept in `file` once it was fetched.
pub(crate) async fn picture_of_site(file: &Path, website: &str) -> Option<Vec<u8>> {
    if let Ok(kept) = std::fs::read(file) {
        return Some(kept);
    }
    let missing = |mark: bool| {
        let mut without = WITHOUT.lock().expect("pictures lock");
        let without = without.get_or_insert_with(HashSet::new);
        match mark {
            true => without.insert(file.to_path_buf()),
            false => without.contains(file),
        }
    };
    if missing(false) {
        return None;
    }
    let _turn = SITES
        .get_or_init(|| tokio::sync::Semaphore::new(SITES_AT_ONCE))
        .acquire()
        .await
        .ok()?;
    let Some(png) = fetch_picture(website).await else {
        missing(true);
        return None;
    };
    if let Some(folder) = file.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let _ = std::fs::write(file, &png);
    Some(png)
}

async fn fetch_picture(website: &str) -> Option<Vec<u8>> {
    let site = Url::parse(website).ok()?;
    // Every project on GitHub has GitHub's own icon; its owner's picture tells them apart.
    if site.host_str() == Some("github.com") {
        let owner = site
            .path_segments()?
            .next()
            .filter(|name| !name.is_empty())?;
        let owner = owner.trim_end_matches(".git");
        let picture =
            Url::parse(&format!("https://github.com/{owner}.png?size={ICON_SIDE}")).ok()?;
        return small_png(&get(picture, ICON_BYTES, false).await?.1);
    }
    let mut candidates = Vec::new();
    if let Some((page, body)) = get(site.clone(), PAGE_BYTES, true).await {
        candidates = linked_icons(&page, &String::from_utf8_lossy(&body));
        candidates.extend(page.join("/favicon.ico"));
    }
    candidates.truncate(4);
    for candidate in candidates {
        if let Some(png) = match get(candidate, ICON_BYTES, false).await {
            Some((_, body)) => small_png(&body),
            None => None,
        } {
            return Some(png);
        }
    }
    None
}

/// The icons a page links to, the largest kind first. SVG is left out: it is
/// not read here.
fn linked_icons(page: &Url, html: &str) -> Vec<Url> {
    let document = dom_query::Document::from(html);
    let mut touch = Vec::new();
    let mut small = Vec::new();
    for link in document.select("link[rel][href]").iter() {
        let attribute = |name: &str| {
            link.attr(name)
                .map(|value| value.to_string())
                .unwrap_or_default()
        };
        let href = attribute("href");
        let svg = attribute("type").contains("svg")
            || href
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .ends_with(".svg");
        let Ok(url) = page.join(&href) else { continue };
        if svg {
            continue;
        }
        let rel = attribute("rel").to_ascii_lowercase();
        if rel.contains("apple-touch-icon") {
            touch.push(url);
        } else if rel.split_whitespace().any(|word| word == "icon") {
            small.push(url);
        }
    }
    touch.extend(small);
    touch
}

/// Whether an address is one of the internet's, not of this machine or of a
/// network it is in: a catalog names the sites, and must not reach those.
fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v6) => {
            let [a, b, ..] = v6.segments();
            // Global unicast, without documentation, Teredo and 6to4 (which hold IPv4 addresses).
            (a & 0xe000) == 0x2000 && !(a == 0x2001 && (b == 0x0db8 || b == 0)) && a != 0x2002
        }
    }
}

/// What `url` answers, and the address it was found at after redirects.
/// `cut`: a longer answer is cut at `limit` instead of refused.
async fn get(mut url: Url, limit: usize, cut: bool) -> Option<(Url, Vec<u8>)> {
    for _ in 0..=REDIRECTS {
        if url.scheme() != "https" {
            return None;
        }
        let host = url.domain()?.to_string();
        let port = url.port_or_known_default()?;
        let addresses: Vec<_> =
            tokio::time::timeout(SITE_TIMEOUT, tokio::net::lookup_host((host.as_str(), port)))
                .await
                .ok()?
                .ok()?
                .collect();
        if addresses.is_empty() || !addresses.iter().all(|at| public(at.ip())) {
            return None;
        }
        let mut response = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (compatible; inocode)")
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addresses)
            .timeout(SITE_TIMEOUT)
            .build()
            .ok()?
            .get(url.clone())
            .send()
            .await
            .ok()?;
        if response.status().is_redirection() {
            let next = response.headers().get("location")?.to_str().ok()?;
            url = url.join(next).ok()?;
            continue;
        }
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        while let Some(piece) = response.chunk().await.ok()? {
            body.extend_from_slice(&piece);
            if body.len() > limit {
                if !cut {
                    return None;
                }
                body.truncate(limit);
                break;
            }
        }
        return Some((url, body));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_catalogs_ways_to_describe_a_plugin_are_read() {
        let claude = interface(
            &json!({"category": "database", "author": {"name": "Neon"}, "homepage": "https://neon.example"}),
            &Value::Null,
            "neon",
            "Databases",
        );
        assert_eq!(
            claude,
            json!({"displayName": "neon", "shortDescription": "Databases", "category": "data",
                   "developerName": "Neon", "websiteUrl": "https://neon.example", "logo": false})
        );
        let codex = interface(
            &json!({"category": "Developer Tools"}),
            &json!({"author": "someone", "interface": {"displayName": "Vercel", "shortDescription": "Deploy",
                    "logo": "./logo.png", "developerName": "Vercel Inc", "websiteURL": "https://vercel.example"}}),
            "vercel",
            "Longer words",
        );
        assert_eq!(
            codex,
            json!({"displayName": "Vercel", "shortDescription": "Deploy", "category": "development",
                   "developerName": "Vercel Inc", "websiteUrl": "https://vercel.example", "logo": true})
        );
    }

    #[test]
    fn a_service_is_known_by_the_address_of_its_server() {
        let site = |url: &str| site_of_server(&[("s".into(), json!({ "url": url }))]);
        assert_eq!(
            site("https://mcp.linear.app/mcp").as_deref(),
            Some("https://linear.app")
        );
        assert_eq!(
            site("https://gitlab.com/api/v4/mcp").as_deref(),
            Some("https://gitlab.com")
        );
        assert_eq!(site("${SERVER}/mcp"), None);
        assert_eq!(
            site_of_server(&[("local".into(), json!({"command": "npx"}))]),
            None
        );
    }

    #[test]
    fn the_icons_of_a_page_are_found_and_svg_is_left_out() {
        let page = Url::parse("https://site.example/docs/start").unwrap();
        let found = linked_icons(
            &page,
            r#"<head><link rel="icon" href="/f.svg"><link rel="shortcut icon" href="f.png?v=1">
               <link rel="stylesheet" href="a.css"><link rel="apple-touch-icon" href="//cdn.example/t.png">"#,
        );
        let found: Vec<&str> = found.iter().map(Url::as_str).collect();
        assert_eq!(
            found,
            [
                "https://cdn.example/t.png",
                "https://site.example/docs/f.png?v=1"
            ]
        );
    }

    #[test]
    fn only_addresses_of_the_internet_are_asked() {
        for (address, open) in [
            ("127.0.0.1", false),
            ("10.1.2.3", false),
            ("192.168.0.1", false),
            ("169.254.169.254", false),
            ("100.100.1.1", false),
            ("0.0.0.0", false),
            ("::1", false),
            ("fe80::1", false),
            ("fd00::1", false),
            ("::ffff:127.0.0.1", false),
            ("2002:7f00:1::", false),
            ("140.82.112.3", true),
            ("2606:50c0:8000::153", true),
        ] {
            assert_eq!(public(address.parse().unwrap()), open, "{address}");
        }
    }

    #[test]
    fn a_picture_is_made_small() {
        let mut large = Vec::new();
        image::DynamicImage::new_rgb8(400, 200)
            .write_to(&mut Cursor::new(&mut large), image::ImageFormat::Png)
            .unwrap();
        let small = image::load_from_memory(&small_png(&large).unwrap()).unwrap();
        assert_eq!((small.width(), small.height()), (128, 64));
        assert_eq!(small.color(), image::ColorType::Rgba8);
        assert!(small_png(b"<svg/>").is_none());
    }

    /// Asks real sites; run by hand.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn real_sites_give_their_pictures() {
        for site in [
            "https://github.com/anthropics/claude-code",
            "https://stripe.com",
            "https://www.notion.so",
        ] {
            assert!(fetch_picture(site).await.is_some(), "{site}");
        }
    }
}
