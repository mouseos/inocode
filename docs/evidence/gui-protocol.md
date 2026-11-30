# GUI のためのプロトコルの追加

- **対象と範囲：** `docs/gui-screens.md` で足りないとした 6 つ。今ある機能を、スラッシュコマンドの文や CLI ではなく決まった形のメソッドと出来事で GUI から使えるようにする。
  1. 教訓とルールの候補：`notes/candidates`・`notes/approve`・`notes/reject`。
  2. MCP：`mcp/list`・`mcp/restart`・`mcp/project/allow`。
  3. 取り込み：`import/mcp/list`・`import/mcp`・`import/plugins/list`・`import/plugins`。同じ名前のものは、一覧で置き換えると選んだものだけ置き換える。
  4. ターンの出来事 `refused`：断ったモデル、答えるモデル、留まったか。
  5. スレッドの出来事 `background`：後で動く仕事（取り込んだスレッドの抜き出し）の終わり・失敗と件数。
  6. `thread/plan`・`thread/promises`：計画と約束を決まった形で読む。
- **関連コード：** `core/src/gui_requests.rs`、`core/src/turn.rs`（`refused`）、`core/src/history_lessons.rs`（`background`）、`server/src/lib.rs`（振り分け）。
- **根拠の状態：** UNSUPPORTED_APPROVED。今ある機能の出し方を変えるだけで、効果を示す研究は調べていない。画面の骨組みの根拠は `reports/多機能GUIのUI UX設計.md`（コミットしていない作業用の報告）にあるが、個々のメソッドの形を支える研究ではない。
- **ユーザーの承認：** 2026-11-30、足りないもの 6 つの質問で「6つとも作る」、形の質問で「この形で作る」。

## 形

- `notes/candidates {limit?}` → `notes`（`id`・`kind`・`title`・`body`・`condition`・`summary`・`project_id`・`source`・`created`）。教訓・手順・ルールの候補を、すべてのプロジェクトから新しい順に（既定 100、最大 500）。`notes/approve {id}` は `active`、`notes/reject {id}` は `retired` にする。候補でないものには `invalid_params`。
- `mcp/list {thread_id?}` → `/mcp` と同じ中身（スレッドのプロジェクトのサーバーも）。`mcp/restart` → `restarted`。`mcp/project/allow {project, allowed}` → そのプロジェクトの `.inocode/mcp.json` の今の中身への答えを残す（取り消すと、そのプロジェクトのサーバーは次の使用で止まる）。
- `import/mcp/list {project?}` → `servers`（`source`・`name`・`settings`・`notes`・`target`：`everywhere`・`project`、`existing`：`none`・`same`・`different`）と `problems`。`import/mcp {project?, servers: [{source, name, replace?}]}` → サーバーごとに `written` か `error`。設定の違う同じ名前は `replace` のときだけ置き換える。
- `import/plugins/list` → `plugins`（`source`・`catalog`・`name`・`version`・`enabled`・`installed`・`installed_version`）と `notes`。`import/plugins {plugins: [{source, catalog, name, replace?}]}` → プラグインごとに `installed` か `error`（同じ版は `installed at this version`、別の版は `replace` がなければ `installed at another version`）。
- ターンの出来事 `refused`：`result` に `by`（断ったモデル）・`answered_by`（答えるモデル。残っていなければ `null`）・`stays`（そのスレッドが答えたモデルに留まるか）。
- スレッドの出来事 `background`（`thread/subscribe`）：`result` に `kind`（今は `extraction`）・`state`（`done`・`failed`）と、`done` なら `lessons`・`rules`、`failed` なら `error`。
- `thread/plan {thread_id}` → `plan`（計画の道具が残した形。なければ `null`）。`thread/promises {thread_id}` → `promises` と `seq`。

## 検証

- `server/tests/turn_tcp.rs`（模擬サーバー）：
  - `a_screen_reads_and_decides_candidates_plans_and_promises`：候補の一覧（新しい順、教訓の `condition`）、採る・捨てる、候補でないものを断ること、計画と約束の読み出し。
  - `a_screen_lists_mcp_servers_and_allows_a_projects_own`：プロジェクトのスレッドの `mcp/list` が `not_asked`、外のスレッドには出ない、許すと `allowed`、取り消すと `declined`、`mcp/restart`。
  - `a_screen_copies_mcp_servers_and_plugins_it_chose`：違う設定の同じ名前は `replace` なしでは書かず、ありで置き換える。プラグインの一覧と取り込み、同じ版は断る。
  - `a_subscriber_hears_when_an_imported_threads_lessons_were_drawn`：購読しているほかの接続に `background`（`extraction`・`done`・件数）が届く。
  - `a_refused_turn_is_answered_by_the_model_for_refusals_and_the_thread_goes_back`：断られたターンごとに `refused`、留まるときは `stays: true`。
