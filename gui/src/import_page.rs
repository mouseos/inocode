//! 履歴の取り込み(設定ページの「履歴の取り込み」)と、項目の抽出。
//!
//! - 見つける: `inocode/import/detect` が、Claude Code と Codex のセッションと、メモリ・指示のファイルを返す。
//! - 取り込む: 選んだセッションを 1 件ずつ `inocode/import/run`。取り込みでは抽出しない。
//! - 分析する: 選んだセッションを 1 件ずつ、まだなら取り込み、`inocode/import/analyse` で失敗・ルール・
//!   うまくいった手順・プロジェクトの概要を知識タブの候補にする(入力欄で選んでいるモデルで)。
//! - 取り込んだセッションを初めて開いたとき(`inocode/import/state` の `ask`)、チャットの下に 1 行で尋ねる。
//!   抽出に使うモデルをその行で選ぶ(取り込み元のモデルが使えればそれ、なければ入力欄のモデル、どちらも
//!   なければ選ぶまで「抽出する」を押せない)。inocode-server では `thread/extract` で抜き出し、読んでいる
//!   部分と結果をその行に出す。もう一方のサーバーでは、そのセッションでモデルに、InoCode の道具
//!   (kb_propose、record_evidence、kb_prohibit)で記録させる 1 回の発言。
//! - メモリ・指示のファイルの「抽出」は、そのプロジェクトで新しいセッションを開き、ファイルの中身を渡して同じことを頼む。

use crate::client::Command;
use crate::model_field::Chosen;
use crate::{AppState, AppWindow, ImportRow, ImportState, MemoryRow, SettingsPageState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

#[derive(Default)]
struct Data {
    sessions: Vec<Value>,
    memories: Vec<Value>,
    checked: Vec<bool>,
    status: Vec<String>,
    queue: VecDeque<usize>,
    total: usize,
    done: usize,
    failed: usize,
    /// The chosen sessions are also analysed (not only imported).
    analyse: bool,
    /// What the analyses found: failures, rules, ways, overviews.
    found: [i64; 4],
    /// The message to send in the session that is being opened for a memory file.
    pending_prompt: Option<String>,
    /// The imported thread being asked about: (thread id, source label).
    asking: Option<(String, String)>,
    /// The model the question bar offers to draw with.
    ask_model: Option<Chosen>,
    /// The label of the model drawing now, for the progress on the bar.
    drawing_with: String,
    context_tokens: i64,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
}

fn rpc(tag: &str, method: &str, params: Value) {
    crate::settings_page::rpc(tag, method, params);
}

fn source_label(s: &str) -> &'static str {
    match s {
        "claude" => "Claude Code",
        "codex" => "Codex",
        _ => "",
    }
}

