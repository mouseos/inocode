//! git and gh on the machine the window works with, when it is another one
//! (docs/evidence/remote-client.md). The server starts programs only inside a terminal
//! (`process/spawn`), which rewrites what they print: a small script runs the commands and
//! prints their output as numbered base64 pieces, so a piece that was lost is noticed.
//! `run` and `rpc` wait for the answer: they are called off the UI thread.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::client::{Command, Event};
use crate::side_panel::b64;

/// The answer to a request: also the longest a command may take.
const WAIT: Duration = Duration::from_secs(180);
const ROWS: u16 = 50;
/// A printed line is shorter than the terminal is wide, so it is never folded.
const COLUMNS: u16 = 240;
const PIECE: usize = 200;

enum Out {
    Bytes(Vec<u8>),
    End,
    Lost,
}

#[derive(Default)]
struct Waiting {
    answers: HashMap<String, Sender<Result<Value, String>>>,
    outputs: HashMap<String, Sender<Out>>,
}

fn waiting() -> MutexGuard<'static, Waiting> {
    static WAITING: OnceLock<Mutex<Waiting>> = OnceLock::new();
    WAITING
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn next() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Which connection this is: work begun on one is not carried on in another, on whose machine the
/// same path may be another file.
static CONNECTION: AtomicU64 = AtomicU64::new(0);

pub(super) fn connection() -> u64 {
    CONNECTION.load(Ordering::SeqCst)
}

fn no_answer() -> String {
    crate::i18n::tr("サーバーから応答がありません")
}

fn cut_off() -> String {
    crate::i18n::tr("サーバーからの応答が途中で切れました")
}

/// Whether an error is about the way to the machine, not what git said there.
pub(super) fn unreached(error: &str) -> bool {
    error == no_answer() || error == cut_off()
}

/// Whether a path names a folder of a Windows machine. The server gives absolute paths, so the
/// path tells its system.
pub(crate) fn windows_path(path: &str) -> bool {
    !path.starts_with('/')
}

pub(super) fn rpc(on: u64, method: &str, params: Value) -> Result<Value, String> {
    let tag = format!("git.far:{}", next());
    let (tx, rx) = channel();
    waiting().answers.insert(tag.clone(), tx);
    let (name, method) = (tag.clone(), method.to_string());
    let _ = slint::invoke_from_event_loop(move || {
        if connection() != on {
            if let Some(tx) = waiting().answers.remove(&name) {
                let _ = tx.send(Err(no_answer()));
            }
            return;
        }
        super::HANDLE.with(|h| {
            if let Some(h) = h.borrow().as_ref() {
                h.send(Command::Rpc {
                    tag: name,
                    method,
                    params,
                });
            }
        });
    });
    let answer = rx.recv_timeout(WAIT);
    waiting().answers.remove(&tag);
    answer.unwrap_or_else(|_| Err(no_answer()))
}

/// Hands the server's answers to who waits for them.
pub(super) fn event(event: &Event) {
    match event {
        Event::Rpc { tag, result } if tag.starts_with("git.far:") => {
            if let Some(tx) = waiting().answers.remove(tag) {
                let _ = tx.send(result.clone());
            }
        }
        Event::Notify { method, params }
            if method == "process/outputDelta" || method == "process/exited" =>
        {
            let text = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("");
            let waiting = waiting();
            let Some(tx) = waiting.outputs.get(text("processHandle")) else {
                return;
            };
            let _ = tx.send(if method == "process/exited" {
                Out::End
            } else {
                Out::Bytes(b64::decode(text("deltaBase64")))
            });
        }
        _ => {}
    }
}

/// The connection changed: nothing asked before is answered any more.
pub(super) fn lost() {
    CONNECTION.fetch_add(1, Ordering::SeqCst);
    let mut waiting = waiting();
    for (_, tx) in waiting.answers.drain() {
        let _ = tx.send(Err(no_answer()));
    }
    for (_, tx) in waiting.outputs.drain() {
        let _ = tx.send(Out::Lost);
    }
}

