//! The screen's text in the chosen language (docs/evidence/gui-languages.md).
//!
//! The text is written in Japanese in the sources: `@tr("…")` in the .slint files and
//! [`tr`] / [`trf`] in Rust. A language is a gettext `.po` file whose `msgid` is that Japanese
//! text. The languages that come with the app are in `gui/locales/`; a language the LLM made is
//! `~/.inocode/locales/<code>.po`, and one there replaces the built-in one of the same code.
//! A text a language has no translation for stays in Japanese.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Every text the screen shows, as written in the sources (made by build.rs).
pub(crate) const MESSAGES: &[&str] = include!(concat!(env!("OUT_DIR"), "/messages.rs"));

/// The languages that come with the app: code, name in that language, the `.po` file.
const BUILT_IN: &[(&str, &str, &str)] = &[
    ("ja", "日本語", ""),
    ("en", "English", include_str!("../locales/en.po")),
    ("zh-Hans", "简体中文", include_str!("../locales/zh-Hans.po")),
    ("zh-Hant", "繁體中文", include_str!("../locales/zh-Hant.po")),
    ("ko", "한국어", include_str!("../locales/ko.po")),
    ("vi", "Tiếng Việt", include_str!("../locales/vi.po")),
    ("th", "ไทย", include_str!("../locales/th.po")),
    ("id", "Bahasa Indonesia", include_str!("../locales/id.po")),
];

/// The translations in use: Japanese text to the chosen language's.
static CURRENT: RwLock<Option<Arc<HashMap<String, String>>>> = RwLock::new(None);

/// A language the screen can be shown in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Language {
    pub code: String,
    pub name: String,
    /// Made here by the LLM (`~/.inocode/locales`), not one that came with the app.
    pub made_here: bool,
    /// How many of [`MESSAGES`] it translates.
    pub translated: usize,
}

/// The folder of the languages the LLM made.
pub(crate) fn made_folder() -> PathBuf {
    crate::client::home().join("locales")
}

/// The built-in languages and the ones made here, in that order.
pub(crate) fn languages() -> Vec<Language> {
    let made = made_languages();
    let mut list: Vec<Language> = BUILT_IN
        .iter()
        .map(|(code, name, po)| {
            let here = made.iter().find(|(c, _, _)| c == code);
            let text = here.map_or(*po, |(_, _, text)| text.as_str());
            Language {
                code: code.to_string(),
                name: name.to_string(),
                made_here: here.is_some(),
                translated: if *code == "ja" {
                    MESSAGES.len()
                } else {
                    count(&parse_po(text))
                },
            }
        })
        .collect();
    for (code, name, text) in &made {
        if !BUILT_IN.iter().any(|(c, _, _)| c == code) {
            list.push(Language {
                code: code.clone(),
                name: name.clone(),
                made_here: true,
                translated: count(&parse_po(text)),
            });
        }
    }
    list
}

fn count(map: &HashMap<String, String>) -> usize {
    MESSAGES.iter().filter(|m| map.contains_key(**m)).count()
}

/// The `.po` files in [`made_folder`]: code, the name its header gives (`Language-Name`), text.
fn made_languages() -> Vec<(String, String, String)> {
    let Ok(entries) = std::fs::read_dir(made_folder()) else {
        return Vec::new();
    };
    let mut list: Vec<(String, String, String)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "po" {
                return None;
            }
            let code = path.file_stem()?.to_str()?.to_string();
            let text = std::fs::read_to_string(&path).ok()?;
            let name = header(&text, "Language-Name").unwrap_or_else(|| code.clone());
            Some((code, name, text))
        })
        .collect();
    list.sort();
    list
}

/// The value of `field` in the header (the entry with the empty `msgid`).
pub(crate) fn header(po: &str, field: &str) -> Option<String> {
    let entries = entries(po);
    let (_, head) = entries.iter().find(|(id, _)| id.is_empty())?;
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == field).then(|| value.trim().to_string())
    })
}