fn size_label(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

/// Seconds since the epoch -> "2026-11-14" (UTC).
fn date_label(secs: i64) -> String {
    if secs <= 0 {
        return String::new();
    }
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn last_part(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_string()
}

fn status_of(v: &Value) -> (String, bool) {
    if v.get("threadId").and_then(Value::as_str).is_some() {
        (crate::i18n::tr("インポート済み"), true)
    } else if v.get("changed").and_then(Value::as_bool) == Some(true) {
        (crate::i18n::tr("変更あり"), false)
    } else {
        (String::new(), false)
    }
}

fn render(app: &AppWindow) {
    D.with(|d| {
        let d = d.borrow();
        let rows: Vec<ImportRow> = d
            .sessions
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let path = v.get("path").and_then(Value::as_str).unwrap_or_default();
                let (mut status, imported) = status_of(v);
                if let Some(s) = d.status.get(i).filter(|s| !s.is_empty()) {
                    status = s.clone();
                }
                ImportRow {
                    source: source_label(
                        v.get("source").and_then(Value::as_str).unwrap_or_default(),
                    )
                    .into(),
                    project: v
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(last_part)
                        .unwrap_or_default()
                        .into(),
                    title: v
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| last_part(path))
                        .into(),
                    date: date_label(v.get("modified").and_then(Value::as_i64).unwrap_or(0)).into(),
                    size: size_label(v.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0))
                        .into(),
                    status: status.into(),
                    imported,
                    checked: d.checked.get(i).copied().unwrap_or(false),
                }
            })
            .collect();
        let mems: Vec<MemoryRow> = d
            .memories
            .iter()
            .map(|v| {
                let path = v.get("path").and_then(Value::as_str).unwrap_or_default();
                let parent = std::path::Path::new(path)
                    .parent()
                    .map(|p| last_part(&p.to_string_lossy()))
                    .unwrap_or_default();
                MemoryRow {
                    source: source_label(
                        v.get("source").and_then(Value::as_str).unwrap_or_default(),
                    )
                    .into(),
                    name: format!("{parent}/{}", last_part(path)).into(),
                    project: v
                        .get("cwd")
                        .and_then(Value::as_str)
                        .map(last_part)
                        .unwrap_or_default()
                        .into(),
                    date: date_label(v.get("modified").and_then(Value::as_i64).unwrap_or(0)).into(),
                    size: size_label(v.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0))
                        .into(),
                }
            })
            .collect();
        let st = app.global::<ImportState>();
        st.set_checked_count(d.checked.iter().filter(|c| **c).count() as i32);
        st.set_sessions(ModelRc::from(Rc::new(VecModel::from(rows))));
        st.set_memories(ModelRc::from(Rc::new(VecModel::from(mems))));
    });
}

/// The section was opened: find what can be imported.
pub(crate) fn open(app: &AppWindow) {
    let st = app.global::<ImportState>();
    if st.get_running() {
        return;
    }
    st.set_loading(true);
    rpc("spage.import.detect", "inocode/import/detect", json!({}));
}

fn next(app: &AppWindow) {
    let st = app.global::<ImportState>();
    let job = D.with(|d| {
        let mut d = d.borrow_mut();
        let i = d.queue.pop_front()?;
        let v = d.sessions.get(i)?.clone();
        d.status[i] = crate::i18n::tr("インポート中…");
        Some((i, v, d.done + 1, d.total))
    });
    let Some((i, v, n, total)) = job else {
        let (done, failed, analyse, found) = D.with(|d| {
            let d = d.borrow();
            (d.done, d.failed, d.analyse, d.found)
        });
        st.set_running(false);
        let verb = if analyse {
            crate::i18n::tr("分析")
        } else {
            crate::i18n::tr("インポート")
        };
        let mut text = if failed > 0 {
            crate::i18n::trf(
                "{} 件を{}しました。失敗 {} 件",
                &[&(done - failed), &verb, &failed],
            )
        } else {
            crate::i18n::trf("{} 件を{}しました", &[&done, &verb])
        };
        if analyse {
            text.push_str(&crate::i18n::trf(
                "。知識タブの候補に、失敗 {} 件・ルール {} 件・手順 {} 件・概要 {} 件",
                &[&found[0], &found[1], &found[2], &found[3]],
            ));
        }
        st.set_progress(text.into());
        crate::sidebar::refresh();
        render(app);
        return;
    };
    let analyse = D.with(|d| d.borrow().analyse);
    st.set_progress(
        format!(
            "{} {n} / {total}",
            if analyse {
                crate::i18n::tr("分析中")
            } else {
                crate::i18n::tr("インポート中")
            }
        )
        .into(),
    );
    render(app);
    if analyse {
        if let Some(thread) = v.get("threadId").and_then(Value::as_str) {
            D.with(|d| d.borrow_mut().status[i] = crate::i18n::tr("分析中…"));
            render(app);
            analyse_thread(i, thread);
            return;
        }
    }
    rpc(
        &format!("spage.import.run:{i}"),
        "inocode/import/run",
        json!({ "path": v.get("path"), "source": v.get("source") }),
    );
}

