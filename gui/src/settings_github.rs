//! The settings page of the person's private GitHub repository: the sign-in, the shared settings,
//! the backup of the chats and the list of machines (docs/evidence/github-sync.md).

use crate::i18n::{tr, trf};
use crate::settings_page::{row, rpc, set_rows};
use crate::*;
use serde_json::{json, Value};

const SIGN_IN: &str = "github:login";
const SIGN_OUT: &str = "github:logout";
const CODE: &str = "github:code";
const CREATE: &str = "github:create";
const ALLOW: &str = "github:allow";
const CHECK: &str = "github:check";
const SETTINGS: &str = "github:settings";
const CONFLICT: &str = "github:conflict";
const ADDRESSES: &str = "github:addresses";
const PASSPHRASE: &str = "github:passphrase";
const CHATS: &str = "github:chats";
const AUTO: &str = "github:auto";
const REGISTER: &str = "github:register";
const MACHINE: &str = "github:machine:";

const CREATE_URL: &str = "https://github.com/new?name=inocode-sync&visibility=private";
const ALLOW_URL: &str = "https://github.com/apps/inocode-sync/installations/new";
/// As the server asks of the first one.
const PASSPHRASE_MIN: usize = 12;

#[derive(Default)]
struct Data {
    /// `github/status`; Null until it answered.
    status: Value,
    /// `github/machines`.
    machines: Value,
    /// The answer of `github/settings` that waits for the person's choice.
    question: Value,
    /// The row whose request runs.
    busy: String,
    /// What the last request of a row came to, by the row.
    told: Option<(String, String)>,
}

thread_local! {
    static D: RefCell<Data> = RefCell::new(Data::default());
    static POLL: slint::Timer = slint::Timer::default();
}

pub(crate) fn machine_changed() {
    POLL.with(|p| p.stop());
    D.with(|d| *d.borrow_mut() = Data::default());
}

pub(crate) fn open() {
    machine_changed();
    read();
}

fn read() {
    rpc("spage.github.status", "github/status", json!({}));
}

fn show(app: &AppWindow) {
    if crate::settings_page::github_shown(app) {
        set_rows(app, D.with(|d| rows(&d.borrow())));
    }
}

/// Runs the request of the row `id`; one at a time.
fn start(app: &AppWindow, id: &str, method: &str, params: Value) {
    let free = D.with(|d| {
        let mut d = d.borrow_mut();
        let free = d.busy.is_empty();
        if free {
            d.busy = id.into();
            d.told = None;
        }
        free
    });
    if free {
        rpc(&format!("spage.github.done:{id}"), method, params);
        show(app);
    }
}

fn tell(app: &AppWindow, id: &str, text: String) {
    D.with(|d| d.borrow_mut().told = Some((id.into(), text)));
    show(app);
}

fn two(id: &str, title: &str, desc: &str, value: &str, buttons: [String; 2]) -> SRow {
    let mut r = row(id, title, desc, value, 11, false);
    r.opts = strings(buttons.to_vec());
    r
}

fn heading(title: &str) -> SRow {
    row("", title, "", "", 6, false)
}

fn error_text(error: &str) -> String {
    if error.contains("the passphrase is not the one") {
        tr("パスフレーズが違います")
    } else if error.contains("set the passphrase") {
        tr("先にパスフレーズを設定してください")
    } else if error.contains("sign in to GitHub again") {
        tr("GitHub にサインインしてください")
    } else {
        crate::errmsg::short(error)
    }
}

