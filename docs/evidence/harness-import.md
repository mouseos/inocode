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

## 会話の履歴

- 一覧と選び方：`inocode-server import history` が Claude Code（`~/.claude/projects/*/*.jsonl`）と Codex（`~/.codex/sessions` と `~/.codex/archived_sessions` の `rollout-*`、そのままか zstd）の会話を新しい順に番号つきで出し（日付、ハーネス、作業したフォルダー、人の最初の発言 80 文字、取り込み済みの印）、番号（`1,3,5-9`）か `all` で選ばせる。GUI 向けに、プロトコルの `import/history/list`（同じ一覧と `imported`）と `import/history {conversations: [{harness, id}]}`（会話ごとに `thread_id` か `error`）。人の発言がない会話は出さない。
- 取り込み：会話 1 つが 1 つのスレッドになる。作業したフォルダーがまだあればそのプロジェクトに入れ、題は人の最初の発言。どこから取り込んだかを `imports` の表（スキーマ 20）に残し、同じ会話は二度取り込まない。スレッドを消すと表からも消える。
- 形の変換：
  - 人の発言と答えの文はそのまま。Claude Code の `isMeta`・`isSidechain`（下請けの会話）・`isCompactSummary` の行、Codex が自分で足す発言（`<environment_context>`・`<user_instructions>`・`# AGENTS.md instructions` で始まるもの）と `developer` の発言は入れない。Claude Code が 1 つの答えを行に分けて書いたもの（同じ `message.id`）は 1 つの答えにまとめる。
  - 思考は入れない（書いたモデルに書いたとおりにしか返せない）。
  - 道具の呼び出し：inocode に同じ働きの道具があるものは、その名前と引数の形にして呼び出しのまま入れる（Claude Code の `Bash`→`shell`、`Read`→`read`、`Write`→`write`、`Edit`→`edit`、`MultiEdit`→`edits`、`Grep`→`find`、`WebFetch`→`fetch`、`WebSearch`→`search`。Codex の `shell`（`bash -lc` などの中身）・`shell_command`・`exec_command`→`shell`）。ないもの（Codex の `apply_patch`・`exec`、Claude Code の `TodoWrite`・`Task` など）は、答えの中の「(Called 名前 with 引数)」「(The result of 名前: 結果)」という文にする。結果のない呼び出しには「結果が残っていない」誤りの結果を足し、呼び出しのない結果は捨てる（どの提供元にも送れる形にするため）。
- ユーザーの承認：2026-11-30、対象の質問で「選ばせる。GUIならチェックボックス式。全洗濯もできる」、道具の質問で「Bashじゃなくてもコマンド呼び出しはあるでしょ。互換あるものに名前変えて。ないものに関しては文でいい」。
- 教訓とルールの抜き出し（任意）：取り込んだスレッドで初めてターンを始めたとき、抜き出すかを人に聞く（`approval` の問いで `tool` は `extract_lessons`。許すときに `content.model` で `provider/model` かモデルの名前を渡すとそのモデル、渡さなければそのスレッドのモデル）。答えは残し、二度は聞かない。GUI 向けに、`thread/read` が `imported`（`source`・`origin`・`extraction`：`undecided`・`declined`・`done`）を返し、`thread/extract {thread_id, extract, model?}` でその場で答え、抜き出す。
  - 抜き出し方：会話を 6 万文字ずつに分け（道具の結果は 1,000 文字まで）、モデルに失敗したことの教訓（いつ・何をする・なぜ）と、人がいつも守るよう言ったルール（人の言葉そのままの引用）を JSON で返させる。教訓は lesson の道具と同じ形の候補として、ルールは人の発言の中に引用が見つかったものだけ候補のルールとして、そのスレッドのプロジェクトに残す。どちらも人が確かめるまで使われない。ターンから始めたときは、ターンを待たせずに後で抜き出し、失敗したら次のターンでまた聞く。
  - ユーザーの承認：2026-11-30、「履歴を読んでこの独自ツール軍も使えばいい。そうすれば失敗や守ることを履歴から抜き出せる」、聞き方の質問で「最初のターンで聞く＋メソッド」、モデルの質問で「選択制。デフォルトそのスレッドのモデル」。