/// Asks inocode-server to analyse the imported `thread` with the composer's model.
fn analyse_thread(i: usize, thread: &str) {
    let (provider, model) = crate::state::STATE.with(|s| {
        let st = s.borrow();
        let visible = crate::state::visible_models(&st);
        crate::state::selected_model(&st, &visible)
            .map(|m| (m.provider.clone(), m.id.clone()))
            .unzip()
    });
    rpc(
        &format!("spage.import.analyse:{i}"),
        "inocode/import/analyse",
        json!({ "threadId": thread, "provider": provider, "model": model }),
    );
}

fn extraction_prompt(source: &str) -> String {
    format!(
        "このセッションは {source} からインポートした履歴です。履歴を読み、後で役に立つものを InoCode のツールで記録してください。\n{}",
        RECORD_WHAT
    )
}

const RECORD_WHAT: &str = "- 失敗した操作(実行したこと、結果、失敗した条件、避け方): kb_propose(kind: failure)\n\
- 調べて分かった事実や、まとめておく価値のある内容: kb_propose(kind: fact または page)\n\
- 出典(URL やファイル)のある主張: record_evidence\n\
- ユーザーが「今後〜しない」のように決めた決まり: kb_prohibit(ユーザーの言葉をそのまま引用)\n\
先に search_knowledge と search_evidence で既にあるものを確かめ、同じものは記録しないでください。最後に、記録したものを短く報告してください。";

fn close_settings(app: &AppWindow) {
    app.global::<SettingsPageState>().set_open(false);
}