fn rows(d: &Data) -> Vec<SRow> {
    // What is said of a row: its progress, its result, or else `desc`.
    let said = |id: &str, desc: String| -> String {
        match &d.told {
            _ if d.busy == id => tr("実行中…"),
            Some((of, text)) if of == id => text.clone(),
            _ => desc,
        }
    };
    let account = d.status["account"].as_str();
    let repository = d.status["repository"].as_str();
    let title = tr("GitHub アカウント");
    let Some(account) = account else {
        let desc = tr(
            "自分のアカウントの非公開リポジトリで、設定の共有とチャットのバックアップをします。",
        );
        let mut rows = vec![row(
            SIGN_IN,
            &title,
            &said(SIGN_IN, desc),
            &tr("サインイン"),
            2,
            false,
        )];
        let sign_in = &d.status["sign_in"];
        match sign_in["status"].as_str() {
            Some("waiting") => rows.push(two(
                CODE,
                &tr("GitHub でこのコードを入力してください"),
                &tr("入力が終わると、自動で次に進みます。"),
                sign_in["user_code"].as_str().unwrap_or_default(),
                [tr("コピー"), tr("GitHub を開く")],
            )),
            Some("failed") => rows.push(row(
                "",
                &tr("サインインできませんでした"),
                &error_text(sign_in["error"].as_str().unwrap_or_default()),
                "",
                0,
                false,
            )),
            _ => {}
        }
        return rows;
    };
    let mut rows = vec![row(
        SIGN_OUT,
        &title,
        &match repository {
            Some(name) => trf("{}（非公開）", &[&name]),
            None => account.to_string(),
        },
        &tr("サインアウト"),
        2,
        false,
    )];
    if repository.is_none() {
        let error = &d.status["error"];
        let why = error_text(error["message"].as_str().unwrap_or_default());
        let check = tr("確認");
        match error["code"].as_str() {
            Some("github_no_repository") => rows.extend([
                row(
                    CREATE,
                    &tr("非公開リポジトリ inocode-sync を作成"),
                    &tr("名前と「非公開」が入力済みのページが開きます。"),
                    &tr("GitHub で作成"),
                    2,
                    false,
                ),
                row(
                    ALLOW,
                    &tr("InoCode Sync にアクセスを許可"),
                    &tr("inocode-sync だけを選んでください。ほかのリポジトリには入れません。"),
                    &tr("GitHub で許可"),
                    2,
                    false,
                ),
                row(
                    CHECK,
                    &tr("終わったら確認してください"),
                    &said(CHECK, String::new()),
                    &check,
                    2,
                    false,
                ),
            ]),
            Some("github_public") => rows.push(row(
                CHECK,
                &tr("inocode-sync が公開になっています"),
                &said(
                    CHECK,
                    tr("GitHub で非公開に変更してから確認してください。公開の間は何も送りません。"),
                ),
                &check,
                2,
                false,
            )),
            Some("github_sign_in") => rows.push(row(
                SIGN_IN,
                &tr("もう一度サインインしてください"),
                &said(SIGN_IN, why),
                &tr("サインイン"),
                2,
                false,
            )),
            _ => rows.push(row(
                CHECK,
                &tr("GitHub に接続できませんでした"),
                &said(CHECK, why),
                &check,
                2,
                false,
            )),
        }
        return rows;
    }

    rows.push(heading(&tr("設定の共有")));
    rows.push(row(
        SETTINGS,
        &tr("プロバイダー、モデル、役割、コンボ"),
        &said(
            SETTINGS,
            tr("サインイン情報、パスワード、ポートは送りません。"),
        ),
        &tr("同期"),
        2,
        false,
    ));
    match d.question["outcome"].as_str() {
        Some("conflict") => {
            let sections: Vec<String> = d.question["sections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|one| Some(section_name(one.as_str()?)))
                .collect();
            rows.push(two(
                CONFLICT,
                &tr("設定が両方で変更されています"),
                &said(CONFLICT, trf("違う項目：{}", &[&sections.join(", ")])),
                "",
                [tr("この PC の設定を使う"), tr("GitHub の設定を使う")],
            ));
        }
        Some("addresses") => {
            for (id, one) in d.question["providers"].as_object().into_iter().flatten() {
                let address = one["there"].as_str().unwrap_or_default();
                rows.push(row("", id, address, "", 0, false));
            }
            rows.push(two(
                ADDRESSES,
                &tr("この PC で使っていない接続先があります"),
                &said(
                    ADDRESSES,
                    tr("使うと、この PC の API キーやサインイン情報が上の接続先に送られます。覚えのない接続先は使わないでください。"),
                ),
                "",
                [tr("この接続先を使わない"), tr("この接続先を使う")],
            ));
        }
        _ => {}
    }

    rows.push(heading(&tr("チャットのバックアップ")));
    let set = d.status["passphrase_set"].as_bool() == Some(true);
    rows.push(row(
        PASSPHRASE,
        &tr("パスフレーズ"),
        &said(
            PASSPHRASE,
            tr("12 文字以上。忘れるとバックアップを復元できません。"),
        ),
        &if set {
            tr("保存済み")
        } else {
            tr("未設定")
        },
        9,
        false,
    ));
    rows.push(two(
        CHATS,
        &tr("バックアップ"),
        &said(
            CHATS,
            tr("暗号化してから、変更のあったチャットだけを送ります。"),
        ),
        "",
        [tr("復元"), tr("バックアップ")],
    ));

    rows.push(row(
        AUTO,
        &tr("自動バックアップ"),
        &said(AUTO, auto_text(&d.status, set, chrono::Local::now())),
        "",
        1,
        d.status["auto_backup"] == true,
    ));

    rows.push(heading("PC"));
    let machines = || d.machines["machines"].as_array().into_iter().flatten();
    let here = machines().any(|one| one["here"] == true);
    rows.push(row(
        REGISTER,
        &tr("この PC を登録"),
        &said(
            REGISTER,
            tr("ほかの PC の一覧に表示されます。リモート接続はオンになりません。"),
        ),
        &if here { tr("更新") } else { tr("登録") },
        2,
        false,
    ));
    for one in machines().filter(|one| one["here"] != true) {
        let text = |name: &str| one[name].as_str().unwrap_or_default().to_string();
        let id = format!("{MACHINE}{}", text("id"));
        let about = format!("{} · {}", text("os"), text("endpoint"));
        rows.push(row(
            &id,
            &text("name"),
            &said(&id, about),
            &match one["password_set"] == true {
                true => tr("パスワード保存済み"),
                false => tr("パスワード未設定"),
            },
            9,
            false,
        ));
    }
    rows
}

/// What the automatic backup does, and what the last one came to.
fn auto_text(status: &Value, set: bool, now: chrono::DateTime<chrono::Local>) -> String {
    if !set {
        return tr("先にパスフレーズを設定してください");
    }
    let what = tr("1 時間ごとに、変更のあったチャットを暗号化して送ります。");
    let last = &status["last_backup"];
    let Some(at) = last["at"].as_i64().and_then(crate::operations_page::local) else {
        return what;
    };
    let day = crate::operations_page::day_label(at, now);
    let time = at.format("%-H:%M");
    let result = match last["error"]["message"].as_str().or(last["error"].as_str()) {
        Some(error) => trf("前回 {} {} · 失敗: {}", &[&day, &time, &error_text(error)]),
        None => trf(
            "前回 {} {} · {} 件",
            &[&day, &time, &last["sent"].as_i64().unwrap_or(0)],
        ),
    };
    format!("{what}{result}")
}

/// The switch of the automatic backup.
pub(crate) fn toggle(app: &AppWindow, id: &str, on: bool) -> bool {
    if id != AUTO {
        return false;
    }
    if on && D.with(|d| d.borrow().status["passphrase_set"] != true) {
        show(app);
    } else {
        let params = json!({ "server": { "github_backup": on } });
        start(app, id, "settings/set", params);
    }
    true
}

fn section_name(section: &str) -> String {
    match section {
        "providers" => tr("プロバイダー"),
        "default" => tr("既定のモデル"),
        "roles" => tr("役割"),
        "compaction" => tr("会話の圧縮"),
        "combos" => tr("コンボ"),
        other => other.into(),
    }
}

pub(crate) fn action(app: &AppWindow, id: &str) -> bool {
    match id {
        SIGN_IN => start(app, id, "github/login", json!({})),
        SIGN_OUT => start(app, id, "github/logout", json!({})),
        CREATE => crate::settings_page::open_url(CREATE_URL),
        ALLOW => crate::settings_page::open_url(ALLOW_URL),
        CHECK => start(app, id, "github/status", json!({})),
        SETTINGS => {
            D.with(|d| d.borrow_mut().question = Value::Null);
            start(app, id, "github/settings", json!({}));
        }
        REGISTER => start(app, id, "github/register", json!({})),
        _ => return false,
    }
    true
}

/// A row with two buttons.
pub(crate) fn choose(app: &AppWindow, id: &str, index: usize) -> bool {
    let second = index == 1;
    match id {
        CODE => {
            let sign_in = D.with(|d| d.borrow().status["sign_in"].clone());
            let text = |name: &str| sign_in[name].as_str().unwrap_or_default().to_string();
            if second {
                crate::settings_page::open_url(&text("url"));
            } else if let Err(e) = crate::platform::copy_text(text("user_code")) {
                tell(app, SIGN_IN, crate::errmsg::short(&e));
            }
        }
        CONFLICT => {
            let side = if second { "there" } else { "here" };
            start(app, id, "github/settings", json!({ "use": side }));
        }
        ADDRESSES if second => {
            let confirm = D.with(|d| d.borrow().question["confirm"].clone());
            let params = json!({ "use": "there", "confirm": confirm });
            start(app, id, "github/settings", params);
        }
        ADDRESSES => {
            D.with(|d| d.borrow_mut().question = Value::Null);
            show(app);
        }
        CHATS => {
            let method = if second {
                "github/backup"
            } else {
                "github/restore"
            };
            start(app, id, method, json!({}));
        }
        _ => return false,
    }
    true
}

pub(crate) fn text(app: &AppWindow, id: &str, text: &str) -> bool {
    if id == PASSPHRASE {
        if text.chars().count() < PASSPHRASE_MIN {
            let short = tr("パスフレーズは 12 文字以上で入力してください");
            tell(app, id, short);
        } else {
            start(app, id, "github/passphrase", json!({ "passphrase": text }));
        }
        return true;
    }
    let Some(machine) = id.strip_prefix(MACHINE) else {
        return false;
    };
    if !text.is_empty() {
        let endpoint = D.with(|d| {
            d.borrow().machines["machines"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|one| one["id"] == machine)
                .map(|one| one["endpoint"].clone())
        });
        let params = json!({ "machine": machine, "password": text, "endpoint": endpoint });
        start(app, id, "github/machines/password", params);
    }
    true
}

/// Asks again while the code waits to be entered.
fn poll() {
    POLL.with(|p| {
        p.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_secs(2),
            read,
        )
    });
}

