# 設定画面とアカウント画面の要求：MCP サーバーとスキルの編集、ログアウト、リセット券、実験フラグと調整値

- **対象と範囲：**
  - GUI（`gui/`）の設定画面とアカウント画面が送るのに、サーバーに無かった要求を足す。名前は GUI のもの（`inocode/` を外す）。
  - MCP サーバーの編集：`config/value/write {keyPath, value, mergeStrategy?}`。受け付けるキーは次の 2 つだけ。ほかのキーは `invalid_params`。
    - `mcp_servers.<名前>`：`mcp.json`（データベースの横）の `mcpServers` に、そのサーバーの設定を書く。同じ名前があれば置き換える。`null` なら消す。`command`（空でない）か `http(s)://` の `url` のどちらか一方が要る。`bearer_token_env_var`（Codex の、変数から Bearer トークンを読む指定）は、inocode が変数を読まないので断る（`headers` の `Authorization` を使う）。
    - `mcp_servers.<名前>.enabled`：`false` で `mcp.json` のそのサーバーに `"enabled": false` を書き、起動しない。`true` でその項目を消す。プラグインのサーバーは断り、プラグインを切るよう案内する。
    - 結果は `{server, settings}`（書いた後の設定。消したら `null`）。`mcp.json` の時刻が変わるので、各サーバーは次に使うときに起動し直す（今までどおり）。
    - `mcp/list` のサーバーに `enabled` を足した。
    - スラッシュコマンド：`/mcp add <名前> <URL か、プログラムと引数（空白で区切る）>`、`/mcp remove <名前>`、`/mcp disable <名前>`、`/mcp enable <名前>`。
  - スキルの入り切り：`skills/config/write {path, enabled}`。`path` は `SKILL.md` のパス。切ったスキルのパスを `skills-disabled.json`（データベースの横）に保つ。
    - 切ったスキルは、モデルに渡すスキルの一覧から外し、そのコマンド（`/user:<名前>` など）は「turned off」として断る。`commands/list` には残し、`enabled: false`・`available: false` を付ける（画面がまた入れられるように）。
    - 結果は `{path, enabled, changed}`。
    - スラッシュコマンド：`/skills`（一覧に `enabled`）、`/skills disable <名前か SKILL.md のパス>`、`/skills enable …`。
  - ログアウト：`account/logout`（引数なし）。設定の `default.provider` のプロバイダーが今使うアカウントを、`accounts/remove` と同じ処理で消す（資格情報も消す）。結果も `accounts/remove` と同じ `{removed, kind}`。今使うアカウントが 1 つに決まらないときは `invalid_params`。`/logout` と同じ処理（`Core::logout`）を共有する。
  - ChatGPT のリセット券（rate-limit reset credits）：
    - `accounts/resetCredit/consume {id, provider?, operationId?, grantId?}`：アカウント `id` の券を 1 枚使う。ChatGPT バックエンドの `POST /backend-api/wham/rate-limit-reset-credits/consume`（`{redeem_request_id}`、`Authorization: Bearer`、`ChatGPT-Account-Id`、10 秒）に送る。`redeem_request_id` は `operationId`（無ければ新しい UUID v4）。
    - 結果は GUI の形 `{ok, code, replayed, operationId, grantId, failure: {reason, detail, retryable}|null, usage: null, resetCredit: null}`。
      - `reset`・`already_redeemed` → `ok: true`。`nothing_to_reset`・`no_credit` → `notUsable`（`detail` にその code）。
      - 送る前の失敗（資格情報が無い・更新できない）→ `authFailed`。HTTP 401/403 → `authFailed`、429 → `rateLimited`（再試行可）、5xx と答えが読めないとき → `networkError`・`detail: "unknown_outcome"`（再試行可）、ほかの 4xx → `rejected`。知らない code → `unknownOutcome`（再試行可）。
      - `gpt-oauth` 以外のアカウント → `unsupported`（`detail` は `api_key` か種類の名前）。知らない `id` は誤り `account_unknown`。
    - 使った記録（版 21 の `reset_credit_spends` 表）：送る前に `operationId` を記録し、答えの code を保存する。code が決まった `operationId` でまた頼まれたら、送らずに同じ結果を `replayed: true` で返す。決まっていなければ同じ id で送り直す（バックエンドは同じ id を 1 回しか使わない）。別のアカウントの `operationId` は `invalid_params`。
    - `reset` のあとは、そのアカウントの冷却（`accounts/clear_cooldown` と同じ）を解く。
    - `accounts/resetCredit/history {id, provider?, limit?}`：新しい順に、このアプリが使った記録（`source: "journal"`、`kind: "used"`、結果が分からないものは `result: "unknown"`、送れなかったものは `kind: "error"`）と、バックエンドの `GET /backend-api/wham/rate-limit-reset-credits` の `credits[]`（`kind: "granted"`、`ts` は `granted_at`、`detail` に `expires_at`。読めなければ `kind: "error"` を 1 件）。`gpt-oauth` 以外は空。`detail` は画面にそのまま出す日本語。
    - 使用量：`wham/usage` の `rate_limit_reset_credits.available_count` を `usage` の `reset_credits` と、`pool/status` のアカウントの `usage.reset_credits` に出す（画面の `usage.resetCredit.resetsLeft` の元）。
    - スラッシュコマンド：`/accounts reset-credit <provider> <account>`、`/accounts reset-history <provider> <account>`。
  - 実験フラグと調整値：今ある動作を変えるものだけを出す。どれも既定は今までの動作。
    - `flags/read` → `{flags: {key: bool}}`（下の 6 個だけ）。`flags/write {key, value: bool}` → 書いた後の `{flags}`。
    - `params/read` → `{params: [{key, kind, value, default}]}`（下の 5 個だけ。`kind` は `"string"` か `"int"`）。`params/write {key, value}`（`value` が `null` で既定に戻す）→ 書いた後の `{params}`。
    - 知らないキー、真偽値でないフラグ、範囲外や整数でない値は `invalid_params` で、何も書かない。
    - 保存：`settings.json` の最上位の `flags`・`params` に、既定と違う値だけを置く（既定を書くとキーを消し、空になった `flags`・`params` も消す）。手で書いた不正な値・知らないキーは、そのファイルを読む要求とターンを `settings_invalid` にする（`translation` と同じ扱い）。`advisor.model` だけは `params` に置かず、`roles.colleague` を `settings/set` と同じ処理（`Core::set_settings`）で書く。
    - ターンは、補助役のモデルを作るとき（`Core::helpers`）に 1 回読み、`turn::Models::tuning` で渡す。委任先のメンバーの実行も同じ値を使う（`company::Lead::tuning`）。変更は次のターンから効く。
    - フラグ（どれも既定は `true`）：
      | キー | `false` にしたときの動き | コード |
      |---|---|---|
      | `advisor.enabled` | `roles.colleague` があっても同僚を作らない（行き詰まりの検出も同僚への質問もしない）。ゴール判定の同僚への代替も無くなる | `core/src/lib.rs` の `Core::helpers` |
      | `knowledge.guard` | プロジェクトの must ルールで呼び出しを止める・聞く判定をしない（すべて通す）。対象：モデルの呼び出し（`Thread::answer_checked`）、`delegate`（`Thread::delegate_all`）、探索役の呼び出し（`core/src/explore.rs` の `permitted`） | `core/src/turn.rs`、`core/src/explore.rs` |
      | `knowledge.enabled` | 要求ごとに見せる教訓（`agent_tools::render_lessons` の結果、`Thread::state`）を出さない。`recall` が Knowledge・Claim・Procedure のメモを探さない（会話の履歴は探す） | `core/src/turn.rs` の `turn::run`、`core/src/agent_tools.rs` の `recall` |
      | `evidence.enabled` | `recall` が Claim（根拠の記録）のメモを探さない | `core/src/agent_tools.rs` の `recall` |
      | `metrics.enabled` | チーム画面の出来事（同僚の出来事 `team::advisor_event`、圧縮 `team::compaction_event`、質問の数 `team::clarifications`）を記録しない。画面への通知は送る。要求の記録（`log_requests`）と作業の記録（`record_task`）は止めない | `core/src/team.rs`、`core/src/turn.rs`、`core/src/commands.rs`（`/compact`） |
      | `request.check` | ターンの終わりに依頼との照合をしない（request-check.md） | `core/src/turn.rs` の `check_request` |
    - 調整値：
      | キー | 種類 | 既定 | 範囲 | 変えるもの | コード |
      |---|---|---|---|---|---|
      | `advisor.model` | string | `""` | — | 同僚のモデル。読むと `roles.colleague.model`（無ければ `""`）。空でない文字列を書くと `roles.colleague` を `{provider: 今の同僚の provider、無ければ default.provider, model}`（今の `effort` は残す）にする。`""` か `null` で `roles.colleague` を消す | `core/src/flags.rs` の `Core::params_write` |
      | `advisor.same_failure_k` | int | 3 | 1〜100 | 同じ呼び出しが同じように失敗した回数がこれに達すると、結果に警告を付ける（`REPEAT_WARNING`） | `core/src/turn.rs` の `Thread::note_repeats` |
      | `advisor.repeat_n` | int | 3 | 1〜100 | 同じツール・同じ引数の呼び出しがこの回数で行き詰まりの印（`SAME_CALL`） | `core/src/colleague.rs` の `Monitor` |
      | `advisor.no_progress_turns` | int | 7 | 1〜100 | 同じ種類の作業がこの手数続くと行き詰まりの印（`SAME_KIND_STEPS`）。数えるのはターンでなく手（モデルの応答 1 回）。キーの名前は GUI の契約のまま、画面の表示名は「進捗なしの手数」 | `core/src/colleague.rs` の `Monitor` |
      | `compaction.max_consecutive_failures` | int | 0（上限なし） | 0〜100 | 自動圧縮の遮断：スレッドの最新の圧縮の出来事の連続失敗数（`consecutiveFailures`）がこれ以上なら、ターンは自分では圧縮しない（`/compact` はできる。成功すると数が 0 に戻る）。`compaction/state` の `maxFailures`（0 なら `null`）と `breakerTripped` もこれから出す | `core/src/turn.rs` の `Thread::compaction_breaker_tripped`、`core/src/team.rs` の `compaction_failures`・`compaction_state` |
    - 連続失敗数はチーム画面の出来事にしか無い。`metrics.enabled` が `false` だと出来事が記録されず数が古いままになるので、そのあいだ遮断は働かない（`breakerTripped` も `false`）。
    - スラッシュコマンド（同じ `Core::flags_read`・`flags_write`・`params_read`・`params_write` を使う）：`/flags`（6 個とオンオフ）、`/flags <key> on|off`、`/params`（キー・値・既定）、`/params <key> <値>`、`/params <key> default`。結果は他のコマンドと同じく JSON で、変えたときは `applies: "next_turn"` を付ける。`/params advisor.model default` は同僚を消す。
    - GUI：設定タブ（`gui/src/tabs/settings.rs`）は、`flags/read` が返したフラグだけを出す（コードにある 12 個の一覧は、表示名と並び順にだけ使う）。`gui/src/client/ino_rpc.rs` の `SAME_SHAPE` に 4 つの要求があるので、これらは「このサーバーにはまだない機能です」の誤りにならず、サーバーへ送られる。
  - 範囲外（作らなかったもの。理由は下の「作らなかった要求」）：GUI の契約にあるが動作が無いフラグと調整値、`experimentalFeature/list`、`config/value/write` の MCP 以外のキー、券の `grants[]`（券ごとの id・名前・期限・`clears`）、券を使う前後の自動の観察（`usedElsewhere`・`expired`・`quotaReset`）。