/// The language to show at start: the one saved, else the system's when there is one for it,
/// else English for a system language other than Japanese.
pub(crate) fn start_language() -> String {
    if let Some(saved) = crate::gui_prefs::load_language().filter(|c| c != "system") {
        return saved;
    }
    system_language()
}

/// The code of the language the system is set to, among the ones there are.
pub(crate) fn system_language() -> String {
    let locale = sys_locale::get_locale().unwrap_or_default();
    pick(&locale, &languages())
}

fn pick(locale: &str, languages: &[Language]) -> String {
    let lower = locale.replace('_', "-").to_ascii_lowercase();
    let base = lower.split('-').next().unwrap_or_default();
    if base == "zh" {
        let traditional = ["tw", "hk", "mo", "hant"]
            .iter()
            .any(|part| lower.split('-').skip(1).any(|p| p == *part));
        return if traditional { "zh-Hant" } else { "zh-Hans" }.to_string();
    }
    let base = if base == "in" { "id" } else { base };
    languages
        .iter()
        .find(|l| l.code.to_ascii_lowercase() == lower)
        .or_else(|| {
            languages
                .iter()
                .find(|l| l.code.to_ascii_lowercase() == base)
        })
        .map_or_else(|| "en".to_string(), |l| l.code.clone())
}

/// Shows the screen in `code` from now on. Japanese, or a code with no file, clears the
/// translations.
pub(crate) fn set_language(code: &str) {
    let text = made_languages()
        .into_iter()
        .find(|(c, _, _)| c == code)
        .map(|(_, _, text)| text)
        .or_else(|| {
            BUILT_IN
                .iter()
                .find(|(c, _, _)| *c == code)
                .map(|(_, _, po)| po.to_string())
        });
    use_translations(
        text.filter(|_| code != "ja")
            .map(|text| Arc::new(parse_po(&text))),
    );
}

/// Shows the screen with `map` (Japanese text to its translation); `None`: in Japanese.
pub(crate) fn use_translations(map: Option<Arc<HashMap<String, String>>>) {
    if let Ok(mut current) = CURRENT.write() {
        *current = map;
    }
    // Slint asks again for every @tr() text once the translator is set.
    let _ = i_slint_core::with_global_context(
        || Err(i_slint_core::platform::PlatformError::NoPlatform),
        |context| context.set_external_translator(Some(Box::new(Translator))),
    );
}

/// Marks a text of a `const` table as one to translate (build.rs lists it); it is translated
/// where it is shown, with [`tr`].
pub(crate) const fn mark(text: &'static str) -> &'static str {
    text
}

/// The font the screen's text is drawn with in `code`, so that Chinese and Korean use their own
/// forms of the characters they share with Japanese. Empty: the system's default.
pub(crate) fn sans_font(code: &str) -> &'static str {
    if cfg!(target_os = "android") {
        // The system's own fallback draws the shared characters in their Japanese form.
        return match code {
            "zh-Hans" => "Noto Sans CJK SC",
            "zh-Hant" => "Noto Sans CJK TC",
            "ko" => "Noto Sans CJK KR",
            _ => "",
        };
    }
    if !cfg!(windows) {
        return "";
    }
    match code {
        "zh-Hans" => "Microsoft YaHei UI",
        "zh-Hant" => "Microsoft JhengHei UI",
        "ko" => "Malgun Gothic",
        "th" => "Leelawadee UI",
        "ja" => "Yu Gothic UI",
        _ => "Segoe UI",
    }
}

/// The fixed-width font of code and terminals.
pub(crate) fn mono_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else if cfg!(target_os = "android") {
        "Droid Sans Mono"
    } else {
        "DejaVu Sans Mono"
    }
}

/// `text` in the chosen language.
pub(crate) fn tr(text: &str) -> String {
    lookup(text).unwrap_or_else(|| text.to_string())
}