fn take_status(app: &AppWindow, status: &Value) {
    let ready = D.with(|d| {
        let mut d = d.borrow_mut();
        d.status = status.clone();
        d.status["repository"].is_string()
    });
    if status["account"].is_null() && status["sign_in"]["status"] == "waiting" {
        if crate::settings_page::github_shown(app) {
            poll();
        }
    } else if ready {
        rpc("spage.github.machines", "github/machines", json!({}));
    }
}

/// What the answer of the row `id` came to, in words; none when the page says it otherwise.
fn result_text(id: &str, answer: &Value) -> Option<String> {
    let count = |name: &str| answer[name].as_i64().unwrap_or(0);
    match id {
        SETTINGS | CONFLICT | ADDRESSES => match answer["outcome"].as_str()? {
            "sent" => Some(tr("この PC の設定を送りました")),
            "taken" => Some(tr("GitHub の設定を反映しました")),
            "same" => Some(tr("設定は同じです")),
            _ => None,
        },
        PASSPHRASE => Some(tr("保存しました")),
        CHATS if answer["sent"].is_number() => {
            let large = answer["too_large"].as_array().map_or(0, Vec::len);
            let sent = trf("{} 件を送りました", &[&count("sent")]);
            Some(match large {
                0 => sent,
                n => format!(
                    "{sent} · {}",
                    trf("{} 件は大きすぎるため送れませんでした", &[&n])
                ),
            })
        }
        CHATS => {
            let failed = answer["errors"].as_array().map_or(0, Vec::len);
            let done = trf(
                "{} 件を復元、{} 件に続きを追加しました",
                &[&count("restored"), &count("extended")],
            );
            Some(match failed {
                0 => done,
                n => format!("{done} · {}", trf("{} 件は復元できませんでした", &[&n])),
            })
        }
        REGISTER => Some(tr("登録しました")),
        _ => None,
    }
}