- **関連ソースコード：**
  - `core/src/gui_requests.rs`：`config_value_write`、`skills_config_write`。
  - `core/src/mcp/mod.rs`：`ServerConfig::enabled`、`sources`（切ったサーバーを起動しない）、`listed`（`enabled`）、`unwritable`、`plugin_of_server`。
  - `core/src/import.rs`：`remove`、`save`（`write` と共有）。
  - `core/src/plugins.rs`：`skills_off`、`set_skill_enabled`、`render_skills`（切ったものを外す）。`core/src/turn.rs`（`render_skills` に渡す）。
  - `core/src/commands.rs`：`Registry::off`・`turned_off`・`blocked`、`custom_entry` の `enabled`、`/mcp`・`/skills`・`/accounts` の新しいサブコマンド、`/logout`（`Core::logout` を使う）。
  - `core/src/accounts.rs`：`Core::logout`、`account_logout`。
  - `core/src/reset_credit.rs`：`reset_credit_consume`、`reset_credit_history`、使った記録の読み書き。
  - `core/src/llm.rs`：`Llm::reset_credits`、`WhamError`、`RESET_CREDIT_TIMEOUT`。
  - `core/src/usage.rs`：`Usage::reset_credits`。`core/src/pool.rs`：`Quota::reset_credits`。
  - `core/src/store.rs`：`SCHEMA_V23`（`reset_credit_spends` 表）。
  - `core/src/flags.rs`：フラグと調整値のキー・既定・範囲、`Tuning`、読み書き、`Core::flags_*`・`params_*`・`tuning`。
  - `core/src/turn.rs`（`Models::tuning`、`turn::run`、`answer_checked`、`delegate_all`、`note_repeats`、`compact_if_due`）、`core/src/lib.rs`（`Core::helpers`）、`core/src/company.rs`（`Lead::tuning`）、`core/src/agent_tools.rs`（`Context::tuning`、`recall`）、`core/src/explore.rs`（`permitted`）、`core/src/colleague.rs`（`Monitor::new`）、`core/src/team.rs`（`compaction_failures`、出来事の記録、`compaction_state`）、`core/src/commands.rs`（`/flags`・`/params`、`/compact`）。
  - `gui/src/tabs/settings.rs`（`parse_flags`、`PARAM_LABELS`）、`gui/src/client/ino_rpc.rs`（`SAME_SHAPE`）。
  - `server/src/lib.rs`：上の要求の振り分け。
  - テスト：`server/tests/settings_screen_tcp.rs`（8 件。うち `flags_and_params_are_read_and_written_with_their_defaults_left_out`・`the_flags_and_params_commands_show_and_change_the_same_settings` がフラグと調整値）、`server/tests/turn_tcp.rs` の `with_the_rule_guard_turned_off_a_rule_no_longer_blocks_the_call`・`the_settings_screen_asks_the_colleague_sooner_and_turns_it_off`、`core/src/flags.rs` の 2 件、`core/src/agent_tools.rs` の `recall_leaves_out_the_notes_the_settings_turn_off`、`core/src/colleague.rs` の `the_thresholds_given_replace_the_defaults`、`gui/src/tabs/settings.rs` の `only_the_flags_the_server_answers_with_are_shown_in_order`、`gui/src/client/ino_rpc.rs` の `the_settings_screens_flags_and_params_are_sent_as_they_are`、`core/src/commands.rs` の `a_skill_turned_off_is_listed_but_neither_offered_nor_run`、`core/src/reset_credit.rs` の 2 件、`core/src/usage.rs` の `wham_windows_keep_their_order_and_units`（券の数）。
