# チャットの自動バックアップ（GitHub）

- **対象と範囲：** 今ある GitHub への暗号化バックアップ（`github-sync.md`）を、決まった間隔で自動で行う。
- **関連コード：** `core/src/github_history.rs`（`github_backup`、`github_backup_if_due`、`last_backup`）、`core/src/github_sync.rs`（`github_status`）、`core/src/settings.rs`（`server.github_backup`）、`server/src/lib.rs`（`back_up_chats`）、`core/src/commands.rs`（`/github auto`）、`gui/src/settings_github.rs`（`auto_text`、`toggle`）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`
  - ユーザーの言葉：「自動バックアップはgithubへ。」「こんなもんの実装に研究調べる必要ないだろ」
  - 画面：2026-12-30 に見本を見て「この見本で実装」と承認。

## 動作

- `server.github_backup` が `true` のとき、サーバーが動いている間、前のバックアップから 1 時間たったら変わったチャットだけを送る。GUI は GitHub 同期の「自動バックアップ」のスイッチ、CUI は `/github auto on|off`。
- 既定はオフ。会話を外へ送るので、使う人が自分で入れる。この設定はほかの PC と共有しない。
- 送り先と暗号化は手動のものと同じ。自分の非公開リポジトリ `inocode-sync` だけに、パスフレーズから作った鍵で暗号化して送る。サインインかパスフレーズがなければ送らない。
- 最後の結果（時刻、送った数、大きすぎて送れなかったチャット、失敗の理由）を `github-backup.json` に残し、`github/status` の `last_backup` で返す。失敗しても次は 1 時間後。

## 限界

- サーバーが止まっている間は行わない。次に起動したときに、1 時間たっていればすぐ行う。
- 送るのはチャットだけ。設定は `/github settings`、データベース全体のコピーは `store/backup`。

## 検証

- `server/tests/github_tcp.rs` の `the_automatic_backup_runs_once_it_is_on_and_an_hour_has_passed`（GitHub の代わりの見せかけのサーバー）。本物の GitHub では試していない。