pub(crate) fn install(app: &AppWindow) {
    let st = app.global::<ImportState>();
    let weak = app.as_weak();
    st.on_detect(move || {
        if let Some(app) = weak.upgrade() {
            open(&app);
        }
    });
    let weak = app.as_weak();
    st.on_toggle(move |i| {
        let Some(app) = weak.upgrade() else { return };
        D.with(|d| {
            if let Some(c) = d.borrow_mut().checked.get_mut(i as usize) {
                *c = !*c;
            }
        });
        render(&app);
    });
    let weak = app.as_weak();
    st.on_toggle_all(move || {
        let Some(app) = weak.upgrade() else { return };
        D.with(|d| {
            let mut d = d.borrow_mut();
            // All the ones not imported yet; again: none.
            let open: Vec<bool> = d.sessions.iter().map(|v| !status_of(v).1).collect();
            let all = d
                .checked
                .iter()
                .zip(&open)
                .filter(|(_, o)| **o)
                .all(|(c, _)| *c);
            d.checked = open.iter().map(|o| *o && !all).collect();
        });
        render(&app);
    });
    for analyse in [false, true] {
        let weak = app.as_weak();
        let start = move || {
            let Some(app) = weak.upgrade() else { return };
            let n = D.with(|d| {
                let mut d = d.borrow_mut();
                let picked: VecDeque<usize> = d
                    .checked
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c)
                    .map(|(i, _)| i)
                    .collect();
                d.total = picked.len();
                d.done = 0;
                d.failed = 0;
                d.analyse = analyse;
                d.found = [0; 4];
                d.queue = picked;
                d.total
            });
            if n == 0 {
                return;
            }
            app.global::<ImportState>().set_running(true);
            next(&app);
        };
        if analyse {
            st.on_analyse(start);
        } else {
            st.on_run(start);
        }
    }
    let weak = app.as_weak();
    st.on_open(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let id = D.with(|d| {
            d.borrow()
                .sessions
                .get(i as usize)
                .and_then(|v| v.get("threadId"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        if let Some(id) = id {
            close_settings(&app);
            app.global::<AppState>().invoke_open_thread(id.into());
        }
    });
    let weak = app.as_weak();
    st.on_extract_memory(move |i| {
        let Some(app) = weak.upgrade() else { return };
        let Some(m) = D.with(|d| d.borrow().memories.get(i as usize).cloned()) else {
            return;
        };
        let path = memory_path(&m);
        if crate::hosts::remote() {
            rpc(
                &format!("spage.import.memory:{path}"),
                "fs/readFile",
                json!({ "path": path }),
            );
        } else {
            extract_memory(
                &app,
                &m,
                std::fs::read_to_string(&path).map_err(|e| e.to_string()),
            );
        }
    });
    let weak = app.as_weak();
    st.on_extract(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<ImportState>();
        // inocode-server extracts by itself when told to start; the other server is asked in the chat.
        if crate::client::legacy() {
            let Some((id, source)) = D.with(|d| d.borrow_mut().asking.take()) else {
                return;
            };
            st.set_ask(false);
            rpc(
                "spage.import.decide",
                "inocode/import/decide",
                json!({ "threadId": id, "decision": "started" }),
            );
            app.invoke_submit(extraction_prompt(&source).into());
            return;
        }
        let Some((
            id,
            Chosen {
                provider,
                id: model,
                name: label,
            },
        )) = D.with(|d| {
            let d = d.borrow();
            let chosen = d.ask_model.clone()?;
            Some((d.asking.as_ref()?.0.clone(), chosen))
        })
        else {
            return;
        };
        D.with(|d| d.borrow_mut().drawing_with = label.clone());
        st.set_ask_text(crate::i18n::trf("{} で抽出しています…", &[&label]).into());
        st.set_ask_busy(true);
        rpc(
            &format!("spage.import.extract:{id}"),
            "inocode/import/decide",
            json!({ "threadId": id, "decision": "started", "provider": provider, "model": model }),
        );
    });
    let weak = app.as_weak();
    st.on_dismiss(move || {
        let Some(app) = weak.upgrade() else { return };
        D.with(|d| d.borrow_mut().asking = None);
        let st = app.global::<ImportState>();
        st.set_ask(false);
        st.set_ask_done(false);
    });
    for (decision, quiet) in [("later", false), ("declined", true)] {
        let weak = app.as_weak();
        let f = move || {
            let Some(app) = weak.upgrade() else { return };
            let Some((id, _)) = D.with(|d| d.borrow_mut().asking.take()) else {
                return;
            };
            app.global::<ImportState>().set_ask(false);
            rpc(
                "spage.import.decide",
                "inocode/import/decide",
                json!({ "threadId": id, "decision": decision }),
            );
        };
        if quiet {
            st.on_quiet(f);
        } else {
            st.on_later(f);
        }
    }
}

/// A thread became the active one: a new session opened for a memory file gets its message; an
/// imported one is asked about once.
pub(crate) fn on_thread_active(app: &AppWindow, id: &str, title: &str) {
    let st = app.global::<ImportState>();
    st.set_ask(false);
    st.set_ask_busy(false);
    st.set_ask_done(false);
    D.with(|d| d.borrow_mut().asking = None);
    if title.is_empty() {
        if let Some(prompt) = D.with(|d| d.borrow_mut().pending_prompt.take()) {
            app.invoke_submit(prompt.into());
        }
        return;
    }
    rpc(
        &format!("spage.import.state:{id}"),
        "inocode/import/state",
        json!({ "threadId": id }),
    );
}

fn ask_text(source: &str, estimate: &str, tokens: i64) -> String {
    let mut t = crate::i18n::trf(
        "このセッションは {} からインポートしました。失敗・事実・出典・禁止事項を抽出しますか?",
        &[&source],
    );
    if tokens > 0 {
        let size = if tokens >= 10_000 {
            crate::i18n::trf("約 {} 万トークン", &[&(tokens / 10_000)])
        } else {
            crate::i18n::trf("約 {} トークン", &[&tokens])
        };
        t.push_str(&crate::i18n::trf(" 入力 {}", &[&size]));
        if !estimate.is_empty() {
            t.push_str(&format!(": {estimate}"));
        }
    }
    t
}

/// The model that draws unless another is chosen: the one the conversation used in the other
/// harness when InoCode has it, else the composer's. Also whether InoCode has the origin model.
fn drawing_model(
    visible: &[&crate::client::ModelInfo],
    origin: &str,
    selected: Option<&crate::client::ModelInfo>,
) -> (Option<Chosen>, bool) {
    let chosen = |m: &crate::client::ModelInfo, name: String| Chosen {
        provider: m.provider.clone(),
        id: m.id.clone(),
        name,
    };
    match visible
        .iter()
        .find(|m| !origin.is_empty() && m.id == origin)
    {
        Some(m) => (
            Some(chosen(m, crate::i18n::trf("{}（取り込み元）", &[&m.name]))),
            true,
        ),
        None => (selected.map(|m| chosen(m, m.name.clone())), false),
    }
}

/// The provider and id of the model that draws.
pub(crate) fn chosen() -> Option<(String, String)> {
    D.with(|d| {
        let d = d.borrow();
        d.ask_model
            .as_ref()
            .map(|m| (m.provider.clone(), m.id.clone()))
    })
}

pub(crate) fn choose(app: &AppWindow, model: Chosen) {
    app.global::<ImportState>()
        .set_ask_model(model.name.clone().into());
    D.with(|d| d.borrow_mut().ask_model = Some(model));
}

/// `inocode/import/extraction`: how far drawing from the thread on the question bar is.
pub(crate) fn on_notify(app: &AppWindow, method: &str, params: &Value) {
    if method != "inocode/import/extraction"
        || params.get("state").and_then(Value::as_str) != Some("running")
    {
        return;
    }
    let thread = params.get("threadId").and_then(Value::as_str);
    let (asked, label) = D.with(|d| {
        let d = d.borrow();
        (
            d.asking.as_ref().map(|a| a.0.clone()),
            d.drawing_with.clone(),
        )
    });
    let st = app.global::<ImportState>();
    if asked.as_deref() != thread || !st.get_ask_busy() {
        return;
    }
    let n = |k: &str| params.get(k).and_then(Value::as_i64).unwrap_or(0);
    st.set_ask_text(
        crate::i18n::trf(
            "{} で抽出しています… 会話を {} 部分に分け、{} 部分目を読んでいます。",
            &[&label, &n("parts"), &n("part")],
        )
        .into(),
    );
}

fn memory_path(memory: &Value) -> String {
    memory["path"].as_str().unwrap_or_default().to_string()
}

/// Starts a session that records what is useful of the memory file `m`, whose content is `text`.
fn extract_memory(app: &AppWindow, m: &Value, text: Result<String, String>) {
    let path = memory_path(m);
    let source = source_label(m.get("source").and_then(Value::as_str).unwrap_or_default());
    let text = match text {
        Ok(t) => t,
        Err(e) => {
            app.global::<ImportState>()
                .set_progress(crate::i18n::trf("{} を読めません: {}", &[&path, &e]).into());
            return;
        }
    };
    let cwd = m
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| crate::state::STATE.with(|s| s.borrow().active_cwd.clone()));
    let prompt = format!(
        "次のファイルは {source} のメモリまたは指示のファイルです({path})。内容を読み、後で役に立つものを InoCode のツールで記録してください。\n{RECORD_WHAT}\n\n```markdown\n{text}\n```"
    );
    D.with(|d| d.borrow_mut().pending_prompt = Some(prompt));
    close_settings(app);
    crate::settings_page::send(Command::NewThreadIn(cwd));
}

