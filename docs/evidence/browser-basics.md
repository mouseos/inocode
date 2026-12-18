# ブラウザーの基本の操作と、右の作業域の配置

- **対象と範囲：** inocode の GUI のブラウザー（CEF のプラグインの `frames` の画面）に、一般のブラウザーにある基本の操作を足すこと。あわせて、ブラウザーを右の作業域へ移し、右の作業域の幅を変えられるようにし、タブがはみ出さないようにすること。
- **関連ソース：**
  - GUI：`gui/ui/side_panel.slint`（右の作業域のタブ・幅・ドラッグ）、`gui/ui/tabs/plugin_view.slint`・`gui/src/tabs/plugin_view.rs`（プラグインの `frames` の画面のタブ・宣言されたメニュー。ブラウザー専用のことは持たない）、`gui/src/settings_plugin_options.rs`（プラグインの設定の画面）、`gui/ui/tabs.slint`（上のタブからブラウザーを外した）、`gui/src/side_panel/mod.rs`。
  - CUI：`core/src/commands.rs` の `/plugins settings`・`set`・`run`。
  - 設定の `enum`：`core/src/plugin_host.rs`。
  - サーバー：`core/src/mcp/connection.rs` の `Drop for Connection`（MCP のサーバーの止め方。`docs/evidence/mcp-client.md`）。
  - サーバー：`server/src/lib.rs` の `plugins/view/send`（画面からのメッセージを届いた順に渡す）。`core/src/lib.rs` の `run_plugin_command`（人が動かした命令の結果から、AI 向けの印 `<untrusted-content>` を外す。`core/src/plugin_host.rs` の `unmark_untrusted`）。
  - プラグイン（別のリポジトリ `inocode-plugins`）：`plugins/cef-browser/src/ui.rs`（右クリックのメニュー・開発者ツール・閲覧データの消去）、`plugins/cef-browser/src/frames.rs`（タブごとのページ、画面の中の道具の並び、F12）、`plugins/cef-browser/src/tools.rs`（道具 `clear_browsing_data`）、`.inocode-plugin/plugin.json`（設定 `searchEngine`・命令・メニュー）。
  - 受け渡しのメッセージ：`docs/plugin-spec.md` の 5.4・5.5（`context.menu`・`context.select`・`context.cancel`・`view.title`）。
- **根拠の状態：** UNSUPPORTED_APPROVED。どれも、作業の効果を示す研究は調べていない（一般のブラウザーにある基本の操作）。

## ユーザーの指示と承認（2026-12-18）

- 指示：「サイドバーの幅を変えられない。概要だとかチャックリストだかのタブはみ出しているし。ブラウザがここにあったらだめだろ。右サイドバーな。レイアウトが変だ。右サイドバーはチャットと同時に確認できれば良いもの。メインタブは別に同時に見なくてもいいもの。」
- 指示：「ブラウザUIもひどいものだ。cookieの保持やクリアどころか右クリックもf12もダメ。検索エンジン指名もできない。」
- 質問への答え：
  - ブラウザーの場所：「右サイドバーへ移す」。
  - 研究の裏付けがないことを示したうえで、作ると選んだもの：右クリックのメニュー、F12 で開発者ツール（別のウィンドウ）、Cookie の消去と保持の確認、検索エンジンの指定。
  - 最初の検索エンジン：Google。
- 指示（作り直し）：「ブラウザだめだこれは。UI UX学びなおせ。」「UI UX学びなおすのが項目にないし、あくまでもプラグインてのは忘れるな。密に結合するとダメ」
- 質問への答え（作り直し）：
  - 駄目な点：戻る・進む・更新がない、「…」の中身（検索エンジンと消去）、タブが 1 つだけ。
  - 並べ方：Chrome と同じ横並び（上にタブの列と＋、その下に ← → ↻ とアドレス欄）。
  - 検索エンジンと消去の置き場所：設定画面。アドレス欄の横の「開く」「閉じる」はなくす。
  - 研究の根拠がないことを示したうえで：「根拠なしで作ってよい」（タブ、戻る・進む・更新、読み込み中の表示、設定画面への移動）。
  - 本体とプラグインの分け方：「タブは本体、中はプラグイン」。

