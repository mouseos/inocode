# ほかのハーネスからの取り込み

- **対象と範囲：** Claude Code・Codex・Claude Desktop で用意したものを inocode で使えるようにする。順に、MCP サーバー、入れ済みのプラグイン、Codex のスキル、会話の履歴（取り込んだ会話から、失敗したことと守ることを inocode の道具で抜き出すかは、そのスレッドを初めて開いたときに人が決める）。この記録は MCP の分から書き、残りは作るときに足す。
- **関連コード：** `core/src/import.rs`（見つけ方・形の変換・書き込み）、`server/src/import.rs`（`inocode-server import mcp`、同じ名前のときに人に聞く）、`core/src/mcp/trust.rs`（取り込みで書いたプロジェクトのファイルを承認済みにする）。
- **根拠の状態：** UNSUPPORTED_APPROVED。組み合わせのための機能で、効果を示す研究はない（調べていない）。各ハーネスの形は、公式の説明と手元のファイルの形に合わせた（下記）。
- **ユーザーの承認：** 2026-11-30。「ほかのハーネスからのインポート機能作った？」「履歴とかMCPやスキル。codexならプラグイン。claudeならコネクタ」に続いて「全部作って、MCPから」。承認の質問で「四つとも作る」、MCP の形の質問で「一度写す」、読む元の質問で Claude Code の全体設定・Claude Code のプロジェクト設定・Codex・Claude Desktop のすべて、Codex の TOML の質問で「toml_edit を足す」、同じ名前の質問で「ユーザーに聞く」、プロジェクトの質問で「プロジェクトごとのMCPそもそもinocodeに作れ」（`mcp-client.md` の「プロジェクトごとのサーバー」）。履歴の使い方の質問で「そうだが使うかどうかは任意。初回にそのスレッド開いたときにやるかどうかを決める」。

## MCP サーバー

- コマンド：`inocode-server import mcp [--project <フォルダー>]`。そのときの設定を一度写す（あとで向こうを変えても、もう一度写すまで変わらない）。
- 読む元（ホームフォルダーの下）：
  - Claude Code：`~/.claude.json` の `mcpServers`（どのプロジェクトでも使うもの）。`--project` のときは、そのフォルダーの `.mcp.json` と、`~/.claude.json` の `projects` のそのフォルダーの `mcpServers`（Claude Code は `/` 区切りで書くので、区切りと Windows の大文字小文字を揃えて比べる）。
  - Codex：`~/.codex/config.toml` の `[mcp_servers.<名前>]`。
  - Claude Desktop：Windows は `AppData/Roaming/Claude`、macOS は `Library/Application Support/Claude`、それ以外は `.config/Claude` の `claude_desktop_config.json` の `mcpServers`。
- 書く先：どのプロジェクトでも使うものは `~/.inocode/mcp.json`、`--project` の分はそのフォルダーの `.inocode/mcp.json`（承認済みとして `mcp-trust.json` に残す。人が自分で写すため）。ファイルのほかの項目は残す。
- 形の変換：
  - Claude Code・Claude Desktop：`command`・`args`・`env`・`url`・`headers` を写す。`type`（stdio・http・sse）は `command` か `url` で決まるので捨てる。ほかの項目（`oauth` など）は写さず、そう伝える。`${NAME}` は inocode が埋めないので、そう伝える。
  - Codex：`command`・`args`・`env`・`url`・`startup_timeout_sec` を写し、`http_headers` を `headers` にする。`enabled = false` のサーバーは写さない。`bearer_token_env_var` は値を写さず、`Authorization` の見出しを足すよう伝える（鍵をファイルに写さないため）。`tools`（道具ごとの承認）・`cwd`・`env_http_headers` などは写さず、そう伝える。
- 同じ名前：書く先に同じ名前で同じ設定があれば何もしない。違う設定なら、両方を見せて置き換えるか聞く（`[y/N]`、答えがなければ置き換えない）。読む元どうしで同じ名前のときも、先に写したものとして同じように聞く（読む順は Claude Code、Codex、Claude Desktop）。
- 依存：Codex の TOML を読むために `toml_edit`（0.25、`parse` だけ）を足した。もともと別の依存を通して `Cargo.lock` にあり、新しく取ってくるものはない。