- GUI の問いの行で、抜き出すモデルを選び、進み具合と結果を出す（UNSUPPORTED_APPROVED。効果を示す研究は調べていない）：
  - ユーザーの指摘（2026-12-21）：「抜き出すか？」の問いで押したのに無反応で終わった。モデル未選択時は選ばせる、インポートしたものの元のモデルを指定させる、進捗を見せる、という趣旨（音声入力で文が崩れていたため、作業者が読み取った）。
  - 原因（コードの確認）：「抽出する」は行を閉じて `thread/extract` を送るだけで、その返事（件数・失敗）を GUI がどこにも出していなかった。DB では「rakuten hand」の 3 スレッドの `extraction` が `undecided` のままで、抜き出しが失敗して戻ったとみられる（失敗の理由は残っておらず不明）。取り込んだスレッドにはモデルの設定がなく、入力欄も「モデルを選んでください」になる。
  - 作り：`thread/read` の `imported` に `model`（取り込んだ会話が最後に使ったモデル。Claude Code が自分の文に付ける `<synthetic>` は除く）を足した。問いの行にモデルの選択を置き、InoCode で使えれば取り込み元のモデル（「（取り込み元）」と付ける）、なければ入力欄のモデルを選んでおく。どちらもなければ、選ぶまで「抽出する」は押せない。取り込み元のモデルが使えないときは、そう書く。押すと選んだモデルで `thread/extract` を送り、会話を分けた部分ごとに `background` の `{"kind":"extraction","state":"running","part","parts"}` を出し、行に「何部分のうち何部分目を読んでいるか」を出す。終わると件数か失敗の理由と「閉じる」を出す。行の文を 1 行目、選択とボタンを 2 行目に分けた（作業者の判断）。
  - 確認（本物のサーバー、GUI を操作）：「rakuten hand 5g」のスレッドで、取り込み元が `<synthetic>` で使えない旨が出て、モデルが未選択のため「抽出する」が押せなかった。DeepAI の無料モデル Nemotron 3.5 Lightning Free を選んで押すと「会話を 1 部分に分け、1 部分目を読んでいます」と出て、約 15 秒で「失敗の教訓 0 件…」と結果が出た（このスレッドは依頼 1 つと断りの返事だけ）。別の小さい取り込みスレッド（「rakuten handのブートローダーを解析して…」の 2 発言のもの）で、取り込み元の「Claude Sonnet 5（取り込み元）」が選ばれた状態で出ることを画面写しで確かめた。大きい「rakuten hand」のスレッド（約 100 万文字）での抜き出しは試していない。
  - CUI（GUI と組で直す決まりによる）：`inocode-server run` は人への問いをすべて断るため、取り込んだスレッドの抜き出しを選べなかった。`/extract [provider/model か model]`（ターンの後に使える）を足し、渡したモデル、渡さなければスレッドのモデルで `thread/extract` と同じことをし、読んでいる部分を標準エラーに「reading part N of M」と出し、件数を返す。確認（本物のサーバー、2026-12-21）：スレッド 27 で `/extract deepai/nemotron-3.5-lightning-free` が「reading part 1 of 1」を出し、教訓 1 件・ルール 1 件を候補として残した。CUI の `run` で取り込んだスレッドの最初のターンを始めると、抜き出しの問いも断られ、`declined` として残る（この作業では変えていない）。
  - 概要を 1 件に（2026-12-21、ユーザーの指示「直して」）：約 100 万文字のスレッド 26 を CUI の `/extract deepai/nemotron-3.5-lightning-free` で抜き出すと（本物のサーバー、約 3 分）、14 部分を読み、教訓 36・ルール 3・手順 23・概要 13 の候補が残った。概要は部分ごとに 1 件ずつ作られていた。1 つのスレッドは 1 つのプロジェクトなので、部分ごとの概要の行をつなぎ、同じ行は 1 度だけにして、概要の候補を 1 件だけ残すようにした（言い換えの重なりは残る。まとめ方は作業者の判断）。確認：`history_lessons::tests::the_parts_overviews_become_one_without_repeated_lines`。直す前に残った 13 件はそのまま。
