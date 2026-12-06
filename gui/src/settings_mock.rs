//! Settings sections of the engine's features that the server protocol of this GUI does not reach
//! yet: roles, the allow list, language and translation, camera and microphone. Their values are
//! sample data kept in memory, so the screens can be seen and tried before they are wired.

use crate::settings_page::row;
use crate::SRow;
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const MODELS: [&str; 5] = ["Claude Opus 5.5", "Claude Sonnet 5.5", "Claude Haiku 5.5", "GPT luna", "DeepAI（無料）"];
const NONE: &str = "使わない";

/// (id, label, description, the sample model)
const ROLES: [(&str, &str, &str, &str); 6] = [
    ("review", "審査", "自動の承認モードで、道具の呼び出しを審査します。", "Claude Haiku 5.5"),
    ("compact", "圧縮", "会話を圧縮するときの要約を書きます。", "Claude Haiku 5.5"),
    ("explore", "探索", "explore の調べものに答えます。", "Claude Haiku 5.5"),
    ("check", "判定", "目標を達成したかを確かめます。", "Claude Sonnet 5.5"),
    ("colleague", "同僚", "作業が止まって見えるときに助言します。", "GPT luna"),
    ("refused", "断られたとき", "会話のモデルが断ったターンに、代わりに答えます。", "GPT luna"),
];

const LANGUAGES: [&str; 4] = ["自動", "日本語", "English", "中文"];
const CAMERAS: [&str; 2] = ["内蔵カメラ", "USB カメラ"];
const MICS: [&str; 2] = ["内蔵マイク", "ヘッドセット"];

thread_local! {
    static VALUES: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    static SWITCHES: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
}

fn value(id: &str, default: &str) -> String {
    VALUES.with(|v| v.borrow().get(id).cloned().unwrap_or_else(|| default.to_string()))
}

fn switch(id: &str, default: bool) -> bool {
    SWITCHES.with(|v| v.borrow().get(id).copied().unwrap_or(default))
}

fn choice(id: &str, title: &str, desc: &str, current: &str, opts: &[&str]) -> SRow {
    let mut r = row(id, title, desc, current, 3, false);
    r.cur = opts.iter().position(|o| *o == current).unwrap_or(0) as i32;
    let list: Vec<SharedString> = opts.iter().map(|o| SharedString::from(*o)).collect();
    r.opts = ModelRc::from(Rc::new(VecModel::from(list)));
    r
}

fn options(id: &str) -> Vec<&'static str> {
    if id.starts_with("mock:role:") {
        let mut o = vec![NONE];
        o.extend(MODELS);
        return o;
    }
    match id {
        "mock:lang:reply" => LANGUAGES.to_vec(),
        "mock:lang:model" => MODELS.to_vec(),
        "mock:dev:camera" => CAMERAS.to_vec(),
        "mock:dev:mic" => MICS.to_vec(),
        "mock:dev:transcribe" => MODELS.to_vec(),
        _ => Vec::new(),
    }
}

pub(crate) fn roles_rows() -> Vec<SRow> {
    let mut rows = vec![row("", "役ごとのモデル", "", "", 6, false)];
    for (id, label, desc, model) in ROLES {
        let key = format!("mock:role:{id}");
        let cur = value(&key, model);
        rows.push(choice(&key, label, desc, &cur, &options(&key)));
    }
    rows
}

pub(crate) fn allow_rows() -> Vec<SRow> {
    let mut rows = vec![row("", "使ってよいモデル", "", "", 6, false)];
    for (i, m) in MODELS.iter().enumerate() {
        let key = format!("mock:allow:model:{m}");
        rows.push(row(&key, m, "", "", 1, switch(&key, i != 0)));
    }
    rows.push(row("", "使ってよいリポジトリ", "", "", 6, false));
    for repo in ["mouseos/inocode", "mouseos/inocode-plugins"] {
        rows.push(row(&format!("mock:allow:repo:{repo}"), repo, "", "外す", 2, false));
    }
    rows.push(row("mock:allow:repo-add", "リポジトリを追加", "", "追加", 2, false));
    rows
}

pub(crate) fn language_rows() -> Vec<SRow> {
    vec![
        row("", "返答", "", "", 6, false),
        choice("mock:lang:reply", "返答の言語", "自動のときは、送った文の言語で返します。", &value("mock:lang:reply", "自動"), &LANGUAGES),
        row("", "思考の翻訳", "", "", 6, false),
        row("mock:lang:think", "思考を翻訳して表示", "モデルの思考が返答の言語と違うとき、訳を並べて出します。", "", 1, switch("mock:lang:think", true)),
        choice("mock:lang:model", "翻訳のモデル", "", &value("mock:lang:model", "Claude Haiku 5.5"), &MODELS),
    ]
}

pub(crate) fn device_rows() -> Vec<SRow> {
    vec![
        row("", "機器", "", "", 6, false),
        choice("mock:dev:camera", "カメラ", "", &value("mock:dev:camera", CAMERAS[0]), &CAMERAS),
        choice("mock:dev:mic", "マイク", "", &value("mock:dev:mic", MICS[0]), &MICS),
        row("", "文字起こし", "", "", 6, false),
        choice("mock:dev:transcribe", "文字起こしのモデル", "録音を文字にして入力欄に入れます。", &value("mock:dev:transcribe", "GPT luna"), &MODELS),
    ]
}

/// Keeps a choice made on one of these screens. False when the row is not one of them.
pub(crate) fn choose(id: &str, index: usize) -> bool {
    if !id.starts_with("mock:") {
        return false;
    }
    if let Some(v) = options(id).get(index) {
        VALUES.with(|m| m.borrow_mut().insert(id.to_string(), v.to_string()));
    }
    true
}

/// Keeps a switch turned on one of these screens. False when the row is not one of them.
pub(crate) fn toggle(id: &str, on: bool) -> bool {
    if !id.starts_with("mock:") {
        return false;
    }
    SWITCHES.with(|m| m.borrow_mut().insert(id.to_string(), on));
    true
}
