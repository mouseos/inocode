//! The `edit` and `write` tools: replace an exact piece of a text file, or
//! write a whole file. Design and sources: docs/evidence/edit-write.md.

use std::path::Path;

use serde::Deserialize;
use serde_json::json;

use crate::conversation::ToolSpec;
use crate::read::resolve;

pub(crate) const EDIT: &str = "edit";
pub(crate) const EDITS: &str = "edits";
pub(crate) const WRITE: &str = "write";

/// Where a file is kept before it changes, so that it can be put back
/// (docs/evidence/file-snapshots.md).
pub(crate) type Keeping<'a> = (&'a crate::store::Store, &'a crate::snapshot::FileHistory);

async fn keep(keeping: Option<Keeping<'_>>, path: &Path) -> Result<(), String> {
    match keeping {
        Some((store, history)) => history.keep(store, path).await,
        None => Ok(()),
    }
}

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: EDIT.into(),
            description: "Replace text in an existing text file. `old` must be copied \
                exactly from the file (without the line numbers `read` shows) and must \
                occur exactly once, unless `all` is true, which replaces every \
                occurrence; include enough surrounding lines to make it unique. The path \
                may be relative to the project folder."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["path", "old", "new"],
                "properties": {
                    "path": {"type": "string"},
                    "old": {"type": "string"},
                    "new": {"type": "string"},
                    "all": {"type": "boolean"}
                }
            }),
        },
        ToolSpec {
            name: EDITS.into(),
            description: "Make several replacements in one call, in one file or several. \
                Each works as in `edit`, on the text the earlier ones in the list left. \
                They are made all together or not at all: when one cannot be made, or \
                a file would get syntax errors it did not have, no file is changed and \
                the answer says which one failed."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["edits"],
                "properties": {
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "required": ["path", "old", "new"],
                            "properties": {
                                "path": {"type": "string"},
                                "old": {"type": "string"},
                                "new": {"type": "string"},
                                "all": {"type": "boolean"}
                            }
                        }
                    }
                }
            }),
        },
        ToolSpec {
            name: WRITE.into(),
            description: "Write `content` as the whole text of a file, creating it and \
                its missing folders, or replacing what it held. Use `edit` to change part \
                of an existing file. The path may be relative to the project folder."
                .into(),
            parameters: json!({
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"}
                }
            }),
        },
    ]
}

#[derive(Deserialize)]
struct EditArguments {
    path: String,
    old: String,
    new: String,
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize)]
struct EditsArguments {
    edits: Vec<EditArguments>,
}

#[derive(Deserialize)]
struct WriteArguments {
    path: String,
    content: String,
}

pub(crate) async fn edit(
    folder: Option<&Path>,
    keeping: Option<Keeping<'_>>,
    arguments: &str,
) -> Result<String, String> {
    let arguments: EditArguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let path = resolve(folder, &arguments.path)?;
    keep(keeping, &path).await?;
    tokio::task::spawn_blocking(move || {
        let _editing = EDITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let text = read_text(&path)?;
        let done = replace(&text, &arguments.old, &arguments.new, arguments.all)
            .map_err(|problem| format!("{} {problem}", path.display()))?;
        new_syntax_errors(&path, Some(&text), &done.text)?;
        write_all(&[(path.clone(), text, done.text.clone())])?;
        let line = done.line;
        Ok(match done.count {
            _ if done.loose => format!(
                "Replaced 1 occurrence in {} at line {line}, matched with whitespace \
                 ignored; read the lines to check their indentation.",
                path.display()
            ),
            1 => format!(
                "Replaced 1 occurrence in {} at line {line}.",
                path.display()
            ),
            count => format!(
                "Replaced {count} occurrences in {}, the first at line {line}.",
                path.display()
            ),
        })
    })
    .await
    .map_err(|error| format!("edit failed: {error}"))?
}