- **根拠の状態：** UNSUPPORTED_APPROVED（実験フラグと調整値も同じ）。研究根拠：未確認（画面の編集操作と外部サービスの仕様への追従で、効き目を測る学術研究は当てはまらない。調べていない）。
- **ユーザーの承認：** 2026-12-11。依頼側（リード）の質問で、ユーザーが次の選択肢を選んだ。
  - 「実験フラグと調整値」（設定画面のフラグと調整値）。同じ日に、作り方として「ある動作だけ」を選んだ：今ある動作を変えるスイッチと値だけを作り、動作の無いものは出さない。
  - 「MCP とスキルの編集」（MCP サーバーの追加・削除・有効化、スキルの有効・無効）
  - 「リセット券とログアウト」（使用量の枠のリセット券を使うこととその履歴、アカウントのログアウト）
  - 次のことは作業者（Claude）が決めた：要求の結果の形（GUI が読まないところ）、`mcp.json` の `enabled` という名前（Codex の名前）、`skills-disabled.json` に置くこと、`account/logout` が既定のプロバイダーの今のアカウントを消すこと、リセット券を ChatGPT だけにすること、失敗の `reason` の割り当て、`reset` のあとに冷却を解くこと、履歴の日本語の文。実験フラグと調整値では、`settings.json` の `flags`・`params` に置くこと、整数の範囲（1〜100、`compaction.max_consecutive_failures` は 0〜100 で 0 が上限なし）、`knowledge.guard` を `delegate` の判定にも効かせること、`knowledge.enabled` が `false` なら Claim も探さないこと、`metrics.enabled` が `false` でも画面への通知は送ること、遮断を `metrics.enabled` が `false` のあいだ働かせないこと、`advisor.model` を書くとき今の `effort` を残すこと、`/flags`・`/params` の結果の形。