/// Replies of the `spage.import.*` requests. True when it was one of them.
pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(rest) = tag.strip_prefix("spage.import.") else {
        return false;
    };
    let st = app.global::<ImportState>();
    if let Some(path) = rest.strip_prefix("memory:") {
        let memory = D.with(|d| {
            d.borrow()
                .memories
                .iter()
                .find(|m| memory_path(m) == path)
                .cloned()
        });
        if let Some(memory) = memory {
            let text = result.clone().map(|v| {
                let data = crate::side_panel::b64::decode(v["dataBase64"].as_str().unwrap_or(""));
                String::from_utf8_lossy(&data).into_owned()
            });
            extract_memory(app, &memory, text);
        }
        return true;
    }
    if rest == "detect" {
        st.set_loading(false);
        match result {
            Ok(v) => {
                let sessions = v
                    .get("sessions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let memories = v
                    .get("memories")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                D.with(|d| {
                    let mut d = d.borrow_mut();
                    d.checked = vec![false; sessions.len()];
                    d.status = vec![String::new(); sessions.len()];
                    d.sessions = sessions;
                    d.memories = memories;
                });
                st.set_progress("".into());
            }
            Err(e) => st.set_progress(crate::i18n::trf("検出できませんでした: {}", &[&e]).into()),
        }
        render(app);
    } else if let Some(i) = rest
        .strip_prefix("run:")
        .and_then(|i| i.parse::<usize>().ok())
    {
        let analyse = D.with(|d| {
            let mut d = d.borrow_mut();
            let thread = match result {
                Ok(v) => {
                    if let Some(s) = d.sessions.get_mut(i) {
                        if let (Some(o), Some(t)) = (s.as_object_mut(), v.get("threadId").cloned())
                        {
                            o.insert("threadId".into(), t);
                            o.insert("changed".into(), Value::Bool(false));
                        }
                    }
                    d.status[i] = String::new();
                    v.get("threadId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }
                Err(e) => {
                    d.failed += 1;
                    d.status[i] = e.clone();
                    None
                }
            };
            match (d.analyse, thread) {
                (true, Some(thread)) => {
                    d.status[i] = crate::i18n::tr("分析中…");
                    Some(thread)
                }
                (_, thread) => {
                    d.done += 1;
                    if thread.is_some() {
                        d.checked[i] = false;
                    }
                    None
                }
            }
        });
        match analyse {
            Some(thread) => {
                render(app);
                analyse_thread(i, &thread);
            }
            None => next(app),
        }
    } else if let Some(i) = rest
        .strip_prefix("analyse:")
        .and_then(|i| i.parse::<usize>().ok())
    {
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.done += 1;
            match result {
                Ok(v) => {
                    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
                    let found = [n("lessons"), n("rules"), n("procedures"), n("overviews")];
                    for (sum, n) in d.found.iter_mut().zip(found) {
                        *sum += n;
                    }
                    d.status[i] = crate::i18n::tr("分析済み");
                    d.checked[i] = false;
                }
                Err(e) => {
                    d.failed += 1;
                    d.status[i] = e.clone();
                }
            }
        });
        next(app);
    } else if let Some(id) = rest.strip_prefix("state:") {
        let Ok(v) = result else { return true };
        if v.get("ask").and_then(Value::as_bool) != Some(true) {
            return true;
        }
        let source =
            source_label(v.get("source").and_then(Value::as_str).unwrap_or_default()).to_string();
        let tokens = v.get("contextTokens").and_then(Value::as_i64).unwrap_or(0);
        let origin = v.get("model").and_then(Value::as_str).unwrap_or_default();
        let (chosen, origin_usable) = crate::state::STATE.with(|s| {
            let s = s.borrow();
            let visible = crate::state::visible_models(&s);
            let selected = crate::state::selected_model(&s, &visible);
            drawing_model(&visible, origin, selected)
        });
        let mut text = ask_text(&source, "", tokens);
        if !origin.is_empty() && !origin_usable {
            text.push_str(&crate::i18n::trf(
                " 取り込み元のモデル {} は InoCode で使えないため、別のモデルを選んでください。",
                &[&origin],
            ));
        }
        st.set_ask_model(
            chosen
                .as_ref()
                .map(|m| m.name.clone())
                .unwrap_or_default()
                .into(),
        );
        D.with(|d| {
            let mut d = d.borrow_mut();
            d.asking = Some((id.to_string(), source.clone()));
            d.context_tokens = tokens;
            d.ask_model = chosen;
        });
        st.set_ask_text(text.into());
        st.set_ask_busy(false);
        st.set_ask_done(false);
        st.set_ask(true);
        // What it would take of the windows, from the recent use of the chosen model.
        let model = crate::state::STATE.with(|s| {
            let s = s.borrow();
            let visible = crate::state::visible_models(&s);
            crate::state::selected_model(&s, &visible).map(|m| m.id.clone())
        });
        if let (Some(model), true) = (model, tokens > 0) {
            rpc(
                "spage.import.estimate",
                "inocode/stats/estimate",
                json!({ "model": model, "days": 3, "tokens": { "uncachedInput": tokens, "cachedInput": 0, "output": 0 } }),
            );
        }
    } else if let Some(id) = rest.strip_prefix("extract:") {
        if D.with(|d| d.borrow().asking.as_ref().map(|a| a.0.as_str()) != Some(id)) {
            return true;
        }
        let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
        st.set_ask_text(
            match result {
                Ok(v) if ["lessons", "rules", "procedures", "overviews"].iter().all(|k| n(v, k) == 0) => {
                    crate::i18n::tr("抽出しました。保存する項目はありませんでした。")
                }
                Ok(v) => crate::i18n::trf(
                    "抽出しました: 失敗の教訓 {} 件、ルール {} 件、うまくいった手順 {} 件、プロジェクトの概要 {} 件。候補として保存され、確認するまで使用されません。",
                    &[&n(v, "lessons"), &n(v, "rules"), &n(v, "procedures"), &n(v, "overviews")],
                ),
                Err(e) => crate::i18n::trf("抽出できませんでした: {}。次にこのセッションを開いたときに、もう一度尋ねます。", &[&e]),
            }
            .into(),
        );
        st.set_ask_busy(false);
        st.set_ask_done(true);
    } else if rest == "estimate" {
        let Ok(v) = result else { return true };
        let Some((_, source)) = D.with(|d| d.borrow().asking.clone()) else {
            return true;
        };
        let tokens = D.with(|d| d.borrow().context_tokens);
        st.set_ask_text(ask_text(&source, &crate::tabs::estimate_label(v), tokens).into());
    }
    true
}