/// Makes every replacement of `edits`, in order, or none: each file is
/// written only once every replacement applies and no file gets new syntax
/// errors.
pub(crate) async fn edits(
    folder: Option<&Path>,
    keeping: Option<Keeping<'_>>,
    arguments: &str,
) -> Result<String, String> {
    let arguments: EditsArguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    if arguments.edits.is_empty() {
        return Err("invalid arguments: `edits` is empty".into());
    }
    let mut planned = Vec::new();
    for (index, edit) in arguments.edits.into_iter().enumerate() {
        let path = resolve(folder, &edit.path)
            .map_err(|problem| format!("Nothing was changed: edit {} {problem}", index + 1))?;
        planned.push((path, edit));
    }
    for (path, _) in &planned {
        keep(keeping, path).await?;
    }
    tokio::task::spawn_blocking(move || {
        let _editing = EDITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Each file's text before and after the replacements so far.
        let mut files: Vec<(std::path::PathBuf, String, String)> = Vec::new();
        let mut report = Vec::new();
        for (index, (path, edit)) in planned.into_iter().enumerate() {
            let number = index + 1;
            // Two spellings of one file share its slot.
            let same = |known: &std::path::Path| {
                known == path
                    || matches!(
                        (std::fs::canonicalize(known), std::fs::canonicalize(&path)),
                        (Ok(a), Ok(b)) if a == b
                    )
            };
            let slot = match files.iter().position(|(known, _, _)| same(known)) {
                Some(slot) => slot,
                None => {
                    let text = read_text(&path).map_err(|problem| {
                        format!("Nothing was changed: edit {number}: {problem}")
                    })?;
                    files.push((path.clone(), text.clone(), text));
                    files.len() - 1
                }
            };
            let done =
                replace(&files[slot].2, &edit.old, &edit.new, edit.all).map_err(|problem| {
                    format!(
                        "Nothing was changed: edit {number} ({}) {problem}",
                        path.display()
                    )
                })?;
            report.push(format!(
                "{number}. {}: {} at line {}{}",
                path.display(),
                match done.count {
                    1 => "1 occurrence".to_string(),
                    count => format!("{count} occurrences, the first"),
                },
                done.line,
                if done.loose {
                    ", matched with whitespace ignored; read the lines to check their indentation"
                } else {
                    ""
                }
            ));
            files[slot].2 = done.text;
        }
        for (path, before, after) in &files {
            new_syntax_errors(path, Some(before), after)
                .map_err(|problem| format!("Nothing was changed: {problem}"))?;
        }
        write_all(&files)?;
        Ok(format!(
            "Made {} replacements in {} files:\n{}",
            report.len(),
            files.len(),
            report.join("\n")
        ))
    })
    .await
    .map_err(|error| format!("edits failed: {error}"))?
}

pub(crate) async fn write(
    folder: Option<&Path>,
    keeping: Option<Keeping<'_>>,
    arguments: &str,
) -> Result<String, String> {
    let arguments: WriteArguments =
        serde_json::from_str(arguments).map_err(|error| format!("invalid arguments: {error}"))?;
    let path = resolve(folder, &arguments.path)?;
    if path.is_dir() {
        return Err(format!("{} is a folder", path.display()));
    }
    keep(keeping, &path).await?;
    tokio::task::spawn_blocking(move || {
        let _editing = EDITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let existed = path.exists();
        let before = if existed {
            std::fs::read_to_string(&path).ok()
        } else {
            None
        };
        new_syntax_errors(&path, before.as_deref(), &arguments.content)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        std::fs::write(&path, &arguments.content)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        let lines = arguments.content.lines().count();
        Ok(format!(
            "{} {} ({lines} lines).",
            if existed { "Replaced" } else { "Created" },
            path.display()
        ))
    })
    .await
    .map_err(|error| format!("write failed: {error}"))?
}

/// Refuses a change that leaves more syntax errors than the file had before,
/// as SWE-agent's edit guard does (docs/evidence/edit-syntax-check.md). Files
/// in languages without a tree-sitter grammar here are not checked.
fn new_syntax_errors(path: &Path, before: Option<&str>, after: &str) -> Result<(), String> {
    let Some(errors) = crate::outline::syntax_errors(path, after) else {
        return Ok(());
    };
    if errors.is_empty() {
        return Ok(());
    }
    let had = before
        .and_then(|text| crate::outline::syntax_errors(path, text))
        .map_or(0, |lines| lines.len());
    if errors.len() <= had {
        return Ok(());
    }
    let lines: Vec<&str> = after.lines().collect();
    let first = errors[0];
    let from = first.saturating_sub(4).max(1);
    let shown: String = (from..=first + 3)
        .filter_map(|number| Some(format!("{number:>4}: {}\n", lines.get(number - 1)?)))
        .collect();
    let at: Vec<String> = errors.iter().map(usize::to_string).collect();
    Err(format!(
        "{} was not changed: the change leaves syntax errors it did not have before \
         ({} now, {had} before; at line {}). The file would have read:\n{shown}\
         Correct the change and try again; sending the same one again fails the same way.",
        path.display(),
        errors.len(),
        at.join(", ")
    ))
}