/// Runs `commands` one after the other in `cwd`; each gives what it printed, or why it failed.
pub(super) fn run(
    on: u64,
    cwd: &str,
    commands: &[Vec<String>],
    limit: usize,
) -> Result<Vec<Result<Vec<u8>, String>>, String> {
    // Unique among all windows that work with this server.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros());
    let handle = format!("inocode-git-{}-{now}-{}", std::process::id(), next());
    let (tx, rx) = channel();
    waiting().outputs.insert(handle.clone(), tx);
    let argv = if windows_path(cwd) {
        windows_argv(cwd, commands, limit)
    } else {
        unix_argv(commands, limit)
    };
    let started = rpc(
        on,
        "process/spawn",
        json!({
            "command": argv,
            "processHandle": handle,
            "cwd": cwd,
            "tty": true,
            // Nobody sits at that machine to answer a question.
            "env": {
                "GIT_TERMINAL_PROMPT": "0", "GCM_INTERACTIVE": "never", "GIT_PAGER": "cat",
                "GIT_EDITOR": "true", "GH_PROMPT_DISABLED": "1",
                "SSH_ASKPASS": "false", "SSH_ASKPASS_REQUIRE": "force",
            },
            "size": { "rows": ROWS, "cols": COLUMNS },
        }),
    );
    let ended = started.and_then(|_| {
        let until = Instant::now() + WAIT;
        let mut seen = Vec::new();
        loop {
            match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Out::Bytes(bytes)) => {
                    // The Windows terminal asks where the cursor is and waits for the answer.
                    if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                        let place = b64::encode(b"\x1b[1;1R");
                        rpc(
                            on,
                            "process/writeStdin",
                            json!({ "processHandle": handle, "deltaBase64": place }),
                        )?;
                    }
                    seen.extend(bytes);
                }
                Ok(Out::End) => return Ok(seen),
                Ok(Out::Lost) => return Err(no_answer()),
                Err(_) => {
                    let _ = rpc(on, "process/kill", json!({ "processHandle": handle }));
                    return Err(no_answer());
                }
            }
        }
    });
    waiting().outputs.remove(&handle);
    read(&String::from_utf8_lossy(&ended?), commands.len()).ok_or_else(cut_off)
}

/// What the script printed: `@<command>:<piece>:<base64>@`, and for each command at its end
/// `@<command>=<pieces>:<exit code>@`. None when something is missing.
fn read(printed: &str, commands: usize) -> Option<Vec<Result<Vec<u8>, String>>> {
    let mut pieces: HashMap<(usize, usize), &str> = HashMap::new();
    let mut ends: HashMap<usize, (usize, i64)> = HashMap::new();
    for part in printed.split('@') {
        if let Some((command, rest)) = part.split_once('=').filter(|p| !p.0.contains(':')) {
            if let (Ok(command), Some((count, code))) = (command.parse(), rest.split_once(':')) {
                if let (Ok(count), Ok(code)) = (count.parse(), code.parse()) {
                    ends.insert(command, (count, code));
                }
            }
        } else {
            let mut f = part.splitn(3, ':');
            if let (Some(command), Some(piece), Some(data)) = (f.next(), f.next(), f.next()) {
                if let (Ok(command), Ok(piece)) = (command.parse(), piece.parse()) {
                    pieces.insert((command, piece), data);
                }
            }
        }
    }
    (0..commands)
        .map(|command| {
            let (count, code) = *ends.get(&command)?;
            let mut encoded = String::new();
            for piece in 0..count {
                encoded.push_str(pieces.get(&(command, piece))?);
            }
            let bytes = b64::decode(&encoded);
            Some(if code == 0 {
                Ok(bytes)
            } else {
                Err(String::from_utf8_lossy(&bytes).trim().to_string())
            })
        })
        .collect()
}

fn unix_argv(commands: &[Vec<String>], limit: usize) -> Vec<String> {
    let quoted = |word: &String| format!("'{}'", word.replace('\'', r"'\''"));
    let mut script = format!(
        r#"d=$(mktemp -d) || exit 1
trap 'rm -rf "$d"' EXIT
r() {{
i=$1; shift
"$@" >"$d/o" 2>"$d/e" </dev/null; c=$?
f=o; [ $c = 0 ] || [ ! -s "$d/e" ] || f=e
head -c {limit} "$d/$f" | base64 | tr -d '\r\n' | fold -w {PIECE} | awk -v i=$i -v c=$c '{{print "@" i ":" n+0 ":" $0 "@"; n++}} END {{print "@" i "=" n+0 ":" c "@"}}'
}}
"#
    );
    for (i, command) in commands.iter().enumerate() {
        let words: Vec<String> = command.iter().map(quoted).collect();
        script.push_str(&format!("r {i} {}\n", words.join(" ")));
    }
    vec!["sh".into(), "-c".into(), script]
}

