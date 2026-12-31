# 操作と許可の履歴

- **対象と範囲：** モデルが何をしたか、誰がそれを許したか、どこから許したかを残し、後から見られるようにする。
- **関連コード：** `core/src/operations.rs`、`core/src/turn.rs`（`record_operation`、`Decided`）、`core/src/store.rs`（`operations` 表、`answer_elicitation`）、`server/src/lib.rs`（`serve_connection`、`operations/list`）、`core/src/commands.rs`（`/operations`）、`gui/src/operations_page.rs`、`gui/ui/operations_page.slint`。
- **根拠の状態：** `UNSUPPORTED_APPROVED`
  - ユーザーの言葉：「操作の履歴記録して。後どこから許可したのかも。リモートかローカルか」「こんなもんの実装に研究調べる必要ないだろ」
  - 画面：2026-12-30 に見本を見て「この見本で実装」と承認。

## 残すもの

- 道具の呼び出しのうち、何かを変えるもの、外へ送るもの、誰かが許可か拒否を決めたもの。プロジェクトの中を読むだけのものは残さない。
- 人が変えた、チャットの承認モードと使ってよいモデル。拒否された操作を後から許したこと。
- 1 件ごとに、時刻、チャット、プロジェクト、道具、対象（コマンド・パス・URL。500 文字まで）、結果（`done`・`failed`・`refused`・`allowed`）、決めた者、許可の範囲（1 回・チャット・プロジェクト）、許可した場所、理由。
- 決めた者：`person`（人）、`earlier`（人が前に許した同じ操作）、`reviewer`（自動の判定役）、`hook`、`rule`（プロジェクトの規則か計画モード）、`mode`（承認モードが聞かないもの）、`nobody`（聞けなかったか、止められた）。
- 許可した場所：`{"kind": "local"}` か `{"kind": "remote", "address": …}`。答えの届いた接続で決める。パスワードの要る遠隔の接続が `remote`、同じ PC の中だけの接続が `local`。

## 見方

- `operations/list {thread_id?, before?, limit?}`、CUI は `/operations [件数]` と `/operations all [件数]`。新しい順。
- GUI：設定 › このコンピューター › 操作の履歴。日ごとに分け、すべてのチャットか現在のチャットを選ぶ。遠隔のサーバーを操作しているとき、`local` は「接続先の PC」と出す。
- チャットを消しても残る。

## 限界

- PC の本体のデータベースに置くので、本体を操作できる人は書き換えられる。改ざんを防ぐ記録ではない。
- SSH の転送などで同じ PC の接続に見えるものは `local` になる。
- 対象にはコマンドの文字がそのまま残る。

## 検証

- `server/tests/turn_tcp.rs` の `the_history_of_operations_says_who_allowed_them_and_from_where`（遠隔の接続から実際に許可して確かめる）と `files_of_secrets_in_the_project_wait_for_the_person`、`gui/src/operations_page.rs` の単体テスト。画面は、履歴の表に見本の行を入れた本物のサーバーにつないで撮って確かめた。
