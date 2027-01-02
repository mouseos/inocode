# ファイルの変更を元に戻す（ターンの前の写し）

- **対象と範囲：**
  - モデルが `edit`、`edits`、`write` でファイルを変える直前に、そのファイルを、ターンの中で初めて変えるときだけ控える（Claude Code と同じ形）。
    - 控えは store の横の `file-history/` に、中身の SHA-256 を名前にして置く。同じ中身は 1 つだけ置く。
    - どのターンでどのファイルを控えたかは `file_backups` の表に残す。まだ無かったファイルは `blob` を空にして残す。
    - `snapshots` の表は、ターンの始まり（最初のメッセージの番号）だけを残す。
    - 控えがとれなかったときは、その道具の呼び出しを失敗にし、ファイルは変えない。
    - ターンの始まりを残せなかったときは、ターンを止めず、`completed` の `warnings` にそう書く。
    - プロジェクトの無いスレッドでは控えない。メンバー（`company`）の実行の変更も控えない。
  - `thread/rewind` の `restore`（`conversation`／`files`／`both`）は今までどおり。
    - ファイルを戻すとき：そのメッセージが来たターンとその後のターンで控えたファイルを、それぞれ最初に控えた姿に戻す。まだ無かったファイルは消す。
    - シェルや人だけが変えたファイルは戻さない。控えたファイルを後からシェルや人が変えた分は戻る。
  - ターンの差分（`diff` イベントと `thread/diff`）：そのターンで控えたファイルについて、控えた姿から、後のターンで控えた姿（無ければ今の姿）への差分。差分の文字は `git diff --no-index` で作る。
  - 片付け：ターンの始まりに、そのスレッドの最新 100 ターンより前の控えと、最後の控えから 30 日を過ぎたスレッドの控えを消す。どのターンも指さなくなった中身のファイルも消す。
  - 範囲外・限界：
    - シェルのコマンドや MCP の道具が変えたファイルは控えない（消したファイルは gone-files.md が受け持つ）。
    - 控えは今も C: の `~/.inocode/inocode.files/` に置く。置き場所を選ぶ設定は無い。
    - Claude Code の「各ファイルの最初の控えは残す」は入れていない。
    - 前の形（プロジェクト全体の git の写し）の記録は、表を作り直したときに消した。`inocode.files/snapshots/` の古い写しは自動では消さない。
- **関連ソースコード：**
  - `core/src/snapshot.rs`：`FileHistory::keep`、`restore`、`diff`、`trim`。
  - `core/src/edit.rs`：`keep`（`edit`、`edits`、`write` の書き込みの前）。
  - `core/src/agent_tools.rs`：`Context::history`、`keeping`。
  - `core/src/turn.rs`：`Models::file_history`。
  - `core/src/lib.rs`：`Core::take_snapshot`、`Core::thread_diff`、`Core::restore_files`、`send_diffs`。
  - `core/src/store.rs`：`SCHEMA_V25`、`add_snapshot`、`snapshot_before`、`add_file_backup`、`file_backups`、`trim_file_backups`、`file_backup_blobs`。
  - `core/src/store_threads.rs`：`rewind_session`、`fork_session_through`、`delete_session`。
  - テスト：`core/src/snapshot.rs` の各テスト、`core/src/lib.rs` の `a_turn_that_ran_no_file_tool_reports_no_edited_files`、`server/tests/turn_tcp.rs` の `a_rewind_can_put_the_projects_files_back_as_they_were_before_the_turn`。
- **根拠の状態：** UNSUPPORTED_APPROVED。画面の操作で、効き目を測る学術研究は当てはまらない。調べたのは、ほかのハーネスの実装と公式の資料だけ。
- **ユーザーの承認：**
  - 2026-11-27：最初の形（ターンの前にプロジェクト全体の写しを git でとる。opencode と同じ。シェルの変更も含める）。
    - 足りない機能の洗い出しで「急ぐ群から順に」と答えた。
    - 「③ ファイルの変更を元に戻す：どこまで戻せるようにしますか？」に「シェルの変更も含める」と答えた。
    - 「③ ファイルを戻す操作」に「会話だけ／両方／ファイルだけ（Claude Code と同じ）」と答えた。
  - 2026-12-16：今の形に変えた。
    - 前の形で C: の写しが 9.4 GB になり、C: の空きが無くなってターンが止まった。
    - それを受けて、ユーザーが「claude code方式にしておいて」と指示した。シェルの変更を戻せなくなることも含む。
  - 作業者（Claude）が決めたこと：
    - 100 ターン・30 日は、Claude Code の公式の資料の既定値に合わせた。
    - 控えがとれないときは道具を失敗にする。
    - メンバーの実行は控えない。

## ほかのハーネス（2026-11-27、調査用のエージェントがソースと資料を読み、報告。inocode の作業者は直接読んでいない）

| ハーネス | ファイルを戻す |
|---|---|
| opencode（49b9463） | セッションの写しを git でとる。`revert/stage {messageID, files?}` でファイルも戻せる |
| Claude Code（公式の資料 `checkpointing`） | 人の発言ごとにチェックポイントをとる。`/rewind` で会話だけ、コードだけ、両方を選べる。シェルで変えたファイルと、外で変えたファイルは追わない。ファイルの写しは最後の 100 個までを、約 30 日残す |
| Claude Code（2026-12-16 に作業者が公式の資料 `checkpointing` と `claude-directory` を読んだ） | 「ファイル編集の道具が変えたもの」を追う。`~/.claude/file-history/<session>/` に「Claude が変えたファイルの編集前の写し」を置く。Bash だけが変えたファイルは戻さない。Claude がすでに編集したファイルを Bash が変えた分は戻る。100 チェックポイント、`cleanupPeriodDays`（既定 30 日）で消す |
| Codex（openai/codex bee5dc55ac） | 前はあった（ghost commit の `/undo`）が、外した。巻き戻しはファイルを戻さない |

## 検証

- テストで確かめたこと（`core/src/snapshot.rs`）：
  - 控えたファイルが元の姿（CRLF の改行も）に戻る。ターンの中で作ったファイルは消える。道具が触らなかったファイルはそのまま残る。
  - 後のターンから戻すと、そのターンで変えた分だけが戻る。前のターンから戻すと、さらに前の姿に戻る。
  - 差分に、変えたファイル、消したファイル、増えたバイナリのファイルが出る。長い差分は切る。
  - 中身が同じファイルは 1 つだけ置く。
  - 100 ターンを超えた古い控えと、どのターンも指さない中身のファイルが消える。
- 確かめていないこと：
  - 実際の GUI でファイルを戻す操作。
  - 長く使ったときの容量。