pub(crate) fn on_rpc(app: &AppWindow, tag: &str, result: &Result<Value, String>) -> bool {
    let Some(tag) = tag.strip_prefix("spage.github.") else {
        return false;
    };
    match (tag, result) {
        ("status", Ok(status)) => take_status(app, status),
        ("status", Err(e)) => {
            // An answer to nothing: the page has to say something.
            D.with(|d| {
                let mut d = d.borrow_mut();
                if d.status.is_null() {
                    d.status = json!({});
                }
                d.told = Some((SIGN_IN.into(), error_text(e)));
            });
        }
        ("machines", Ok(machines)) => D.with(|d| d.borrow_mut().machines = machines.clone()),
        ("machines", Err(e)) => {
            D.with(|d| d.borrow_mut().told = Some((REGISTER.into(), error_text(e))))
        }
        (tag, result) => {
            let Some(id) = tag.strip_prefix("done:") else {
                return true;
            };
            D.with(|d| {
                let mut d = d.borrow_mut();
                d.busy.clear();
                let answer = match result {
                    Ok(answer) => answer,
                    Err(e) => {
                        d.told = Some((id.into(), error_text(e)));
                        return;
                    }
                };
                // The answer to a question is told in the row the question came from.
                let of = match id {
                    CONFLICT | ADDRESSES => SETTINGS,
                    id => id,
                };
                d.told = result_text(id, answer).map(|text| (of.into(), text));
                match id {
                    SETTINGS | CONFLICT | ADDRESSES => {
                        let asks =
                            matches!(answer["outcome"].as_str(), Some("conflict" | "addresses"));
                        d.question = if asks { answer.clone() } else { Value::Null };
                    }
                    SIGN_IN => {
                        d.status = json!({ "sign_in": answer });
                    }
                    PASSPHRASE => d.status["passphrase_set"] = json!(true),
                    AUTO => {
                        d.status["auto_backup"] = answer["server"]["github_backup"].clone();
                    }
                    REGISTER => d.machines = answer.clone(),
                    _ => {}
                }
            });
            if let Ok(answer) = result {
                match id {
                    SIGN_IN => poll(),
                    SIGN_OUT => open(),
                    CHECK => take_status(app, answer),
                    _ if id.starts_with(MACHINE) => {
                        rpc("spage.github.machines", "github/machines", json!({}))
                    }
                    _ => {}
                }
                if answer["outcome"] == "taken" {
                    crate::model_init::refresh_providers();
                }
            }
        }
    }
    show(app);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(d: &Data) -> Vec<String> {
        rows(d)
            .iter()
            .filter(|r| r.kind != 6)
            .map(|r| r.id.to_string())
            .collect()
    }

    #[test]
    fn the_page_leads_from_the_sign_in_to_the_repository_and_then_offers_the_rest() {
        let mut d = Data {
            status: json!({ "account": null, "sign_in": null }),
            ..Data::default()
        };
        assert_eq!(ids(&d), [SIGN_IN]);
        d.status["sign_in"] = json!({ "status": "waiting", "user_code": "ABCD-1234" });
        assert_eq!(ids(&d), [SIGN_IN, CODE]);
        assert_eq!(rows(&d)[1].value, "ABCD-1234");
        d.status = json!({ "account": "someone",
            "error": { "code": "github_no_repository", "message": "" } });
        assert_eq!(ids(&d), [SIGN_OUT, CREATE, ALLOW, CHECK]);
        d.status["error"]["code"] = json!("github_public");
        assert_eq!(ids(&d), [SIGN_OUT, CHECK]);
        d.status = json!({ "account": "someone", "repository": "someone/inocode-sync" });
        d.machines = json!({ "machines": [
            { "id": "a", "here": true },
            { "id": "b", "name": "linux", "endpoint": "100.64.0.2:8788", "password_set": false },
        ] });
        let ready = [SIGN_OUT, SETTINGS, PASSPHRASE, CHATS, AUTO, REGISTER];
        let mut all: Vec<String> = ready.iter().map(|id| id.to_string()).collect();
        all.push(format!("{MACHINE}b"));
        assert_eq!(ids(&d), all);
        d.question = json!({ "outcome": "addresses", "confirm": "c",
            "providers": { "one": { "there": "https://elsewhere.test" } } });
        assert!(ids(&d).contains(&ADDRESSES.to_string()));
        assert!(rows(&d).iter().any(|r| r.desc == "https://elsewhere.test"));
    }
}
