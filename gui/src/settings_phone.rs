//! The settings page of the phone the window runs on: what the person gives the app in the phone's
//! own settings (docs/evidence/phone-standalone.md).

use crate::platform::{asks, has, Given};
use crate::settings_page::{row, set_rows};
use crate::*;

const FILES: &str = "phone:files";
const SCREEN: &str = "phone:screen";
const NOTICES: &str = "phone:notices";

thread_local! {
    static WATCH: slint::Timer = slint::Timer::default();
}

/// Opens the page. The person changes what it shows outside of the app, so it is read again for as
/// long as the page is open.
pub(crate) fn open(app: &AppWindow) {
    let mut last = given();
    set_rows(app, rows(last));
    let weak = app.as_weak();
    WATCH.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || {
                let Some(app) = weak.upgrade() else { return };
                if !crate::settings_page::phone_shown(&app) {
                    return WATCH.with(|t| t.stop());
                }
                let now = given();
                if now != last {
                    last = now;
                    set_rows(&app, rows(now));
                }
            },
        )
    });
}

fn rows([files, screen, notices]: [bool; 3]) -> Vec<SRow> {
    let one = |id: &str, title: &str, desc: &str, on: bool| row(id, title, desc, "", 1, on);
    vec![
        one(
            FILES,
            &crate::i18n::tr("すべてのファイルへのアクセス"),
            &crate::i18n::tr("ダウンロードや書類などのファイルを読み書きします。許可しない場合は、ほかのアプリが作成したファイルを開けません。"),
            files,
        ),
        one(
            SCREEN,
            &crate::i18n::tr("ほかのアプリの操作"),
            &crate::i18n::tr("モデルがほかのアプリの画面を読み、タップや入力をします。アプリごとに最初に確認します。スマホの「ユーザー補助」の設定で InoCode をオンにしてください。"),
            screen,
        ),
        one(
            NOTICES,
            &crate::i18n::tr("通知"),
            &crate::i18n::tr("実行中であることと、確認や質問への回答待ちを知らせます。"),
            notices,
        ),
        row(
            "",
            &crate::i18n::tr("コマンドの実行"),
            &crate::i18n::tr("スマホにはサンドボックスがないため、モデルがコマンドを実行する前に毎回確認します。"),
            "",
            0,
            false,
        ),
    ]
}

/// Only the phone's own settings change what is given: a switch opens the page there, and shows what
/// is given now until the person comes back.
pub(crate) fn toggle(app: &AppWindow, id: &str) -> bool {
    let what = match id {
        FILES => Given::Files,
        SCREEN => Given::Screen,
        NOTICES => Given::Notices,
        _ => return false,
    };
    if let Err(e) = asks(what) {
        crate::prompts::show_banner(app, &e, 2);
    }
    let weak = app.as_weak();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        if let Some(app) = weak.upgrade() {
            if crate::settings_page::phone_shown(&app) {
                set_rows(&app, rows(given()));
            }
        }
    });
    true
}

fn given() -> [bool; 3] {
    [Given::Files, Given::Screen, Given::Notices].map(has)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_show_what_is_given() {
        let shown = |given| {
            rows(given)
                .iter()
                .map(|r| (r.kind, r.on))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown([true, false, true]),
            [(1, true), (1, false), (1, true), (0, false)]
        );
    }
}