## 外部の仕様（研究ではない）

- ChatGPT のリセット券：opencodex の調査メモ `refs/opencodex/devlog/_fin/290_rate-limit-reset-credits/01_codex-rs-api-research.md`（Codex の PR #28143・#28154 の読み取り）と実装 `refs/opencodex/src/codex/auth-api/reset-credit-service.ts`。
  - `GET /backend-api/wham/rate-limit-reset-credits` → `{credits: [{granted_at, expires_at}], available_count?}`。
  - `POST /backend-api/wham/rate-limit-reset-credits/consume`、本文 `{redeem_request_id}` → `{code}`。code は `reset`・`nothing_to_reset`・`no_credit`・`already_redeemed`。同じ `redeem_request_id` は 1 回しか使われない。
  - `GET /backend-api/wham/usage` の `rate_limit_reset_credits.available_count`（ワークスペースのアカウントなどでは無い）。
  - 認証は使用量と同じ（`Authorization: Bearer`、`ChatGPT-Account-Id`）。Codex の時間制限は 10 秒。
- Claude・Muse・DeepAI：参照実装（`refs/claude-2.1.181`、opencodex、opencodex-muse）にリセット券の API は見つからなかった。GUI の見本（`gui/tests/fixtures/contract/accounts-resetCredit-*.json`）にある券ごとの `grants[]`・`label`・`clears` を返す API も見つからなかった。
- 実際の ChatGPT バックエンドには送っていない（模擬サーバーでの試験だけ）。

