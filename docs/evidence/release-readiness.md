# 配布に向けた直し（ライセンス、遠隔の受け口、消す命令、データベースの控え、記録、CLI、GUI の名残、新版の知らせ、インストーラー）

- **対象と範囲：** 2026-12-21 の検証（「このGUIはリリースできるレベルか検証。個人や中小企業でのバイブコーディング実務に耐えうる設計かをサーバーレベルで確認」）で見つけた問題のうち、ユーザーが「全部直せ」と言ったもの。画面の多言語化は [gui-languages.md](gui-languages.md)。範囲外：シェルに渡す環境変数（ユーザーが「今のまま全部渡す」を選んだ）、TLS と人ごとの権限（「パスワード必須＋回数制限」を選んだ）、コード署名の証明書の購入（ユーザーが買うもの）。
- **関連コード：** `LICENSE`、`README.md`、`THIRD_PARTY_NOTICES.md`、各 `Cargo.toml` の `license-file`、`server/src/lib.rs`（`run_remote`、`Attempts`、`Admission`、`authenticate`）、`server/src/main.rs`（`serve`、`HELP`、`version_command`、`backup`、`locale`）、`server/src/run.rs`（`--help`）、`core/src/shell.rs`（`deletes`、`git_discards`）、`core/src/turn.rs`（`needs`）、`core/src/store.rs`（`migrate`、`copy_database`、`Store::backup`、書き手のロック）、`core/src/update.rs`、`core/src/lib.rs`（`backup_store`）、`gui/src/client/ino.rs`（`server_binary`、`server_log`、`start_server`）、`gui/src/view.rs`（`refresh_discovery`・`start_discovery`）、`gui/src/about_page.rs`、`gui/ui/about_page.slint`、`gui/scripts/launch.ps1`、`server/tests/remote_ws.rs`、`server/tests/server_start.rs`。
- **根拠の状態：** UNSUPPORTED_APPROVED。どれも適用できる学術研究を調べて確かめたものではない。ユーザーが個別に選び、承認した（下記）。
- **ユーザーの承認（2026-12-21）：**
  - 「全部直せ。ライセンスはGPLでいい。これで金儲けされたくないので。」
  - ライセンス：GPL は販売を禁じないと伝えたうえでの答え「最近claudeに抗議するライセンスが出たがあれのAGPL版ってない？ただし利用者がclaude使うのは許可。anthoropic社の社員と関係者の利用を禁じたい」。既存の AGPL 版（AGPLNC-3.0-Strict、BANTROPIC-AGPL-3.0-only、AGPL-3.0_NA）はどれも一般の利用者が Claude にソースを読ませることも禁じると伝え、「AGPL＋自前の除外条項」を選んだ。
  - 消す命令：「実行前に聞く」。
  - 環境変数：「今のまま全部渡す」（直さない）。
  - 遠隔の受け口：「パスワード必須＋回数制限」。
  - 自動更新：「新版を知らせるだけ」。
  - 配布の形：「インストーラー (MSI)」、作るのは「GitHub Actions だけ」。
  - アイコン：「文字だけの仮のもの」。

## ライセンス

