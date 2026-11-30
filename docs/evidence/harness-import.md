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

## 検証

- `core/src/import.rs` の `the_servers_of_claude_code_codex_and_claude_desktop_are_found_and_written`：3 つのハーネスの形からの変換、写さない項目と `${NAME}`・`bearer_token_env_var` の知らせ、`enabled = false` を写さないこと、プロジェクトの分（`.mcp.json` と `~/.claude.json` の `projects`）、ほかの項目を残す書き込み、プロジェクトのファイルが承認済みになること。
- `server/tests/import_command.rs`（プロセスとして）：同じ名前で違う設定を `y` で置き換え、`n` で残す。プロジェクトの分がそのフォルダーの `.inocode/mcp.json` に書かれ、承認済みになる。答えがなければ置き換えない。
- 未検証：本物の Claude Code・Codex・Claude Desktop のファイルからの取り込み（形は公式の説明と手元のファイルの形で確かめた）。