- まとめての分析と、手順・概要の抜き出し（UNSUPPORTED_APPROVED。効果を示す研究は調べていない）：
  - ユーザーの判断（2026-12-15）：「インポートと会話履歴の分析を行い失敗など今ある既存ツールに登録していく」。質問への答えは、取り込み元は「Claude Code と Codex だけでいい」（claude.ai・ChatGPT のエクスポートは取り込まない）、分析は「選んだ会話をまとめて分析」、抜き出すものは「失敗とルールだけ（今のまま）」「うまくいった手順も」「プロジェクトの概要も」の 3 つ（3 つとも選ばれたので、失敗とルールに手順と概要を足す）。「あと正しくパースで来ているかも検査」。
  - 抜き出すもの：失敗の教訓とルールに加えて、問題が解けたときのやり方（手順：いつ・手順・なぜ効いたか）を `Procedure` の候補として、会話から分かるプロジェクトの作りと約束事を知識タブの概要への追記（`overviewAppend`）の候補として残す。どれも人が承認するまで使われない。手順が本当に効くかを確かめる手段はない（承認時に伝えた）。
  - まとめての分析：GUI の取り込みの画面で選んだ会話を、取り込みのあとに 1 件ずつ `thread/extract` で分析する（モデルを選べる）。CUI の `inocode-server import history` は、取り込みのあとに分析する会話の番号とモデルを聞く。
- 手元での確認（2026-11-30、この機械の会話で。中身は出さず数だけ）：見つかった 580 件すべてが変換でき、Anthropic と Responses の両方の形にできた（合わせて 114,495 件の発言）。
- 手元での確認（2026-12-15、ユーザーの依頼「正しくパースで来ているかも検査」。この機械の会話で、中身は出さず数だけ）：
  - 元ファイルの数え：Claude Code 47 ファイル、Codex 550 ファイル（549 は zstd 圧縮）。壊れた JSON 行は、書き込み途中の行を除いて 0、UTF-8 として読めない行は 0。
  - 見つけた不具合：人の発言として、ハーネスが差し込んだ文を取り込んでいた。Claude Code では `<task-notification>` 1,526 件・`<system-reminder>` 210 件・`<command-name>` 16 件など、Codex では `<goal_context>` 3,457 件・`<codex_internal_context>` 2,012 件・`<heartbeat>` 618 件・`<turn_aborted>` 260 件など。分析で、人の決まりと取り違えるおそれがあった。
  - 直し方：発言の部分ごとに、先頭にある閉じたタグの塊（通知などが人の言葉の前に付いたもの）を外し、全体が一つのタグで包まれたもの（`<pasted_content>` は人の貼り付けなので除く）と `# AGENTS.md instructions` を外す。IDE の文脈（`# Context from my IDE setup:`・`# Files mentioned by the user:`）は、その下の「## My request…」だけを取る。
  - 直した後（`import_history::tests::the_conversations_on_this_machine_are_read_whole`、`--ignored` で実行）：578 件すべて変換でき、人の発言 10,268 件、回答 61,591 件。元ファイルのツール呼び出し 142,370 件と、変換後の呼び出し（inocode の呼び出しか、文としての呼び出し）142,370 件が一致（数は読んだ時点の会話による）。
  - 本物のサーバーでの分析（2026-12-15、DeepAI `glm-5.3-flash`、CUI `import history`）：17 件の発言の会話 1 件から、失敗 0・ルール 0・手順 3・概要 1 の候補ができた。最初は DeepAI が「provider is unavailable」で断った。分析の要求がスレッドの中の要求として送られておらず（`pool::in_thread` の外）、スレッドの鍵が付いていなかったため。変換後の人の発言に、ハーネスの差し込みは 0 件。