## 本体とプラグインの分け方の手本（公式の資料と実物のソース。研究ではない）

- VS Code の簡易ブラウザー：戻る・進む・更新・URL 欄は拡張機能が自分の webview の中に描く（microsoft/vscode の `extensions/simple-browser/src/simpleBrowserView.ts`・`preview-src/index.ts`）。タブはエディターのタブ（本体）。設定は `package.json` の `contributes.configuration` に宣言し、本体の設定画面が描く。
- VS Code の指針：設定は宣言から本体が描き、自分の設定画面を作らない（https://code.visualstudio.com/api/ux-guidelines/settings ）。ビューのタイトルのボタンは `menus` の `view/title` で宣言する（https://code.visualstudio.com/api/references/contribution-points ）。`enum` と `enumItemLabels` の設定は選択の欄になる（同）。
- JetBrains：ツールウィンドウのタブ（contents）は本体、中身はプラグイン（https://plugins.jetbrains.com/docs/intellij/tool-windows.html ）。
- Fluent の TabView：既定は同じ幅で縮むタブ、いつも選ばれたタブが 1 つある（https://learn.microsoft.com/en-us/windows/apps/design/controls/tab-view ）。
- Chrome：検索エンジンは設定の「検索エンジン」、閲覧データの削除はメニューの命令（https://support.google.com/chrome/answer/95426 、https://support.google.com/chrome/answer/2392709 ）。
- 読み込み中の表示：1 秒を超えるものには何か出す（NN/g、https://www.nngroup.com/articles/progress-indicators/ ）。更新のボタンが読み込み中に「中止」になることの一次資料は見つけていない（Chrome の振る舞いに合わせた）。
- これらは画面の分け方の慣例の資料で、使いやすさの効果を示す研究ではない。

## 作業者が選んだこと（研究ではない）

- タブが入りきらないときは、各タブを狭くして文字を省く（Chrome のタブの並びと同じ振る舞い）。
- 右の作業域の幅は、左の縁をドラッグして変える。最小 280px、最大はチャットに 360px を残す幅。ドラッグした幅は、GUI を起動し直すと元に戻る（保存はしていない）。
- 検索エンジンはプラグインの設定 `searchEngine`（`enum`）。本体の設定画面と CUI の `/plugins set` で変える。プラグインの設定はサーバーを起動し直して効く（候補 12 の環境変数）ので、変えると開いていたページは閉じる。
- 閲覧データの削除はプラグインの道具 `clear_browsing_data` と、それを呼ぶ命令。本体は宣言どおりに、プラグインの画面のタブの列の「⋯」に出す（候補 11 の `menus`、`view/browser/title`）。結果はタブの列の下に 1 行で出す。文はプラグインの道具の答えのまま（英語）。
- 設定画面の「プラグイン」では、「プラグインの設定」をマーケットプレースの一覧より上に置く（一覧は数百件あり、下にあると見つからない）。
- AI が道具で開いたページは、自分ではタブにならない（5.5：プラグインから画面は開けない）。最初のタブは AI が操作しているページを見せ、人が操作したタブのページを AI の操作の対象にする。
- アドレス欄の語は、空白がなく、ホストの部分に「.」があるか、`localhost` か、`[` で始まるときに URL として開く。それ以外は検索する。
- 右クリックのメニューの項目は CEF のものをそのまま使い、最後に「検証」（開発者ツール）を足す（Chrome の日本語の表示と同じ名前）。メニューは GUI が描く（`docs/plugin-spec.md` 5.7、ホストの外に窓を出させない）。
- 閲覧データの削除は、Cookie をすべて消し（CEF の `CookieManager::DeleteCookies`）、開いているページのキャッシュを空にする（CDP の `Network.clearBrowserCache`）。localStorage などは消さない。