/// One argument as Windows programs read it from their command line.
fn windows_quoted(word: &str) -> String {
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in word.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        let kept = if c == '"' { slashes * 2 + 1 } else { slashes };
        out.extend(std::iter::repeat_n('\\', kept));
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

fn windows_argv(cwd: &str, commands: &[Vec<String>], limit: usize) -> Vec<String> {
    // The functions have names of two words: a short one is an alias of something else (`r`).
    // Texts are passed in base64: PowerShell has several characters that end a string.
    let text = |s: &str| format!("(Read-Text '{}')", b64::encode(s.as_bytes()));
    let mut script = format!(
        r#"$ProgressPreference='SilentlyContinue'
function Read-Text($b){{[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b))}}
function Invoke-One($i,$f,$a){{
$o=New-Object IO.MemoryStream;$e=New-Object IO.MemoryStream
try{{
$s=New-Object Diagnostics.ProcessStartInfo $f,$a
$s.WorkingDirectory=$w;$s.UseShellExecute=$false;$s.CreateNoWindow=$true
$s.RedirectStandardInput=$true;$s.RedirectStandardOutput=$true;$s.RedirectStandardError=$true
$p=[Diagnostics.Process]::Start($s);$p.StandardInput.Close()
$t=$p.StandardError.BaseStream.CopyToAsync($e)
$p.StandardOutput.BaseStream.CopyTo($o);$t.Wait();$p.WaitForExit();$c=$p.ExitCode
}}catch{{$c=-1;$m=[Text.Encoding]::UTF8.GetBytes($_.Exception.GetBaseException().Message);$e.Write($m,0,$m.Length)}}
if($c -ne 0 -and $e.Length){{$o=$e}}
$x=[Convert]::ToBase64String($o.ToArray(),0,[Math]::Min($o.Length,{limit}));$n=0
for($k=0;$k -lt $x.Length;$k+={PIECE}){{[Console]::Out.WriteLine('@'+$i+':'+$n+':'+$x.Substring($k,[Math]::Min({PIECE},$x.Length-$k))+'@');$n++}}
[Console]::Out.WriteLine('@'+$i+'='+$n+':'+$c+'@')
}}
$w={}
"#,
        text(cwd)
    );
    for (i, command) in commands.iter().enumerate() {
        let words: Vec<String> = command[1..].iter().map(|w| windows_quoted(w)).collect();
        script.push_str(&format!(
            "Invoke-One {i} {} {}\n",
            text(&command[0]),
            text(&words.join(" "))
        ));
    }
    let wide: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    [
        "powershell.exe",
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
        &b64::encode(&wide),
    ]
    .map(String::from)
    .to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_piece_is_noticed() {
        // The terminal may print a line again or put its own codes between lines.
        let printed =
            "\x1b[2J@0:0:YWJj@\r\n@0:0:YWJj@\x1b[2;1H@0:1:ZGVm@@0=2:0@\r\n@1:0:bm8=@@1=1:128@";
        assert_eq!(
            read(printed, 2).unwrap(),
            vec![Ok(b"abcdef".to_vec()), Err("no".to_string())]
        );
        assert!(read("@0:0:YWJj@@0=2:0@", 1).is_none());
        assert!(read("@0:0:YWJj@", 1).is_none());
        assert_eq!(read("@0=0:0@", 1).unwrap(), vec![Ok(Vec::new())]);
    }

    /// The script of this system, run without a terminal: the arguments arrive unchanged.
    #[test]
    fn the_script_passes_arguments_as_they_are() {
        let folder = std::env::temp_dir();
        let cwd = folder.to_string_lossy().to_string();
        let odd = "it's \"a\" $HOME `x` %PATH% \\\" \\\\ 日本語’ @1=1:0@";
        let git = |words: &[&str]| -> Vec<String> {
            std::iter::once("git")
                .chain(words.iter().copied())
                .map(String::from)
                .collect()
        };
        let commands = vec![
            git(&["-c", &format!("test.odd={odd}"), "config", "test.odd"]),
            git(&["no-such-command"]),
            vec!["inocode-no-such-program".to_string()],
        ];
        let argv = if cfg!(windows) {
            windows_argv(&cwd, &commands, 100_000)
        } else {
            unix_argv(&commands, 100_000)
        };
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&folder)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&out.stdout);
        let results = read(&printed, 3).unwrap_or_else(|| panic!("{printed}"));
        assert_eq!(
            String::from_utf8_lossy(results[0].as_ref().unwrap()).trim_end(),
            odd
        );
        assert!(results[1].as_ref().unwrap_err().contains("no-such-command"));
        assert!(!results[2].as_ref().unwrap_err().is_empty());
    }
}