## 検証

- `core/src/import.rs` の `the_servers_of_claude_code_codex_and_claude_desktop_are_found_and_written`：3 つのハーネスの形からの変換、写さない項目と `${NAME}`・`bearer_token_env_var` の知らせ、`enabled = false` を写さないこと、プロジェクトの分（`.mcp.json` と `~/.claude.json` の `projects`）、ほかの項目を残す書き込み、プロジェクトのファイルが承認済みになること。
- `server/tests/import_command.rs`（プロセスとして）：同じ名前で違う設定を `y` で置き換え、`n` で残す。プロジェクトの分がそのフォルダーの `.inocode/mcp.json` に書かれ、承認済みになる。答えがなければ置き換えない。
- `core/src/import.rs` の `the_plugins_of_claude_code_and_codex_are_found_and_installed_on_or_off`：Claude Code のオフのプラグインとプロジェクトだけのものの扱い、Codex の新しい版のフォルダーと内蔵カタログを写さないこと、`.git` を写さないこと、オンオフの写し。
- `server/tests/import_command.rs` の `plugins_are_copied_on_or_off_and_another_version_is_replaced_only_when_asked`：別の版を `n` で残し `y` で置き換える、オフがオフのまま、同じ版は何もしない。
- `core/src/commands.rs` の `own_commands_and_skills_are_read_from_inocode_then_claude_folders`：`~/.codex/skills`・`~/.agents/skills`・プロジェクトの `.agents/skills` のスキルが読まれ、同じ名前なら先のフォルダーのものになる。
- `core/src/import_history.rs` の `a_claude_code_conversation_becomes_inocodes_messages`・`a_codex_conversation_unpacked_becomes_inocodes_messages`：一覧（フォルダー、最初の発言）、入れない行、答えのまとめ、呼び出しの名前と引数の変換、文にする呼び出しと結果、結果のない呼び出し、zstd の展開、どちらの提供元の形にもできること。`core/src/store_imports.rs`：取り込みの記録、二度目の取り込みを断ること、スレッドを消すと記録も消えること。
- `server/tests/import_command.rs` の `chosen_conversations_become_threads_once`（プロセス）：番号で選ぶ、`all`、取り込み済みを飛ばす、何も選ばない。`server/tests/commands_tcp.rs` の `conversations_of_other_harnesses_are_listed_and_imported_as_threads`：`import/history/list` と `import/history`、二度目は `imported before`、スレッドに発言が入る。
- `core/src/history_lessons.rs` の `the_conversation_is_shown_in_parts_with_the_persons_words_apart`：会話の文の形、ハーネスの発言を入れないこと。`server/tests/turn_tcp.rs` の `the_first_turn_of_an_imported_thread_asks_and_draws_its_lessons_and_rules`（模擬サーバー）：最初のターンで `extract_lessons` を聞き、許すとターンの後に教訓 1 件とルール 1 件が候補で残る（人の発言にない引用のルールは残らない）、`extraction` が `done`、次のターンは聞かない。`an_imported_threads_lessons_are_drawn_by_method_or_declined`：断ると `declined`、`thread/extract` で抜き出せる、取り込んでいないスレッドには `invalid_params`。
- 未検証（抜き出し）：本物のモデルでの抜き出しの質と費用（本物のモデルでの実行は承認が要る）。
- 未検証：本物の Claude Code・Codex・Claude Desktop のファイルからの取り込み（形は公式の説明と手元のファイルの形で確かめた）。