/// The window works with another machine now: what the one before said is dropped.
pub(crate) fn machine_changed(app: &AppWindow) {
    D.with(|d| *d.borrow_mut() = Data::default());
    app.global::<ImportState>().set_ask(false);
    render(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_origin_model_comes_first_and_is_chosen_else_the_composers() {
        let m = |provider: &str, id: &str, name: &str| crate::client::ModelInfo {
            id: id.into(),
            provider: provider.into(),
            name: name.into(),
            description: String::new(),
            efforts: vec![],
            default_effort: String::new(),
            hidden: false,
            is_default: false,
            programs: vec![],
            service_tiers: vec![],
            default_service_tier: None,
            min_version: None,
        };
        let (a, b) = (
            m("claude", "claude-opus-5-5", "Opus"),
            m("openai", "gpt-6-sol", "Sol"),
        );
        let visible = [&a, &b];
        let (chosen, usable) = drawing_model(&visible, "claude-opus-5-5", Some(&b));
        assert_eq!(
            (chosen.unwrap().name.as_str(), usable),
            ("Opus（取り込み元）", true)
        );
        let (chosen, usable) = drawing_model(&visible, "claude-old", Some(&b));
        assert_eq!((chosen.unwrap().id.as_str(), usable), ("gpt-6-sol", false));
        assert_eq!(drawing_model(&visible, "", None), (None, false));
    }

    #[test]
    fn dates_sizes_and_the_question() {
        assert_eq!(date_label(1_794_663_921), "2026-11-14");
        assert_eq!(size_label(3 * (1 << 20) + 1), "3.0 MB");
        assert_eq!(last_part("D:\\work\\ino-code\\"), "ino-code");
        assert_eq!(
            ask_text("Codex", "5時間枠 約 1%、週枠 約 0.2%、約 30 秒", 123_456),
            "このセッションは Codex からインポートしました。失敗・事実・出典・禁止事項を抽出しますか? 入力 約 12 万トークン: 5時間枠 約 1%、週枠 約 0.2%、約 30 秒"
        );
    }
}