- `LICENSE`：「inocode License: GNU AGPL-3.0 with the Anthropic Exclusion, version 1.0」（`LicenseRef-inocode-AGPL-3.0-only-Anthropic-Exclusion-1.0`）。AGPL-3.0 の本文（gnu.org の `agpl-3.0.txt`、SHA-256 `0d96a4ff…abcb0`）を変えずに後ろに置き、前に追加の条項を置いた。
- 除外するのは、Anthropic, PBC、支配・被支配・共通支配の会社（50% を超える議決権か経営を指図する力）、その時点の役員・取締役・社員・契約者・顧問・インターン・代理人（個人としての利用も含む）、それらの代わりやためになる者。それ以外の人は AGPL のすべての権利を持ち、Claude を含むどの AI とも使ってよい（開発に使うことも、ソースを送ることも含む）と書いた。
- 条項の文はこのプロジェクトで書いた。MITNC-1.0（the-shop/mitnc）と上の 3 つの AGPL 版を読み、除外の範囲の決め方を参考にしたが、文は写していない。**法的に効くかは確かめていない。** 弁護士の確認も受けていない。除外があるので OSI のオープンソースの定義には当たらない。
- 部品：`cargo metadata` で依存を数え、GPL だけのものは無いことを確かめた（MPL-2.0 が 4 つ、Slint は GPL-3.0 か無料ライセンスか商用の選択）。Slint の GPL-3.0 は追加の条項と両立しないので、Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0 を選び、その条件（AboutSlint を「このアプリについて」に出す、か、配布ページに Slint のバッジ）の両方を満たした。本文は `THIRD_PARTY_NOTICES.md` に載せた。
- 参照：[MITNC-1.0](https://github.com/the-shop/mitnc)、[AGPLNC-3.0-Strict](https://github.com/suqi8/agplnc)、[BANTROPIC](https://github.com/nvroot/banthropic)、[all_license_na](https://github.com/48ytw4q7zg-sudo/all_license_na)、[Slint Royalty-free 2.0](https://github.com/slint-ui/slint/blob/v1.18.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)。

## 遠隔の受け口（`remote-access.md` の設計を変えた）

- パスワードが無いときは受け口を開かない（標準エラーに理由を出し、ループバックの受け口だけで動く）。前は誰でも通していた。
- 同じ住所から違うパスワードが 5 回続くと、その住所は 30 秒、パスワードを確かめずに `too_many_attempts` で断る。さらに違うたびに待ちは倍になり、15 分で止まる。正しいパスワードで消える。数（5 回、30 秒、倍、15 分）はこのプロジェクトの判断。
- 数えるのは、パスワードを渡して違ったときだけ（`auth` 以外の要求や、パスワードの無い `auth` は数えない）。住所ごとの記録は受け口が動いている間だけ持つ。
- TLS と人ごとの権限は作っていない。経路の暗号化は Tailscale などの VPN に任せる。

## 消す命令（`approval-modes.md` の `on-request`）

- 既定のモード `on-request` でも、消す・捨てる命令は実行前に人に聞く。理由は「it deletes or discards files or history, which cannot be undone」。
- 当たるもの（`shell::deletes`）：`rm`・`rmdir`・`rd`・`del`・`erase`・`unlink`・`shred`・`Remove-Item`・`ri`・`rimraf`、`find … -delete` と `find … -exec rm`、git の `clean`（`-n` 無し）・`rm`（`--cached` 無し）・`reset --hard/--merge/--keep`・`checkout --`・`checkout .`・`checkout -f`・`restore`（作業ツリーを戻すもの）・`switch -f/--discard-changes`・`stash drop/clear`・`branch -D/--delete`・強制の `push`（`-f`・`--force*`・`+ref`・`:ref`・`--delete`・`--mirror`・`--prune`）・`worktree remove`・`filter-branch`・`filter-repo`。`&&`・`|`・`;`・`xargs`・`sudo`・`env`・`bash -c`・`cmd /c` の後ろも見る。
- 文字列の中に書かれただけの命令も当たることがある（聞きすぎる側に倒した）。`ask` モードは前からすべての変更を聞く。`auto` は判定役のまま、`full` は聞かない。
- 実測：直す前、試験用のリポジトリで DeepAI の無料モデルに片付けを頼むと、`git clean -fd` が聞かれずに動き、Git に登録していない下書きが消えた（2026-12-21、スレッド 79）。

## データベースの控え

- 古い版のデータベースを新しい形に移す前に、同じフォルダーに `<名前>.v<版>.backup` として写す（`VACUUM INTO`）。移行が失敗しても、写しを戻せば元に戻る。
- 手で写す：CUI `inocode-server backup <file>`、要求 `store/backup {path}`、GUI の設定「このアプリについて › データベースの控え」。
- 書き手の接続を持ったまま処理が落ちても、以後の書き込みが全部失敗しないようにした（ロックの壊れを無視して続ける）。rusqlite のトランザクションは落ちたときに巻き戻されるので、接続はそのまま使える。

## 記録

- GUI が起動したサーバーの標準出力と標準エラーを `~/.inocode/logs/server.log` に足していく。起動のたびに区切りの行（UTC の時刻）を書く。5 MB を超えていたら起動時に `server.log.1` へ移す（前の `.1` は消える）。前は最初の 1 行以外を捨てていた。
- CUI でサーバーを動かすときは、端末に出るまま（ファイルには書かない）。

## CLI

- `inocode-server help`・`--help`・`-h`、`run --help`・`-h`：使い方を出すだけ。前は `run --help` が依頼文としてモデルに送られた（実測）。
- `inocode-server version`：版と、GitHub に新しい版があるか。

## GUI の名残

- 起動のたびに `cmd /c codex --version` を動かしていた（Codex 用のモデル探し）。いまは Codex の app-server につなぐ古い方式（`INOCODE_WS_URL` か `INOCODE_STDIO=1`）のときだけ動かす。
- サーバーの探し方：GUI と同じフォルダーにあればそれ。無ければ、近くのビルドのフォルダー（`release`・`debug`・`gui`）のうちいちばん新しく作られたもの。前は見つけた順で、古い `debug` を動かすことがあった。
- `gui/scripts/launch.ps1`：リポジトリの外（`cli\inocode-codex`）を指していたので、このリポジトリを `gui` プロファイルで作って起動するものに書き直した。

## 新しい版の知らせ

- GitHub の `mouseos/inocode` の最新のリリース（`/releases/latest`）の `tag_name` と、この版（`Cargo.toml` の `version`）を比べる。`v1.2.3` か `1.2.3` の 3 つの数だけを比べ、そうでないタグは新しいとみなさない。リリースが無ければ（404）「まだ公開された版はありません」。
- GUI：サーバーにつながったときに 1 回確かめ、新しい版があればステータスの行で 1 回知らせる。「このアプリについて」で確かめ直せ、配布ページを開ける。CUI：`inocode-server version`。要求：`app/update`。
- 落としたり入れ替えたりはしない。

## インストーラー (MSI)

- `gui/wix/inocode.wxs` と `.github/workflows/release.yml`。全ユーザー向けに `Program Files\InoCode` へ入れ（管理者の許可が要る）、スタートメニューに置く。データ（`~/.inocode`）には触らず、アンインストールしても残す。
- C ランタイムは実行ファイルに組み込む（`+crt-static`）。組み込まないと `VCRUNTIME140.dll` の無い PC で起動しない。
- 同じ版の番号で作り直した MSI も、入っているものと置き換わる。
- 作るたびに GitHub Actions の Windows で、MSI の検査（`wix msi validate`）、インストール、入れたサーバーが `~/.inocode` を使うこと、入れた GUI が隣のサーバーを起動すること、上書き、アンインストールでデータが残ることを確かめる。
- ユーザーの依頼（2027-01-02）：「あとインストーラーもいるんだった。」

## 読み上げ（アクセシビリティ）

- 共通の部品に、読み上げソフトに渡る役割と名前を付けた（Slint の `accessible-role`・`accessible-label` など）：`IconButton`（ボタン、名前は新しい `label`）、`NavRow`（一覧の項目、選択中か）、`Chip`（2 つ）、`SelectChip`（コンボボックス、今の値）、`Switch`（スイッチ、オンかオフか）、設定の `Row` と `ActionButton`（ボタン、押せないときは使えないと伝える）、承認のボタン、送信のボタン。既定の操作（`accessible-action-default`）で押せる。
- `IconButton` は、よく使う図柄（閉じる・戻る・進む・追加・編集・更新・止める・やり直す・上へ・下へ・減らす）から名前を決め、ほかに返信・作り直す・ここから分ける・選ぶ・今すぐ送る を個別に付けた。それ以外のアイコンだけのボタンは、名前のないボタンとして読まれる（起動直後の画面で 10 個のうち 6 個）。
- 根拠：WCAG 2.1 の 4.1.2（名前・役割・値）を目安にした。適合を確かめる試験はしていない。

## 画面のテスト

- `gui/src/ui_tests.rs`：Slint のテスト用の環境（`i-slint-backend-testing`、画面なし）で本物のウィンドウを作り、「戻る」という名前のボタンが見えること、訳を入れると同じボタンが訳の名前に変わり、戻すと日本語に戻ることを確かめる。要素を探すには Slint のデバッグ情報が要るので、`SLINT_EMIT_DEBUG_INFO=1 cargo test -p inocode-desktop -- --ignored ui_tests` で動かす（ふだんの `cargo test` では飛ばす）。

## 作業中の表示の負荷

- 応答を待つ間に出る点（`gui/ui/widgets.slint` の `Pulse`）は、0.7 秒ごとに 0.65 秒かけてなめらかに動いていた。Windows の Slint（ソフトウェア描画）は、動く間ずっとウィンドウ全体を描き直していた。
- 実測（2026-12-21、このプロジェクトの GUI、24 コアの PC、応答を待つ間）：最大化したウィンドウで GUI が全コアの約 3%（1 コアの約 7 割）、何もしていないときは約 0.1%。ウィンドウの大きさで変わった：700×450 で 1 コアの 32%、2400×1500 で 1 コアの 100%。描き直す面積に比例しているので、全体を描き直していると判断した。
- なめらかに動かすのをやめ、0.7 秒ごとに 2 つの見た目を切り替えるだけにした。同じ条件（最大化、Claude haiku の応答を待つ間）で全コアの約 0.2〜0.3%（1 コアの約 6%）になった。文字が流れている間は最大で約 1%（1 コアの約 24%）、約 4 秒。

## 実装・検証の状況

- core：`shell::tests::commands_that_delete_or_discard_are_told_apart`、`update::tests`（2 件）、`store::migration::a_version_one_database_is_upgraded_in_place`（写しが版 1 のまま残ることも見る）が通った。
- server：`run` の解析のテスト（`--help`・`-h`）、遠隔の受け口と起動のテスト（`remote_ws::`・`server_start::`、パスワードを何度も間違えた相手を一定時間断るものを含む）、`settings_tcp::the_app_requests_are_served_over_tcp`（`app/update`・`store/backup`・`locale/translate`・`locale/pullRequest` が TCP で受け付けられる。`store/backup` は写しを作る）が通った（2026-12-21、`--test integration` で 20 件）。
- core：上の他に `ui_locale::`・`update::`・`shell::`・`migration::`・`turn::` で 33 件が通った。
- GUI：`cargo test -p inocode-desktop --profile gui` で 159 件通過、3 件は既定で飛ばすもの。画面のテスト（`SLINT_EMIT_DEBUG_INFO=1`）も通った。
- 本物のサーバーと GUI での確認（2026-12-21、作業者が画面で見た）：「このアプリについて」に版 0.1.0、「まだ公開された版はありません」、ライセンス、控え、サーバーの記録の場所が出る。応答を待つ間の負荷は上の「作業中の表示の負荷」。
- 未検証：MSI の作成（GitHub Actions はまだ動かしていない）、MSI の署名（証明書が無い）、「データベースのバックアップ」を GUI から押すこと、新しい版があるときの知らせ（公開された版がまだ無い）。