/// `text` in the chosen language with `{}` (in order) and `{0}`, `{1}`… replaced by `args`.
pub(crate) fn trf(text: &str, args: &[&dyn std::fmt::Display]) -> String {
    fill(&tr(text), args)
}

fn lookup(text: &str) -> Option<String> {
    let current = CURRENT.read().ok()?;
    current.as_ref()?.get(text).cloned()
}

fn fill(template: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut next = 0;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open].replace("}}", "}"));
        let after = &rest[open + 1..];
        if let Some(escaped) = after.strip_prefix('{') {
            out.push('{');
            rest = escaped;
            continue;
        }
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let inner = &after[..close];
        let index = if inner.is_empty() {
            next += 1;
            Some(next - 1)
        } else {
            inner.parse::<usize>().ok()
        };
        match index.and_then(|i| args.get(i)) {
            Some(arg) => out.push_str(&arg.to_string()),
            None => out.push_str(&rest[open..open + close + 2]),
        }
        rest = &after[close + 1..];
    }
    out.push_str(&rest.replace("}}", "}"));
    out
}

struct Translator;

impl tr::Translator for Translator {
    fn translate<'a>(&'a self, string: &'a str, _context: Option<&'a str>) -> Cow<'a, str> {
        lookup(string).map_or(Cow::Borrowed(string), Cow::Owned)
    }

    fn ntranslate<'a>(
        &'a self,
        n: u64,
        singular: &'a str,
        plural: &'a str,
        _context: Option<&'a str>,
    ) -> Cow<'a, str> {
        let text = if n == 1 { singular } else { plural };
        lookup(text).map_or(Cow::Borrowed(text), Cow::Owned)
    }
}

/// The translated entries of a `.po` file: `msgid` to `msgstr`, leaving out the header and the
/// entries with an empty `msgstr` or marked `fuzzy`.
pub(crate) fn parse_po(text: &str) -> HashMap<String, String> {
    entries(text)
        .into_iter()
        .filter(|(id, translated)| !id.is_empty() && !translated.is_empty())
        .collect()
}

/// Every entry of a `.po` file as `(msgid, msgstr)`, fuzzy ones left out.
fn entries(text: &str) -> Vec<(String, String)> {
    #[derive(PartialEq)]
    enum In {
        Nothing,
        Id,
        Str,
    }
    let mut list = Vec::new();
    let (mut id, mut translated, mut fuzzy, mut at) =
        (String::new(), String::new(), false, In::Nothing);
    let mut finish = |id: &mut String, translated: &mut String, fuzzy: &mut bool| {
        if !*fuzzy {
            list.push((std::mem::take(id), std::mem::take(translated)));
        }
        id.clear();
        translated.clear();
        *fuzzy = false;
    };
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') && at == In::Str {
            finish(&mut id, &mut translated, &mut fuzzy);
            at = In::Nothing;
        }
        if line.starts_with("#,") && line.contains("fuzzy") {
            fuzzy = true;
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            if at == In::Str {
                finish(&mut id, &mut translated, &mut fuzzy);
            }
            id = unquote(rest);
            at = In::Id;
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            translated = unquote(rest);
            at = In::Str;
        } else if line.starts_with('"') {
            match at {
                In::Id => id.push_str(&unquote(line)),
                In::Str => translated.push_str(&unquote(line)),
                In::Nothing => {}
            }
        } else if line.is_empty() && at == In::Str {
            finish(&mut id, &mut translated, &mut fuzzy);
            at = In::Nothing;
        }
    }
    if at == In::Str {
        finish(&mut id, &mut translated, &mut fuzzy);
    }
    list
}

