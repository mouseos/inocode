use std::collections::BTreeSet;
use std::path::Path;

fn main() {
    slint_build::compile("ui/app.slint").unwrap();
    messages();
}

/// Writes `$OUT_DIR/messages.rs`: every text the screen shows, sorted, as a Rust array. They
/// are the `@tr("…")` strings of `ui/` and the `tr("…")` / `trf("…"` / `mark("…")` strings of
/// `src/` (src/i18n.rs).
fn messages() {
    let mut found = BTreeSet::new();
    scan(Path::new("ui"), "slint", "@tr(", &mut found);
    scan(Path::new("src"), "rs", "tr(", &mut found);
    let mut out = String::from("&[\n");
    for message in &found {
        out.push_str(&format!("    {message:?},\n"));
    }
    out.push_str("]\n");
    let path = Path::new(&std::env::var("OUT_DIR").unwrap()).join("messages.rs");
    std::fs::write(path, out).unwrap();
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=src");
}

fn scan(dir: &Path, extension: &str, call: &str, found: &mut BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan(&path, extension, call, found);
        } else if path.extension().is_some_and(|e| e == extension) {
            // Rust reads a line break in a literal as "\n" also in a file checked out with "\r\n".
            let text = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .replace("\r\n", "\n");
            strings(&text, call, found);
        }
    }
}

/// The string literal right after each `call` (and `trf(` and `mark(` for Rust's `tr(`), decoded.
fn strings(text: &str, call: &str, found: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(offset) = text[at..].find(call) {
        let start = at + offset;
        at = start + call.len();
        // Calls in comments are not texts of the screen.
        let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
        if text[line_start..start].contains("//") {
            continue;
        }
        // `tr(` must be a name of its own (not `str(`, `attr(`), or `trf(`.
        if call == "tr(" {
            let before = start.checked_sub(1).map(|i| bytes[i]);
            if before.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_') {
                continue;
            }
        }
        let rest = text[at..].trim_start();
        let Some(literal) = rest.strip_prefix('"') else {
            continue;
        };
        if let Some(decoded) = decode(literal) {
            found.insert(decoded);
        }
    }
    if call == "tr(" {
        strings(text, "trf(", found);
        strings(text, "mark(", found);
    }
}

/// The text of a string literal whose opening quote is already taken off, up to its closing
/// quote. `None` when it does not close.
fn decode(literal: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = literal.chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                '\n' => {
                    // A Rust line continuation: the next line's leading spaces are left out.
                    let rest: String = chars.clone().collect();
                    let skipped = rest.len() - rest.trim_start().len();
                    for _ in 0..rest[..skipped].chars().count() {
                        chars.next();
                    }
                }
                'u' => {
                    if chars.next()? != '{' {
                        return None;
                    }
                    let mut hex = String::new();
                    loop {
                        match chars.next()? {
                            '}' => break,
                            c => hex.push(c),
                        }
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
}
