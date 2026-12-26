# モデル・プロバイダ固有の機能で、公式クライアントにあって inocode にないもの

- **対象と範囲：** Claude（サブスクと API キー）と ChatGPT（Codex のサインイン）の公式クライアントがリクエストに入れる、または画面で選べるモデル固有の機能と、inocode の差。洗い出しだけで、ここに書いた項目は（下の「実装したもの」を除き）実装していない。
- **ユーザーの指示（2026-12-18）：** 「他にもモデル固有の機能不足を洗い出しておくこと。私に問うことなく進めなさい。」
- **根拠の状態：** 洗い出しの記録。各項目を実装するときは、その項目ごとに根拠を調べ直すか、承認を得る（UNSUPPORTED_PENDING）。
- **調べ方（作業者、2026-12-18）：** inocode のコードを grep。Claude Code 2.1.284（`~/.local/bin/claude.exe`）の同梱 JS の文字列。openai/codex の手元の checkout（commit 683bd170dc、2026-06-18。半年前なので今の Codex とは違うかもしれない）。platform.claude.com の文書（fast-mode、context-editing、compaction、context-windows、prompt-caching、effort、structured-outputs。2026-12-18 に取得）。
- **限界：** 本物のリクエストは送っていない。「影響」と書いたものは推測で、測っていない。Claude Code は圧縮された JS からの文字列の読み取りで、各ベータを送る条件の一部（`tengu_*` などの機能フラグ）は読めていない。

## 差（利用者が気づきやすい順）

1. **Fast（速い区分）を送っていない。** 確認: コード。
   - 公式：Claude API は本文に `speed: "fast"`（Opus 5.5・Fable 5.2・Mythos 5.2。Opus 5 はベータ `fast-mode-2026-02-01` が要る）。Claude Code は fast mode のとき `speed:"fast"` とベータ `fast-mode-2026-02-01` を付ける。Codex は一覧に出ている `service_tier`（例 `priority`）を送る（`codex-rs/core/src/client.rs:819,836`）。
   - inocode：ChatGPT の一覧の区分は読んでいる（`core/src/llm.rs` の `speed_tiers_of`）が、`core/`・`server/` のどこもリクエストに `service_tier` や `speed` を入れていない。GUI の Fast の行は inocode のサーバーへは何も伝えていなかった。→ このとき実装した（下）。
2. **Claude の推論の強さの既定が medium。** 確認: コードと文書。
   - 公式：API の既定は Opus 5.5 と Haiku 5.5 だけ medium、ほかは high。省くとモデルの既定になる（https://platform.claude.com/docs/en/build-with-claude/effort）。
   - inocode：`Llm::effort()` は gpt-oauth だけ一覧の既定を見て、ほかは `FALLBACK_EFFORT = Medium` を明示して送る。影響（推測）：Sonnet 5.5・Fable・Mythos・Opus 5 などが Claude Code より 1 段低い強さで動く。
3. **Claude の構造化出力を使っていない。** 確認: コードと文書。`output_config.format`（json_schema）とツールの `strict: true` は一般提供。inocode は Anthropic の分岐を空にしていて（`core/src/llm.rs` の `ProviderKind::Anthropic => {}`）、その説明の「Anthropic にはない」は古い。
4. **Claude のサーバー側の文脈の整理（`context_management`）を送っていない。** 確認: コードと Claude Code の文字列。Claude Code は `clear_thinking_20251015` と道具の結果の整理を、ベータ `context-management-2025-06-27` で送る。
5. **サーバー側の圧縮を使っていない。** 確認: コードと文書。Claude はベータ `compact-2026-09-04`（`compact_20260112`）、Codex は `POST /responses/compact`。inocode は自前の要約だけ（`core/src/compaction.rs`）。
6. **プロンプトキャッシュ。** 確認: コード。
   - Claude：inocode は常に 5 分。Claude Code は対象のサブスクで 1 時間（`ttl:"1h"`、ベータ `extended-cache-ttl-2025-04-11`）。
   - ChatGPT：Codex は毎回 `prompt_cache_key = スレッド id` と `client_metadata`、`x-codex-turn-state` を送る。inocode は DeepAI の経路でしか `prompt_cache_key` を送らない。影響（推測）：キャッシュの当たりが減り、最初の文字が遅く、使用量が増える。
7. **GPT の `text.verbosity` を送っていない。** 確認: コード。Codex は gpt-5.5・5.4・5.3-codex・5.2 で `low`、gpt-5.4-mini で `medium`。影響（推測）：inocode の GPT の答えが長め。
8. **Claude の 1M 文脈。** inocode は `/v1/models` の `max_input_tokens` を読み、`context-1m-…` は送らない。文書では今のモデルはベータなしで 1M。サブスクのどのプランでも 1M かは未確認。
9. **推論の型の対応漏れ（`core/src/reasoning.rs` の `adaptive()`）。** 確認: コード。Mythos と Opus 4.6・Sonnet 4.6 が適応型に入っておらず、古い `budget_tokens` で送る。影響（推測）：Mythos で 400 になる恐れ。
10. **プロバイダ側の道具がない。** 確認: コード。Claude のウェブ検索・ウェブ取得・コード実行・メモリ・道具検索、Codex の `web_search`・`image_generation`・`tool_search`。inocode は自前の関数の道具だけ（ウェブ検索と取得は手元で動く自前のもの）。利用者に見える差：GPT で画像を作れない。
11. **Codex の自由形式の `apply_patch`（`type:"custom"`）と、モデルごとの道具の形（`shell_type`、`truncation_policy`）を使っていない。** 確認: コード。
12. **Codex の一覧のモデルごとの値を読んでいない。** `base_instructions`、`auto_compact_token_limit`、`default_reasoning_summary`、`supports_parallel_tool_calls`、`prefer_websockets` など。確認: コード。
13. **小さな差。** `parallel_tool_calls` を送らない（既定が true なので影響は小さいと推測）。Claude の `metadata` を送らない。`anthropic-version` が `2023-06-01`（文書の例は `2026-10-21`。違いは未確認）。Codex は WebSocket も使うが inocode は SSE だけ。Claude Code にはほかにも多くのベータ（`task-budgets-2026-03-13`、`effort-2025-11-24` など）があり、普通のターンでどれを送るかは分かっていない。

## 実装したもの

- 1 の Fast と、ChatGPT の Daybreak のスイッチ、Claude の CVP のバッジ：`docs/evidence/model-switches.md`。
