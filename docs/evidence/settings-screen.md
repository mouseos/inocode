# 設定画面とアカウント画面の要求：MCP サーバーとスキルの編集、ログアウト、リセット券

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
  - 範囲外（作らなかったもの。理由は下の「作らなかった要求」）：`inocode/flags/*`、`inocode/params/*`、`experimentalFeature/list`、`config/value/write` の MCP 以外のキー、券の `grants[]`（券ごとの id・名前・期限・`clears`）、券を使う前後の自動の観察（`usedElsewhere`・`expired`・`quotaReset`）。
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
  - `core/src/store.rs`：`SCHEMA_V21`（`reset_credit_spends` 表）。
  - `server/src/lib.rs`：上の要求の振り分け。
  - テスト：`server/tests/settings_screen_tcp.rs`（6 件）、`core/src/commands.rs` の `a_skill_turned_off_is_listed_but_neither_offered_nor_run`、`core/src/reset_credit.rs` の 2 件、`core/src/usage.rs` の `wham_windows_keep_their_order_and_units`（券の数）。
- **根拠の状態：** UNSUPPORTED_APPROVED。研究根拠：未確認（画面の編集操作と外部サービスの仕様への追従で、効き目を測る学術研究は当てはまらない。調べていない）。
- **ユーザーの承認：** 2026-12-11。依頼側（リード）の質問で、ユーザーが次の選択肢を選んだ。
  - 「実験フラグと調整値」（設定画面のフラグと調整値）
  - 「MCP とスキルの編集」（MCP サーバーの追加・削除・有効化、スキルの有効・無効）
  - 「リセット券とログアウト」（使用量の枠のリセット券を使うこととその履歴、アカウントのログアウト）
  - 次のことは作業者（Claude）が決めた：要求の結果の形（GUI が読まないところ）、`mcp.json` の `enabled` という名前（Codex の名前）、`skills-disabled.json` に置くこと、`account/logout` が既定のプロバイダーの今のアカウントを消すこと、リセット券を ChatGPT だけにすること、失敗の `reason` の割り当て、`reset` のあとに冷却を解くこと、履歴の日本語の文。

## 外部の仕様（研究ではない）

- ChatGPT のリセット券：opencodex の調査メモ `refs/opencodex/devlog/_fin/290_rate-limit-reset-credits/01_codex-rs-api-research.md`（Codex の PR #28143・#28154 の読み取り）と実装 `refs/opencodex/src/codex/auth-api/reset-credit-service.ts`。
  - `GET /backend-api/wham/rate-limit-reset-credits` → `{credits: [{granted_at, expires_at}], available_count?}`。
  - `POST /backend-api/wham/rate-limit-reset-credits/consume`、本文 `{redeem_request_id}` → `{code}`。code は `reset`・`nothing_to_reset`・`no_credit`・`already_redeemed`。同じ `redeem_request_id` は 1 回しか使われない。
  - `GET /backend-api/wham/usage` の `rate_limit_reset_credits.available_count`（ワークスペースのアカウントなどでは無い）。
  - 認証は使用量と同じ（`Authorization: Bearer`、`ChatGPT-Account-Id`）。Codex の時間制限は 10 秒。
- Claude・Muse・DeepAI：参照実装（`refs/claude-2.1.181`、opencodex、opencodex-muse）にリセット券の API は見つからなかった。GUI の見本（`gui/tests/fixtures/contract/accounts-resetCredit-*.json`）にある券ごとの `grants[]`・`label`・`clears` を返す API も見つからなかった。
- 実際の ChatGPT バックエンドには送っていない（模擬サーバーでの試験だけ）。

## 作らなかった要求（理由）

- `inocode/flags/read`・`write`：GUI の 11 個のフラグ（`metrics.enabled`、`wait.event_driven`、`knowledge.enabled`、`knowledge.pinned_rules`、`knowledge.guard`、`protocol.enabled`、`peer_messaging.enabled`、`advisor.enabled`、`compaction.persist_large_output`、`team.auto_select`、`evidence.enabled`）は、どれも core に入り切りできる動作が無い（core を検索して該当なし）。作ると、何も変えないスイッチになる。
- `inocode/params/read`・`write`：GUI の 14 個の値（`advisor.*`、`compaction.reattach_files`・`reattach_tokens`・`max_consecutive_failures`・`preview_bytes`、`team.*`）も、core に対応する動作が無い。近いのは `core/src/turn.rs` の `REPEAT_WARNING`（同じ失敗が 3 回続いた呼び出しの結果に警告を付ける）だが、`advisor.same_failure_k` は相談役のための値で、同じものではない。
- `experimentalFeature/list`：core に実験機能の一覧が無い。
- `config/value/write` の MCP 以外のキー：
  - 別の要求で書けるもの：`model_provider`・`model_reasoning_summary`（`settings/set` の `default`）、`sandbox_mode`（`settings/set` の `server.sandbox`、真偽値だけ）、`model_providers.<id>`（`providers/add`・`update`・`remove`）、`plugins."<id>".enabled`（`plugins/enable`・`disable`）、`projects."<path>".trust_level`（`folders/trust`）。
  - core に動作が無いもの：`desktop.followUpQueueMode`、`approval_policy`、`web_search`、`sandbox_workspace_write.network_access`、`memories.*`、`features.*`、`model_verbosity`。
- 券ごとの `grants[]` と自動の観察の履歴：上の API が券の数と付与・期限の時刻しか返さないため。

## 未検証

- 実際の ChatGPT バックエンドでの動作（答えの形、`already_redeemed` の扱い、429 の頻度）。
- `mcp.json` を画面と人が同時に書いたときの競合（今までの `import/mcp` と同じく、読んで書き戻す）。