## 作らなかった要求（理由）

- GUI の契約（`gui/tests/fixtures/contract/flags-read.json`・`params-read.json`）にあるが、対応する動作が core に無いので出さないもの（作ると何も変えないスイッチ・値になる）：
  - フラグ：`wait.event_driven`、`knowledge.pinned_rules`、`protocol.enabled`、`peer_messaging.enabled`、`compaction.persist_large_output`、`team.auto_select`。
  - 調整値：`advisor.alternation_len`、`compaction.reattach_files`、`compaction.reattach_tokens`、`compaction.preview_bytes`、`team.speedup_threshold`、`team.split_overhead_secs`、`team.integrate_overhead_secs`、`team.task_secs`、`team.fork_turns_default`。
- `experimentalFeature/list`：core に実験機能の一覧が無い。
- `config/value/write` の MCP 以外のキー：
  - 別の要求で書けるもの：`model_provider`・`model_reasoning_summary`（`settings/set` の `default`）、`sandbox_mode`（`settings/set` の `server.sandbox`、真偽値だけ）、`model_providers.<id>`（`providers/add`・`update`・`remove`）、`plugins."<id>".enabled`（`plugins/enable`・`disable`）、`projects."<path>".trust_level`（`folders/trust`）。
  - core に動作が無いもの：`desktop.followUpQueueMode`、`approval_policy`、`web_search`、`sandbox_workspace_write.network_access`、`memories.*`、`features.*`、`model_verbosity`。
  - このため、設定画面の「構成」には `server.sandbox` のスイッチ（コマンドをサンドボックスの中で実行する）だけを出す。承認ポリシー・ウェブ検索・ネットワークアクセス・メモリの 3 つのスイッチ・実験機能・`config.toml` を開くボタンは出さない（押してもエラーになるか、何も変わらないため）。承認の段階は、入力欄の権限のメニューで会話ごとに選ぶ。
  - フォローアップの動作（キューに追加／今すぐ反映）は GUI だけが使う設定なので、GUI の設定ファイル（`gui.json` の `followSteer`）に保存する。
  - 「パーソナライズ」の指示の編集欄は、開いている会話のプロジェクトの `AGENTS.md` を開く。エンジンが読むのはこのファイルだけ（`core/src/turn.rs` の `read_rules`）。
- 券ごとの `grants[]` と自動の観察の履歴：上の API が券の数と付与・期限の時刻しか返さないため。

## 未検証

- 実際の ChatGPT バックエンドでの動作（答えの形、`already_redeemed` の扱い、429 の頻度）。
- `mcp.json` を画面と人が同時に書いたときの競合（今までの `import/mcp` と同じく、読んで書き戻す）。