fn unquote(quoted: &str) -> String {
    let inner = quoted
        .trim()
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or_default();
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// `text` as a `.po` string.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A `.po` file for `code` with these translations, in the order of [`MESSAGES`]; a text with
/// no translation is written with an empty `msgstr`.
pub(crate) fn write_po(
    code: &str,
    name: &str,
    model: &str,
    map: &HashMap<String, String>,
) -> String {
    let mut out = format!(
        "msgid \"\"\nmsgstr \"\"\n\"Content-Type: text/plain; charset=UTF-8\\n\"\n\"Language: {code}\\n\"\n\"Language-Name: {name}\\n\"\n\"X-Translated-By: {model}\\n\"\n"
    );
    for message in MESSAGES {
        out.push('\n');
        out.push_str(&format!(
            "msgid {}\nmsgstr {}\n",
            quote(message),
            quote(map.get(*message).map_or("", String::as_str))
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_po_file_is_read_with_its_escapes_continuations_and_fuzzy_marks() {
        let po = "msgid \"\"\nmsgstr \"\"\n\"Language: en\\n\"\n\"Language-Name: English\\n\"\n\n\
                  msgid \"保存\"\nmsgstr \"Save\"\n\n\
                  #, fuzzy\nmsgid \"閉じる\"\nmsgstr \"Close\"\n\n\
                  msgid \"\"\n\"二行\\n\"\n\"目\"\nmsgstr \"Two \\\"lines\\\"\"\n\n\
                  msgid \"未訳\"\nmsgstr \"\"\n";
        let map = parse_po(po);
        assert_eq!(map.get("保存").map(String::as_str), Some("Save"));
        assert_eq!(
            map.get("二行\n目").map(String::as_str),
            Some("Two \"lines\"")
        );
        assert!(!map.contains_key("閉じる"), "fuzzy");
        assert!(!map.contains_key("未訳"), "empty");
        assert_eq!(header(po, "Language-Name").as_deref(), Some("English"));
    }

    #[test]
    fn a_written_po_file_reads_back_the_same() {
        let mut map = HashMap::new();
        map.insert(MESSAGES[0].to_string(), "x \"y\"\nz".to_string());
        let po = write_po("xx", "Test", "m", &map);
        assert_eq!(parse_po(&po), map);
        assert_eq!(header(&po, "Language").as_deref(), Some("xx"));
    }

    #[test]
    fn placeholders_are_filled_in_order_and_by_number() {
        assert_eq!(fill("{} 件中 {} 件", &[&3, &5]), "3 件中 5 件");
        assert_eq!(fill("{1} of {0}", &[&"a", &"b"]), "b of a");
        assert_eq!(fill("{{x}} {}", &[&1]), "{x} 1");
        assert_eq!(fill("{} {}", &[&1]), "1 {}");
    }

    #[test]
    fn the_system_locale_picks_a_language() {
        let list = languages();
        assert_eq!(pick("ja-JP", &list), "ja");
        assert_eq!(pick("zh-CN", &list), "zh-Hans");
        assert_eq!(pick("zh_TW", &list), "zh-Hant");
        assert_eq!(pick("zh-Hant-HK", &list), "zh-Hant");
        assert_eq!(pick("ko-KR", &list), "ko");
        assert_eq!(pick("in-ID", &list), "id");
        assert_eq!(pick("de-DE", &list), "en");
        assert_eq!(pick("en-US", &list), "en");
    }

    #[test]
    fn the_messages_are_found_in_the_sources() {
        assert!(MESSAGES.len() > 100, "{}", MESSAGES.len());
        assert!(
            MESSAGES.windows(2).all(|w| w[0] < w[1]),
            "sorted and unique"
        );
    }

    /// `gui/locales/template.pot` is what `inocode-server locale` translates. When the
    /// sources' texts change, this writes the new template and fails once, so the change is seen.
    #[test]
    fn the_template_lists_every_message() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/template.pot");
        let template = write_po("", "", "", &HashMap::new());
        let written = std::fs::read_to_string(&path).map(|t| t.replace("\r\n", "\n"));
        if written.ok().as_deref() != Some(template.as_str()) {
            std::fs::write(&path, &template).unwrap();
            panic!("gui/locales/template.pot was out of date and has been rewritten");
        }
    }
}
