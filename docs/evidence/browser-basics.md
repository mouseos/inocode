# ブラウザーの基本の操作と、右の作業域の配置

- **対象と範囲：** inocode の GUI のブラウザー（CEF のプラグインの `frames` の画面）に、一般のブラウザーにある基本の操作を足すこと。あわせて、ブラウザーを右の作業域へ移し、右の作業域の幅を変えられるようにし、タブがはみ出さないようにすること。
- **関連ソース：**
  - GUI：`gui/ui/side_panel.slint`（右の作業域のタブ・幅・ドラッグ）、`gui/ui/tabs/browser.slint`、`gui/src/tabs/browser.rs`（検索・メニュー・閲覧データ）、`gui/src/gui_prefs.rs`（検索エンジンの選択）、`gui/ui/tabs.slint`（上のタブからブラウザーを外した）、`gui/src/side_panel/mod.rs`。
  - サーバー：`core/src/mcp/connection.rs` の `Drop for Connection`（MCP のサーバーの止め方。`docs/evidence/mcp-client.md`）。
  - プラグイン（別のリポジトリ `inocode-plugins`）：`plugins/cef-browser/src/ui.rs`（右クリックのメニュー・開発者ツール・Cookie とキャッシュの消去）、`plugins/cef-browser/src/frames.rs`（新しいメッセージと F12）。
  - 受け渡しのメッセージ：`docs/plugin-spec.md` の 5.4・5.5（`context.menu`・`context.select`・`context.cancel`・`browsing-data.clear`・`browsing-data.cleared`）。
- **根拠の状態：** UNSUPPORTED_APPROVED。どれも、作業の効果を示す研究は調べていない（一般のブラウザーにある基本の操作）。

## ユーザーの指示と承認（2026-12-18）

- 指示：「サイドバーの幅を変えられない。概要だとかチャックリストだかのタブはみ出しているし。ブラウザがここにあったらだめだろ。右サイドバーな。レイアウトが変だ。右サイドバーはチャットと同時に確認できれば良いもの。メインタブは別に同時に見なくてもいいもの。」
- 指示：「ブラウザUIもひどいものだ。cookieの保持やクリアどころか右クリックもf12もダメ。検索エンジン指名もできない。」
- 質問への答え：
  - ブラウザーの場所：「右サイドバーへ移す」。
  - 研究の裏付けがないことを示したうえで、作ると選んだもの：右クリックのメニュー、F12 で開発者ツール（別のウィンドウ）、Cookie の消去と保持の確認、検索エンジンの指定。
  - 最初の検索エンジン：Google。

## 作業者が選んだこと（研究ではない）

- タブが入りきらないときは、各タブを狭くして文字を省く（Chrome のタブの並びと同じ振る舞い）。
- 右の作業域の幅は、左の縁をドラッグして変える。最小 280px、最大はチャットに 360px を残す幅。ドラッグした幅は、GUI を起動し直すと元に戻る（保存はしていない）。
- 検索エンジンの選択は、GUI の設定（`gui_prefs`）に置き、URL 欄の右の「…」のメニューで選ぶ。プラグインの設定に置かなかったのは、GUI にプラグインの設定を変える画面がなく、プラグインの設定は起動し直すまで効かないため。
- URL 欄の語は、空白がなく、ホストの部分に「.」があるか、`localhost` か、`[` で始まるときに URL として開く。それ以外は検索する。
- 右クリックのメニューの項目は CEF のものをそのまま使い、最後に「検証」（開発者ツール）を足す（Chrome の日本語の表示と同じ名前）。メニューは GUI が描く（`docs/plugin-spec.md` 5.7、ホストの外に窓を出させない）。
- 「Cookie とキャッシュを消す」は、Cookie をすべて消し（CEF の `CookieManager::DeleteCookies`）、開いているページのキャッシュを空にする（CDP の `Network.clearBrowserCache`）。localStorage などは消さない。

## Cookie が残らなかった原因（作業者の測定、2026-12-18）

- CEF の設定（`persist_session_cookies: 1`、プロファイルの `cache_path`）では、プラグインが自分で終わったとき、起動し直したあとも Cookie が残った（httpbin.org で Cookie を付け、起動し直して読んだ）。
- プラグインのプロセスを強制的に終わらせたときは、直前に付けた Cookie が次の起動で無かった。
- inocode は MCP のサーバーを止めるとき、すぐ強制的に終わらせていた。MCP の仕様どおり、入力を閉じて待つ形に直した（`docs/evidence/mcp-client.md`）。

## 実装とテストの状況

- テスト：`gui` の `tabs::browser` のテスト（URL と検索の変換）、`core` の `a_dropped_connection_closes_the_servers_input_and_lets_it_end_by_itself`。
- 実際の GUI での確認 (2026-12-18、`target/gui` の inocode-desktop と inocode-server、Windows 11、手で操作して画面で確認)：
  - 右の作業域の左端をドラッグして幅が変わった。狭いときもタブははみ出さず、各タブは同じ幅に縮み、収まる「概要」「変更」は省略されない。
  - ブラウザーは右の作業域のタブ「ブラウザー」に出る。
  - アドレス欄の語句は既定で Google の検索になり、「…」のメニューで Yahoo! JAPAN を選ぶと「天気」が Yahoo! JAPAN で検索された。
  - ページの右クリックで GUI 側のメニュー (戻る・進む・印刷…・ページのソースを表示・検証) が出た。「検証」と F12 の両方で開発者ツールが別ウィンドウで開いた。
  - 「Cookie とキャッシュを消す」で「Cookie を 11 件消し、キャッシュを空にしました」と出た。
  - httpbin.org で Cookie を付けてから GUI を終了 (プロセスを停止) して起動し直すと、Cookie は残っていた。
  - 見つけて直したこと：サーバーが中継する種類の一覧 (core/src/views.rs) に新しい種類がなく、右クリックのメニューが届かなかった。CEF の言語を指定しておらず、メニューと開発者ツールが英語だった。プラグインが OS の言語 (`locales/<名前>.pak` があるもの) で CEF を起動するようにした。
- 残る制約：ドラッグした幅は保存しない。localStorage などサイトの保存領域は消さない。戻る・進むのボタンは付けていない (右クリックのメニューにはある)。