/// Held while a file is read, changed and written, so that two calls of
/// this process never write over each other's change.
static EDITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Writes each file's text after the change, once every file still holds
/// the text it was changed from: what another program wrote meanwhile is
/// not overwritten. When a file cannot be written, the ones already
/// written get their text back, so the files change all together or not
/// at all.
fn write_all(files: &[(std::path::PathBuf, String, String)]) -> Result<(), String> {
    for (path, before, _) in files {
        if read_text(path).as_ref() != Ok(before) {
            return Err(format!(
                "Nothing was changed: {} changed while it was being edited; read it again and \
                 make the change on what it holds now",
                path.display()
            ));
        }
    }
    for (written, (path, _, after)) in files.iter().enumerate() {
        if let Err(error) = std::fs::write(path, after) {
            let lost: Vec<String> = files[..written]
                .iter()
                .filter(|(path, before, _)| std::fs::write(path, before).is_err())
                .map(|(path, _, _)| path.display().to_string())
                .collect();
            return Err(match lost.is_empty() {
                true => format!(
                    "Nothing was changed: cannot write {}: {error}",
                    path.display()
                ),
                false => format!(
                    "cannot write {}: {error}; these files were written and could not be put \
                     back: {}",
                    path.display(),
                    lost.join(", ")
                ),
            });
        }
    }
    Ok(())
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    if bytes.contains(&0) {
        return Err(format!("{} is not a text file", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", path.display()))
}

/// A file's text after an edit.
#[derive(Debug, PartialEq)]
struct Replaced {
    text: String,
    count: usize,
    /// Line of the first replacement.
    line: usize,
    /// Matched only with whitespace ignored.
    loose: bool,
}

/// `text` with `old` replaced by `new`. `read` shows lines without their
/// `\r`, so in a file with CRLF line ends `old` and `new` written with `\n`
/// are matched and written with `\r\n`. When `old` does not occur exactly,
/// whole lines equal to its lines with whitespace ignored are replaced, but
/// only when they occur once (docs/evidence/edit-write.md).
fn replace(text: &str, old: &str, new: &str, all: bool) -> Result<Replaced, String> {
    if old.is_empty() {
        return Err("was not changed: `old` is empty; use `write` for a new file".into());
    }
    if old == new {
        return Err("was not changed: `old` and `new` are the same".into());
    }
    let crlf = |value: &str| value.replace("\r\n", "\n").replace('\n', "\r\n");
    let exact_old = if !text.contains(old) && text.contains("\r\n") && text.contains(&crlf(old)) {
        crlf(old)
    } else {
        old.to_string()
    };
    let exact_new = match text.contains("\r\n") {
        true => crlf(new),
        false => new.to_string(),
    };
    let (old, new) = (exact_old.as_str(), exact_new.as_str());
    let count = text.matches(old).count();
    match count {
        0 => {
            return loose_replace(text, old, new)?.ok_or_else(|| {
                "was not changed: `old` does not occur in it, even with whitespace ignored; \
                 read the lines again and copy them exactly"
                    .to_string()
            })
        }
        1 => {}
        _ if all => {}
        _ => {
            return Err(format!(
                "was not changed: `old` occurs {count} times; add surrounding lines to make it unique, or set `all`"
            ))
        }
    }
    let first = text.find(old).expect("counted at least once");
    Ok(Replaced {
        text: text.replace(old, new),
        count,
        line: text[..first].matches('\n').count() + 1,
        loose: false,
    })
}

/// A line without its surrounding whitespace, inner runs of whitespace made
/// one space.
fn normalized(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn indentation(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Replaces the one run of whole lines of `text` equal to the lines of `old`
/// with whitespace ignored: `None` when there is none, an error when there
/// are several. When every non-blank line of the run is indented by the same
/// extra prefix compared with `old`, `new` gets that prefix too.
fn loose_replace(text: &str, old: &str, new: &str) -> Result<Option<Replaced>, String> {
    let given: Vec<&str> = old.lines().collect();
    let wanted: Vec<String> = given.iter().map(|line| normalized(line)).collect();
    if wanted.iter().all(String::is_empty) {
        return Ok(None);
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let bare = |line: &str| line.trim_end_matches(['\n', '\r']).to_string();
    // Each line of the file normalized once, not once per place tried.
    let plain: Vec<String> = lines.iter().map(|line| normalized(&bare(line))).collect();
    let starts: Vec<usize> = (0..(lines.len() + 1).saturating_sub(wanted.len()))
        .filter(|&start| plain[start..start + wanted.len()] == wanted[..])
        .collect();
    let start = match starts.as_slice() {
        [] => return Ok(None),
        [start] => *start,
        _ => {
            return Err(format!(
                "was not changed: `old` does not occur exactly, and with whitespace ignored \
                 it occurs {} times; copy the lines exactly",
                starts.len()
            ))
        }
    };
    let end = start + wanted.len();
    let mut prefixes = lines[start..end]
        .iter()
        .zip(&given)
        .filter(|(line, _)| !line.trim().is_empty())
        .map(|(line, old_line)| {
            indentation(&bare(line))
                .strip_suffix(indentation(old_line))
                .map(str::to_string)
        });
    let prefix = match prefixes.next().flatten() {
        Some(prefix) if prefixes.all(|other| other.as_deref() == Some(prefix.as_str())) => prefix,
        _ => String::new(),
    };
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut replacement = new
        .lines()
        .map(|line| match line.trim().is_empty() {
            true => line.to_string(),
            false => format!("{prefix}{line}"),
        })
        .collect::<Vec<_>>()
        .join(ending);
    if !new.is_empty() && lines[end - 1].ends_with('\n') {
        replacement.push_str(ending);
    }
    Ok(Some(Replaced {
        text: [lines[..start].concat(), replacement, lines[end..].concat()].concat(),
        count: 1,
        line: start + 1,
        loose: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_lines_follow_a_crlf_file_also_when_old_matches_as_given() {
        let text = "a();\r\nfoo();\r\nb();\r\n";
        let done = replace(text, "foo();", "foo();\nbar();", false).expect("replaced");
        assert_eq!(done.text, "a();\r\nfoo();\r\nbar();\r\nb();\r\n");
    }

    #[test]
    fn an_edit_needs_one_exact_occurrence_unless_all_is_set() {
        let text = "fn a() {\n    one();\n}\nfn b() {\n    one();\n}\n";
        let error = replace(text, "one();", "two();", false).unwrap_err();
        assert!(error.contains("occurs 2 times"), "{error}");
        let all = replace(text, "one();", "two();", true).expect("all");
        assert_eq!((all.count, all.line, all.loose), (2, 2, false));
        assert!(!all.text.contains("one();"));
        assert_eq!(
            replace(text, "fn b() {\n    one();", "fn b() {\n    two();", false),
            Ok(done(
                "fn a() {\n    one();\n}\nfn b() {\n    two();\n}\n",
                1,
                4,
                false
            ))
        );
        assert!(replace(text, "three();", "x", false)
            .unwrap_err()
            .contains("does not occur"));
        assert!(replace(text, "", "x", false).unwrap_err().contains("empty"));
        assert!(replace(text, "one();", "one();", false)
            .unwrap_err()
            .contains("the same"));
    }

    fn done(text: &str, count: usize, line: usize, loose: bool) -> Replaced {
        Replaced {
            text: text.to_string(),
            count,
            line,
            loose,
        }
    }

    #[test]
    fn crlf_files_take_edits_written_with_newlines() {
        assert_eq!(
            replace("a\r\nb\r\nc\r\n", "b\nc", "B\nC\nD", false),
            Ok(done("a\r\nB\r\nC\r\nD\r\n", 1, 2, false))
        );
    }

    #[test]
    fn whole_lines_match_with_whitespace_ignored_only_when_unique() {
        let text = "class A:\n    def run(self):\n        return  1\n\nx = 2\n";
        // Indented less than in the file: the new lines get the file's
        // extra indentation too.
        assert_eq!(
            replace(
                text,
                "def run(self):\n    return 1",
                "def run(self):\n    return 3",
                false
            ),
            Ok(done(
                "class A:\n    def run(self):\n        return 3\n\nx = 2\n",
                1,
                2,
                true
            ))
        );
        // Inner and trailing spaces, CRLF ends, no newline at the end.
        assert_eq!(
            replace("a  =  1 \r\nb = 2", "a = 1\nb = 2", "a = 1\nb = 3", false),
            Ok(done("a = 1\r\nb = 3", 1, 1, true))
        );
        // Deleting the lines.
        assert_eq!(
            replace("x\n  y()\nz\n", "\ty()", "", false),
            Ok(done("x\nz\n", 1, 2, true))
        );
        // Twice with whitespace ignored: refused, even with `all`.
        let twice = "if a:\n    go()\nif b:\n  go()\n";
        let error = replace(twice, "\tgo()", "stop()", true).unwrap_err();
        assert!(error.contains("occurs 2 times"), "{error}");
        // A piece of a line is not matched loosely.
        assert!(replace(text, "def  run", "def go", false)
            .unwrap_err()
            .contains("even with whitespace ignored"));
    }

    #[tokio::test]
    async fn changes_that_add_syntax_errors_are_refused() {
        let dir = crate::test_output::tempdir().expect("dir");
        let folder = Some(dir.path());
        let path = dir.path().join("a.py");
        std::fs::write(&path, "def f():\n    return 1\n").expect("write");
        let error = edit(
            folder,
            None,
            r#"{"path": "a.py", "old": "return 1", "new": "return (1"}"#,
        )
        .await
        .unwrap_err();
        assert!(error.contains("was not changed"), "{error}");
        assert!(error.contains("   2:     return (1"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "def f():\n    return 1\n"
        );
        edit(
            folder,
            None,
            r#"{"path": "a.py", "old": "return 1", "new": "return 2"}"#,
        )
        .await
        .expect("a valid edit");
        let error = write(
            folder,
            None,
            r#"{"path": "b.rs", "content": "fn main() {\n"}"#,
        )
        .await
        .unwrap_err();
        assert!(error.contains("1 now, 0 before"), "{error}");
        assert!(!dir.path().join("b.rs").exists());

        // A file that already had an error may keep it; other files are not checked.
        std::fs::write(dir.path().join("c.rs"), "fn a( {}\nfn b() {}\n").expect("write");
        edit(
            folder,
            None,
            r#"{"path": "c.rs", "old": "fn b() {}", "new": "fn b() { 1 }"}"#,
        )
        .await
        .expect("an edit that adds no error");
        write(folder, None, r#"{"path": "notes.txt", "content": "(("}"#)
            .await
            .expect("not checked");
    }

    #[test]
    fn a_file_changed_meanwhile_is_not_written_over() {
        let dir = crate::test_output::tempdir().expect("dir");
        let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        std::fs::write(&a, "a\n").expect("write");
        std::fs::write(&b, "changed by someone else\n").expect("write");
        let error = write_all(&[
            (a.clone(), "a\n".into(), "A\n".into()),
            (b.clone(), "b\n".into(), "B\n".into()),
        ])
        .expect_err("b changed");
        assert!(
            error.contains("changed while it was being edited"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a\n");
        assert_eq!(
            std::fs::read_to_string(&b).unwrap(),
            "changed by someone else\n"
        );
    }

    #[test]
    fn a_failed_write_puts_the_written_files_back() {
        let dir = crate::test_output::tempdir().expect("dir");
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "a\n").expect("write");
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, "b\n").expect("write");
        let mut permissions = std::fs::metadata(&locked).expect("meta").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&locked, permissions.clone()).expect("read-only");
        if std::fs::write(&locked, "b\n").is_ok() {
            // Read-only files are written anyway (as by root); nothing to see.
            return;
        }
        let error = write_all(&[
            (a.clone(), "a\n".into(), "A\n".into()),
            (locked.clone(), "b\n".into(), "B\n".into()),
        ])
        .expect_err("the read-only file");
        assert!(error.starts_with("Nothing was changed"), "{error}");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a\n");
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        let _ = std::fs::set_permissions(&locked, permissions);
    }

    #[tokio::test]
    async fn edits_are_made_all_together_or_not_at_all() {
        let dir = crate::test_output::tempdir().expect("dir");
        let folder = Some(dir.path());
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").expect("write");
        std::fs::write(dir.path().join("b.py"), "x = 1\n").expect("write");
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).expect("read");

        // The second fails: nothing is written, and the answer names it.
        let error = edits(
            folder,
            None,
            r#"{"edits": [{"path": "a.txt", "old": "one", "new": "1"},
                          {"path": "b.py", "old": "y = 1", "new": "y = 2"}]}"#,
        )
        .await
        .unwrap_err();
        assert!(
            error.starts_with("Nothing was changed: edit 2 ("),
            "{error}"
        );
        assert!(error.contains("does not occur"), "{error}");
        assert_eq!(read("a.txt"), "one\ntwo\n");

        // A syntax error in one file keeps the other unchanged too.
        let error = edits(
            folder,
            None,
            r#"{"edits": [{"path": "a.txt", "old": "one", "new": "1"},
                          {"path": "b.py", "old": "x = 1", "new": "x = (1"}]}"#,
        )
        .await
        .unwrap_err();
        assert!(error.starts_with("Nothing was changed: "), "{error}");
        assert!(error.contains("syntax errors"), "{error}");
        assert_eq!(read("a.txt"), "one\ntwo\n");

        // Later edits see what the earlier ones left in the same file.
        let done = edits(
            folder,
            None,
            r#"{"edits": [{"path": "a.txt", "old": "one", "new": "1"},
                          {"path": "a.txt", "old": "1\ntwo", "new": "1\n2"},
                          {"path": "b.py", "old": "x = 1", "new": "x = 2"}]}"#,
        )
        .await
        .expect("edits");
        assert!(
            done.starts_with("Made 3 replacements in 2 files:\n1. "),
            "{done}"
        );
        assert!(
            done.contains("\n2. ") && done.contains("at line 1"),
            "{done}"
        );
        assert_eq!(read("a.txt"), "1\n2\n");
        assert_eq!(read("b.py"), "x = 2\n");

        assert!(edits(folder, None, r#"{"edits": []}"#)
            .await
            .unwrap_err()
            .contains("empty"));
        let missing = edits(
            folder,
            None,
            r#"{"edits": [{"path": "none.txt", "old": "a", "new": "b"}]}"#,
        )
        .await
        .unwrap_err();
        assert!(
            missing.starts_with("Nothing was changed: edit 1: cannot open"),
            "{missing}"
        );
    }

    #[tokio::test]
    async fn edit_and_write_change_files_in_the_project_folder() {
        let dir = crate::test_output::tempdir().expect("dir");
        let folder = Some(dir.path());
        let created = write(
            folder,
            None,
            r#"{"path": "src/new.txt", "content": "x\ny\n"}"#,
        )
        .await
        .expect("write");
        assert!(created.starts_with("Created "), "{created}");
        assert!(created.ends_with("(2 lines)."), "{created}");
        let path = dir.path().join("src").join("new.txt");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "x\ny\n");

        let edited = edit(
            folder,
            None,
            r#"{"path": "src/new.txt", "old": "y", "new": "z"}"#,
        )
        .await
        .expect("edit");
        assert!(edited.ends_with("at line 2."), "{edited}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "x\nz\n");

        let replaced = write(folder, None, r#"{"path": "src/new.txt", "content": "w"}"#)
            .await
            .expect("write");
        assert!(replaced.starts_with("Replaced "), "{replaced}");

        let missing = edit(
            folder,
            None,
            r#"{"path": "none.txt", "old": "a", "new": "b"}"#,
        )
        .await;
        assert!(missing.unwrap_err().starts_with("cannot open"));
        std::fs::write(dir.path().join("bin"), b"a\0b").expect("write");
        let binary = edit(folder, None, r#"{"path": "bin", "old": "a", "new": "b"}"#).await;
        assert!(binary.unwrap_err().ends_with("is not a text file"));
        assert!(write(None, None, r#"{"path": "rel.txt", "content": ""}"#)
            .await
            .unwrap_err()
            .contains("no project folder"));
    }
}