## Cookie が残らなかった原因（作業者の測定、2026-12-18）

- CEF の設定（`persist_session_cookies: 1`、プロファイルの `cache_path`）では、プラグインが自分で終わったとき、起動し直したあとも Cookie が残った（httpbin.org で Cookie を付け、起動し直して読んだ）。
- プラグインのプロセスを強制的に終わらせたときは、直前に付けた Cookie が次の起動で無かった。
- inocode は MCP のサーバーを止めるとき、すぐ強制的に終わらせていた。MCP の仕様どおり、入力を閉じて待つ形に直した（`docs/evidence/mcp-client.md`）。

## 実装とテストの状況

- テスト：
  - core：`a_setting_with_an_enum_takes_only_its_values`、`a_plugin_setting_is_set_with_json_or_text`、`the_marks_come_off_a_result_the_person_reads`、`a_dropped_connection_closes_the_servers_input_and_lets_it_end_by_itself`。
  - プラグイン：`plugins/cef-browser/src/address.rs` のテスト（URL と検索の変換）、`frames.rs` のテスト（道具の並びとページの境目）。
  - 実行結果：`cargo test -p inocode-core --lib` 506 成功、`-p inocode-desktop` 149 成功、`-p inocode-server` 274 成功、inocode-plugins の `-p inocode-cef` 8 成功（いずれも失敗 0、2026-12-18）。
- 実際の GUI での確認 (2026-12-18、`target/gui` の inocode-desktop と inocode-server、インストールしたプラグイン、Windows 11、操作して画面で確認)：
  - 本体のタブの列（タブ・＋・⋯）とプラグインの道具の並び（← → ↻・アドレス欄）が出た。
  - アドレス欄に「天気 東京」と入れて Enter で Google の検索になり、タブの名前がページの題名になった。Ctrl+A・Ctrl+V・直接の入力がアドレス欄に入った。
  - ＋と Ctrl+T で新しいタブ（about:blank）が開き、Ctrl+W で閉じた。タブを押すと切り替わり、前のタブのページはそのまま残った。
  - ← → ↻ が 1 回の押下で効いた。
  - 「⋯」に「閲覧データを削除」が出て、押すとタブの列の下に結果の 1 行が出た。
  - 設定画面の「プラグインの設定」に cef-browser の 3 つの設定が出た。検索エンジンを Bing にすると、アドレス欄の語句が Bing で検索された。
  - CUI：`/plugins settings` が `enum` と `enumItemLabels` と値を返し、`/plugins set … searchEngine null` で既定に戻り、選択肢にない値は「setting searchEngine must be one of: …」で断られ、`/plugins run … clearBrowsingData` が結果の文を返した。
  - 見つけて直したこと：サーバーが `plugins/view/send` を 1 件ずつ別のタスクで処理していて、押下と離しの順が入れ替わってプラグインに届き、ボタンが 1 回では効かなかった（プラグインの中の記録で、離しが押下より先に届いていた）。届いた順に渡すようにした。人が動かした命令の結果に AI 向けの印が付いたまま出ていたのを外した。
- 残る制約：
  - AI が道具で開いたページはタブにならない（5.5）。AI がタブの見せているページを閉じると、そのタブは道具の並びだけになる。
  - 最後の 1 つのタブを × で閉じても、AI のページとして残る同じページを見せる新しいタブになる。
  - プラグインの設定を変えるとプラグインが起動し直し、開いていたページは閉じる。
  - 道具が変わったプラグインは承認し直すまで使えないが、GUI と CUI に承認し直す操作がない（`plugins/approve` の RPC だけ）。そのときの英語のエラー文がそのまま出る。
  - 「閲覧データを削除」の結果の文は英語。ドラッグした幅は保存しない。localStorage などサイトの保存領域は消さない。