## プラグイン

- コマンド：`inocode-server import plugins`。入れ済みのフォルダーを `~/.inocode/plugins/installed/<カタログ>/<名前>` に写す（`.git` とリンクは写さない。inocode の入れ方と同じ）。通信はしない。
- 読む元：
  - Claude Code：`~/.claude/plugins/installed_plugins.json` の `plugins`（`名前@カタログ` ごとの `installPath`）。オンかオフかは `~/.claude/settings.json` の `enabledPlugins`（`false` と書かれたものだけオフ）。1 つのプロジェクトだけに入れたもの（`scope: "project"`）は写さず、そう伝える（inocode のプラグインはプロジェクトごとでないため）。
  - Codex：`~/.codex/config.toml` の `[plugins."名前@カタログ"]`（`enabled`）と、`~/.codex/plugins/cache/<カタログ>/<名前>/` の版のフォルダーのうち最後に変わったもの（`latest` は除く）。`openai-bundled`・`openai-primary-runtime` のものは Codex アプリの中の仕組みを前提にするので写さず、そう伝える。
- オンとオフ：向こうと同じにする（オフは inocode の `disabled.json` に入れる）。
- 同じプラグイン：inocode に同じ名前とカタログがあり、マニフェストの版が同じなら何もしない。版が違うか分からなければ、両方の版を見せて置き換えるか聞く（答えがなければ置き換えない）。
- ユーザーの承認：2026-11-30、入れ方の質問で「フォルダーを写す」、対象の質問で「全部、オンオフも写す」、Codex 内蔵の質問で「入れない」、同じものの質問で「人に聞く」。

## Codex のスキル

- 写さずにそのまま読む（Claude Code の `.claude` と同じ扱い）。人のスキルは `~/.inocode/skills`、`~/.claude/skills` の後に `~/.codex/skills`、`~/.agents/skills`。プロジェクトのスキルは `.inocode/skills`、`.claude/skills` の後に `.agents/skills`。同じ名前なら先のフォルダーのもの。モデルの道具も、人のスキルのフォルダーとして読める。
- Codex の決まりの場所（`~/.agents/skills` とリポジトリの `.agents/skills`、前からの `~/.codex/skills`）は、Codex の公式の説明と手元のフォルダーに合わせた。

## 検証

- `core/src/import.rs` の `the_servers_of_claude_code_codex_and_claude_desktop_are_found_and_written`：3 つのハーネスの形からの変換、写さない項目と `${NAME}`・`bearer_token_env_var` の知らせ、`enabled = false` を写さないこと、プロジェクトの分（`.mcp.json` と `~/.claude.json` の `projects`）、ほかの項目を残す書き込み、プロジェクトのファイルが承認済みになること。
- `server/tests/import_command.rs`（プロセスとして）：同じ名前で違う設定を `y` で置き換え、`n` で残す。プロジェクトの分がそのフォルダーの `.inocode/mcp.json` に書かれ、承認済みになる。答えがなければ置き換えない。
- `core/src/import.rs` の `the_plugins_of_claude_code_and_codex_are_found_and_installed_on_or_off`：Claude Code のオフのプラグインとプロジェクトだけのものの扱い、Codex の新しい版のフォルダーと内蔵カタログを写さないこと、`.git` を写さないこと、オンオフの写し。
- `server/tests/import_command.rs` の `plugins_are_copied_on_or_off_and_another_version_is_replaced_only_when_asked`：別の版を `n` で残し `y` で置き換える、オフがオフのまま、同じ版は何もしない。
- `core/src/commands.rs` の `own_commands_and_skills_are_read_from_inocode_then_claude_folders`：`~/.codex/skills`・`~/.agents/skills`・プロジェクトの `.agents/skills` のスキルが読まれ、同じ名前なら先のフォルダーのものになる。
- 未検証：本物の Claude Code・Codex・Claude Desktop のファイルからの取り込み（形は公式の説明と手元のファイルの形で確かめた）。
