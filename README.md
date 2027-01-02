# inocode

TCP 上で動く JSON / 生バイナリ混在のフレームプロトコルライブラリと、その上に載る要求処理（Core）と独立 Server。OpenAI 互換 API への接続と、応答テキストの逐次配送に対応する。

## 構成

- ルートクレート `inocode` — 16 バイト固定ヘッダーのフレーム入出力。TCP のみを扱い、上位機能を持たない。
- `core` (`inocode-core`) — 要求・応答・イベントの型、SSE 解析、OpenAI 互換 API クライアント。TCP 依存なし。
- `server` (`inocode-server`) — 接続受付と要求の振り分け、生成タスク、独立実行ファイル。
- `gui` (`inocode-desktop`) — Slint の画面。サーバーにループバックの TCP でつなぎ、つながらなければサーバーを起動する。

## プロトコル（第1段階から変更なし）

```text
0       4   5     6        8                        16
+-------+---+-----+--------+-------------------------+
| len   | T | F   | rsvd   | stream id               |
+-------+---+-----+--------+-------------------------+
```

- `len` は u32 ビッグエンディアンで、自身の後ろ 12 バイトとペイロードの合計。
- `T` は 1 = JSON、2 = 生バイナリ、3 = バイナリ終端。`F`（Flags）と rsvd は 0 のみ許可し、受信時に 0 以外は拒否する。
- `stream id` は u64。JSON と生バイナリは同一接続で混在できる。Base64 は使わない。
- 1 フレームのペイロード上限は既定 16 MiB。大きな転送は複数フレームに分割する。

## 要求と応答

要求は JSON フレームのペイロード。

```json
{"id": 1, "method": "echo", "params": {"text": "hello"}}
```

| method | params | 応答 |
| --- | --- | --- |
| `ping` | なし | `{"id": 1, "result": {"pong": true}}` |
| `echo` | 任意 | `{"id": 1, "result": <params>}` |
| `chat` | `{"prompt": "..."}` | 同一 Stream ID 上のイベント列（下記） |
| `cancel` | `{"request_id": <u64>}` | `{"id": ..., "result": {"cancelled": <bool>}}` |

エラーは `{"id": <id or null>, "error": {"code": "...", "message": "..."}}`。コードは `invalid_json`、`invalid_request`、`invalid_params`、`unknown_method`、`duplicate_id`、`provider_unconfigured`、`provider_config`、`provider_http`、`provider_protocol`、`provider_stream`。

### 生成イベント

`chat` は 1 つの応答ではなく、要求 ID を保ったイベントを順に返す。

```json
{"id": 1, "event": "started"}
{"id": 1, "event": "delta", "text": "こん"}
{"id": 1, "event": "delta", "text": "にちは"}
{"id": 1, "event": "completed"}
```

失敗時は `{"id": 1, "event": "failed", "error": {"code": "...", "message": "..."}}`、中断時は `{"id": 1, "event": "cancelled"}`。終端イベントは 1 要求につき 1 回。`cancel` が `{"cancelled": true}` を返した場合、その要求の終端は必ず `cancelled` になり、生成の全段階（HTTP 要求開始、応答ヘッダー待ち、SSE 受信、送信キュー待ち）で中断できる。

## 設定

設定は `~/.inocode/settings.json`（`inocode.db` と同じフォルダー。ビルドした版では「[開発環境](#開発環境)」の場所）の 1 つのファイルに書く。環境変数では設定しない。API キーとログインの認証情報はこのファイルに書かず、認証情報の保管場所（`~/.inocode/auth.json`）に置く。設計と根拠：[docs/evidence/account-pool.md](docs/evidence/account-pool.md)。

```json
{
  "providers": {
    "logfare": {"kind": "openai", "default_model": "logfare/auto"},
    "claude-oauth": {"kind": "claude-oauth", "reasoning": {"effort": "medium"}},
    "local": {"kind": "openai", "base_url": "http://localhost:11434/v1", "default_model": "qwen3",
              "models": ["qwen3"], "translation": {"outgoing": true, "model_language": "English"}}
  },
  "default": {"provider": "claude-oauth", "model": "claude-sonnet-5", "effort": "high", "summary": "auto"},
  "roles": {
    "compact": {"model": "claude-haiku-5-5"},
    "explore": {"provider": "logfare", "model": "logfare/auto"},
    "colleague": {"provider": "claude-oauth", "model": "claude-opus-5-5", "effort": "high"}
  },
  "server": {"port": 8787, "sandbox": true}
}
```

- `providers`：id ごとのプロバイダー。
  - `kind`：`openai`（`/chat/completions`、Bearer）、`anthropic`（`/messages`、`x-api-key` ＋ `anthropic-version: 2023-06-01`）、`responses`（`/responses`、Bearer）、ログインで使う `claude-oauth` / `gpt-oauth` / `muse-code` / `deepai`（下表）。
  - `base_url`：省くと種類ごとの既定。`https` か、`http://localhost`・`127.0.0.1`・`[::1]` だけ。
  - `default_model`：省くと種類ごとの既定。`models`：使うモデルの一覧。省くと接続先から取る。
  - `reasoning`：このプロバイダーのモデルの思考の深さ（`none` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max`、`ultra` は `max`）と要約（`auto` / `concise` / `detailed` / `none`）の既定。省くと、深さはモデルの一覧の既定、なければ `medium`。
  - `translation`：英語などしか話せないモデル向けに、送る文を訳す設定（`outgoing`、`model_language`）。値は保存するが、送る文の翻訳はまだ実装していない。
  - `disabled`：`true` で使わない。`client_version`：ChatGPT のモデル一覧に名乗る版（既定は全部が見える `99.0.0`）。
- `default`：新しい会話のプロバイダー・モデル・思考の深さ・要約。会話は始めたときの `default` を持ち続け、`thread/settings` で会話ごとに変えられる。
- `roles`：補助役のモデル。`review`（`auto` モードの審査）、`compact`（圧縮の要約）、`explore`（道具 `explore`）、`check`（ゴールの判定。省くと同僚、なければ会話のモデル）、`colleague`（行き詰まったときの同僚。省くと同僚なし）。`refused`（断られたターンを答えるモデルの `models` と `stay_after`。下の「断られたターン」）。各 `{provider, model, effort}`。`provider` を省くと会話と同じプロバイダー、`model` を省くと会話と同じモデル（`provider` を書いたときはそのプロバイダーの既定）。役ごと省くと会話のモデルが行う。
- `server`：`port`（既定 `8787`、待ち受けは常に `127.0.0.1`）、`sandbox`（既定 `true`）。起動時の `--port N`・`--sandbox on|off` がこれより優先する。

最初に起動したとき `providers` が無ければ、保存済みの認証情報から作る：`logfare` の API キーがあれば `logfare`（`openai`、`https://logfare.ai/v1`、`logfare/auto`）、ログイン済みの種類ごとにその種類の名前の項目。`default` は最初のもの。

| `kind` | API 形式と既定エンドポイント | 既定モデル | 認証 |
| --- | --- | --- | --- |
| `openai` / `anthropic` / `responses` | 各形式、`https://logfare.ai/v1` | `logfare/auto` | `inocode-server key set <id>` で保存した API キー（このコンピューターの接続先は無くてもよい） |
| `claude-oauth` | Anthropic Messages、`https://api.anthropic.com/v1/messages` | `claude-sonnet-5` | OAuth Bearer（失効前に自動更新） |
| `gpt-oauth` | OpenAI Responses、`https://chatgpt.com/backend-api/codex/responses` | `gpt-5.2-codex` | OAuth Bearer ＋ `chatgpt-account-id` |
| `muse-code` | OpenAI Responses、`https://api.meta.ai/v1/responses` | `muse-spark-1.3` | 保存済みサブスクリプションキー（`LLM|`） |
| `deepai` | モデルごとに Chat Completions または Responses、`https://api.deepai.org/deepai_code` | `glm-5.3-flash` | 保存済み `api-key` ＋チェックイン（`docs/evidence/deepai-code-provider.md`） |

Anthropic 方式の `max_tokens` は思考の指定に応じて決まる（思考なしで 8192。思考トークンが `max_tokens` を共有するため。`docs/evidence/anthropic-messages.md`、`docs/evidence/reasoning-controls.md` 参照）。TCP プロトコル、イベント形式、`cancel` の意味は全方式で同じ。

### API キーとログイン

```bash
cargo run --release -p inocode-server -- key set logfare      # キーを入力（画面に出さない）。パイプでも渡せる
cargo run --release -p inocode-server -- login claude       # ブラウザで承認（失敗時は --code でコード貼り付け）
cargo run --release -p inocode-server -- login gpt          # ブラウザで承認
cargo run --release -p inocode-server -- login muse-code    # デバイスコードをブラウザで承認
cargo run --release -p inocode-server -- login deepai
```

- キーは認証情報の保管場所に `api-key/<プロバイダーの id>` という名前で保存する。
- OpenAI 互換の接続先は自分で足せる。GUI では設定の「プロバイダー」→「プロバイダーを追加」→「一覧にないプロバイダーを追加」。コマンドでは `/providers add 〈id〉 openai 〈ベース URL〉` のあと `inocode-server key set 〈id〉`。このコンピューターの接続先（例：opencodex の `http://localhost:10100/v1`）はキー無しで使える（`docs/evidence/custom-endpoint.md`）。
- ログインすると、その種類のプロバイダーが `providers` に無ければ足す（`default` が空ならそれにする）。
- 認証情報の値は Debug 出力・ログに出ない。トークンは要求時に失効を確認し、期限切れなら更新トークンで自動更新する。

### 1 回だけ実行する（`run`）

```bash
cargo run --release -p inocode-server -- run "テストを直して"              # 最後の答えを標準出力に出す
cargo run --release -p inocode-server -- run --json --mode full "…"       # 出来事を 1 行に 1 つの JSON で出す
```

- 今いるフォルダ（`--project` で変えられる）で新しい会話を始め、1 回のターンを最後まで走らせる。`--thread N` で続きの会話にする。指示を書かなければ標準入力を読む。
- 人に聞く問い（承認・計画・MCP の質問）はその場で断る。`--mode` で承認のモード（`ask`・`on-request`・`auto`・`full`）を選ぶ。
- サーバーが同じデータベースで動いていればそこへ頼み、動いていなければこのプロセスの中で開く（`docs/evidence/run-command.md`）。

> `gpt-oauth` のモデル一覧は ChatGPT アカウントごとに異なります（既定の `gpt-5.2-codex` が一覧にないアカウントでは `model_not_found` になります）。`inocode-server models gpt-oauth` で利用可能なモデルを確認し、`default_model` か会話の `model` で選んでください。

### 設定のプロトコル

| メソッド | params | result |
| --- | --- | --- |
| `providers/list` | なし | `{providers: [{id, kind, …設定, effective_base_url, effective_default_model, credential}], default}`。`credential` は認証情報があるか（読めなければ `null`） |
| `providers/add` | `{id, kind, base_url?, default_model?, models?, reasoning?, translation?, disabled?, client_version?}` | `{provider}`。同じ id、知らない種類、`https` でも localhost でもない URL は `invalid_params` |
| `providers/update` | `{id, …変える項目}`。`null` で既定に戻す | `{provider}` |
| `providers/remove` | `{id}` | `{removed: id}`。`default` か役が選んでいれば `provider_in_use`（どこで選んでいるかを書く） |
| `models/list` | `{provider}` | `{models: [...]}`（`models` と同じ形）。`models` を書いたプロバイダーはその一覧 |
| `models/enabled` | `{provider, model, enabled}`。`false` のモデルは一覧に出ず、会話・役・コンボのどこからも使えない（`model_disabled`） | `{disabled_models}` |
| `combos/list` | なし | `{combos: [{name, strategy, targets: [{provider, model, weight, error, rests_until_ms}]}]}` |
| `combos/set` | `{name, strategy?, targets?}`。同じ名前があれば、書いた項目だけ変える | `{combos}` |
| `combos/remove` | `{name}`。このコンボの会話は、今のモデルに移る。`default` か役が選んでいれば `combo_in_use` | `{combos}` |
| `combos/suggest` | なし | `{suggestions: [{name, targets}], checked, errors}`。複数のプロバイダーにある同じ名前のモデル。`checked` は比べたプロバイダー、`errors` は一覧を読めなかったプロバイダー。`combos/set` にそのまま渡せる |
| `models` | `{thread_id?}` | 会話（なければ `default`）のプロバイダーのモデル |
| `thread/settings` | `{thread_id, provider?, model?, effort?, summary?, mode?, refused?}`。変える項目が無ければ読むだけ。`null` で `default` に戻す。`refused` は断られたターンに答えるモデルの一覧 `[{provider, model, effort}]`（空なら使わない、`null` なら `roles.refused` に従う） | `{thread_id, provider, model, effort, summary, mode, refused, refused_default}` |
| `settings/get` | なし | `{default, roles, server}` |
| `settings/set` | `{default?, roles?, server?}`。各項目を 1 段だけ上書き、`null` で消す | `{default, roles, server}`。`providers` は `providers/*` で変える |
| `github/status` | なし | `{account, available, sign_in, passphrase_set, repository?, error?}`。`sign_in` は進行中のサインイン（表示するコードと URL、状態） |
| `github/login`・`github/logout` | なし | サインインは `{url, user_code}`。利用者が GitHub の画面でコードを入力する |
| `github/settings` | `{use?, confirm?}` | `{outcome}`。`same`・`sent`・`taken`・`conflict`（`sections` を示し、`use` で選ぶ）・`addresses`（この PC で使っていない接続先。`confirm` を返すと取り込む） |
| `github/passphrase` | `{passphrase}`。12 文字以上 | `{first}`。最初の設定なら `true` |
| `github/backup`・`github/restore` | なし | `{sent, unchanged, too_large}`・`{restored, extended, errors}` |
| `github/register` | `{name?, address?}` | `{machines}`。この PC を一覧に載せる。リモート接続はオンにならない |
| `github/machines` | なし | `{machines}`。登録した PC。`here` はこの PC、`password_set` はパスワードを保存済みか |
| `github/machines/password` | `{machine, password, endpoint?}`。つながることを確かめてから、この PC にだけ保存する。`endpoint` を書くと、住所が変わっていれば断る | `{machine, password_set}` |
| `pc/screen` | `{op, params}`。`op` は `app` か `screen`。サーバーがスマホで動いているときだけ使える | スマホの答え |

- 会話のプロバイダーやモデルを変えると、次のモデルへの要求から使う（ターンの途中でも）。プロバイダーだけ変えると、モデルはそのプロバイダーの既定になる。
- `mode` は、`turn/start` が `mode` を書かないときの承認モード。
- 使えない選択（キーが無い、止めたプロバイダー）は保存せずにエラーを返す。

### モデル一覧の取得

`models/list`（プロバイダーを指定）と `models`（会話のプロバイダー）で、接続先が提供するモデル一覧を取得できる。CLI では:

```bash
cargo run --release -p inocode-server -- models            # default のプロバイダー
cargo run --release -p inocode-server -- models logfare
```

応答の `result.models` に `id` / `display_name` / `owned_by` / `reasoning_levels` / `default_reasoning` が入る。エンドポイントは方式ごとに OpenAI 標準の `{base}/models`（Muse・GPT・Chat Completions）または Anthropic の `{base}/v1/models?limit=1000`（Messages）で、認証は chat と同一（Muse は `LLM|` キー、OAuth は保存済みトークン）。取得は常に実通信で行い、応答は 16 MiB で上限を切る。

### MCP サーバー

`~/.inocode/mcp.json`（スレッドの保存先 `inocode.db` と同じフォルダー）に書いた MCP サーバーの道具を、モデルが使える。形式は Claude Desktop などと同じ `mcpServers`:

```json
{
  "mcpServers": {
    "github": {"command": "github-mcp-server", "args": ["stdio"], "env": {"GITHUB_TOKEN": "..."}}
  }
}
```

- リモートのサーバーは Streamable HTTP でつなぐ。`command` の代わりに `url` と、必要なら `headers` を書く（OAuth は未対応なので、鍵はヘッダーで渡す）:

  ```json
  {"mcpServers": {"remote": {"url": "https://example.com/mcp", "headers": {"Authorization": "Bearer ..."}}}}
  ```

- 使うのは道具（tools）だけで、リソース・プロンプトなどは使わない。
- サーバーは最初に使うときに起動し、そのまま使い続ける。起動に 30 秒以上かかったり失敗したりしたサーバーは飛ばし、標準エラーに理由を出す。
- プロジェクトの `.inocode/mcp.json`（同じ形）のサーバーは、そのプロジェクトのスレッドでだけ使う（同じ名前なら `mcp.json` のものの代わり）。そのファイルの中身で初めて起動する前に承認を聞き、中身が変わればまた聞く。答えは `~/.inocode/mcp-trust.json` に残る。
- inocode-server を止めずに追加・変更できる。`mcp.json` を変えると全サーバーを、プラグインの `.mcp.json` やサーバーのスクリプト・実行ファイル（`command` と、引数のうちファイルを指すもの）が外から更新されると、そのサーバーだけを次に使うときに起動し直す。`npx`・`uvx` が取ってくる新しい版など手元のファイルが変わらない更新は、`/mcp restart` で全サーバーを起動し直す。
- `inocode-server import mcp [--project <フォルダー>]` で、Claude Code（`~/.claude.json`、`--project` ならそのフォルダーの `.mcp.json` とそのフォルダー用の分）・Codex（`~/.codex/config.toml`）・Claude Desktop のサーバーを一度写す。同じ名前で違う設定があれば、置き換えるか聞く。写せない項目（`${NAME}` の埋め込み、Codex の `bearer_token_env_var` など）はそう伝える。根拠：[docs/evidence/harness-import.md](docs/evidence/harness-import.md)。
- 道具の名前は `mcp__<サーバー名>__<道具名>`（英数字・`_`・`-` 以外は `_` にし、64 文字で切る）。
- 承認：MCP の道具の呼び出しは変更として扱う（`ask` では人の承認を待ち、`auto` では審査される）。
- Windows では `npx` などは `npx.cmd` と書く（拡張子を補わないため）。
- 設計と根拠：[docs/evidence/mcp-client.md](docs/evidence/mcp-client.md)。

### アカウントのコネクタと apps

Claude でサインインしていれば claude.ai のコネクタ、ChatGPT でサインインしていれば ChatGPT の apps の道具も使える。本人が公式側で入れたもの（ChatGPT が自分で付ける app は除く）は最初から使い、`mcp.json` の `connectors` で名前か id を指定して切れる:

```json
{"connectors": {"Slack": {"enabled": false}, "Pets": {"enabled": false}}}
```

- MCP の道具が合わせて 100 個以上あるときは最初から渡さず、モデルが `tool_search` で探す。見つかった道具は次の要求から渡す（Codex と同じやり方）。
- 設計と根拠：[docs/evidence/plugin-mechanism.md](docs/evidence/plugin-mechanism.md)。

### プラグインを探して入れる

モデルは `plugin_search` で Claude Code と Codex の公式カタログ（GitHub の `anthropics/claude-plugins-official` と `openai/plugins`）からプラグインを探し、`plugin_install` で入れる。入れる前に必ず本人の承認を待つ（`full` モードを除く）。

人は、GUI のサイドバーの「プラグイン」から、カテゴリーと検索で探し、中身を見て入れる。CUI では `/plugins browse`・`/plugins search`・`/plugins details`・`/plugins install`。画面に出たプラグインのアイコンは、プラグインに絵が無ければ提供元のサイトから取るので、そのサイトに IP アドレスが伝わる。根拠：[docs/evidence/plugin-store.md](docs/evidence/plugin-store.md)。

`inocode-server import history` で、Claude Code と Codex の会話を一覧から番号（`1,3,5-9` か `all`）で選んでスレッドにする（プロトコルでは `import/history/list` と `import/history`）。inocode に同じ働きの道具がある呼び出しはその道具の呼び出しに、ないものは文にする。取り込んだスレッドで初めてターンを始めると、失敗の教訓と人が言ったルールを抜き出すか聞く（抜き出したものは候補として残り、確かめるまで使われない。プロトコルでは `thread/extract`）。根拠：[docs/evidence/harness-import.md](docs/evidence/harness-import.md)。

`inocode-server import plugins` で、Claude Code と Codex で入れ済みのプラグインのフォルダーを、オンオフもそのまま写す（Codex アプリ内蔵の `openai-bundled`・`openai-primary-runtime` は写さない）。inocode に別の版があれば置き換えるか聞く。根拠：[docs/evidence/harness-import.md](docs/evidence/harness-import.md)。

- 入れ先は `~/.inocode/plugins/installed/<カタログ>/<名前>/`。
- 人とプロジェクトのスキルは `.inocode/skills`・`.claude/skills` に加えて、Codex の `~/.codex/skills`・`~/.agents/skills`・プロジェクトの `.agents/skills` からも読む（同じ名前なら先のもの）。
- 入れたプラグインのスキルは、名前と説明と場所を要求ごとにモデルに見せる。MCP サーバーは `plugin_<プラグイン>_<サーバー>` として次の要求から使える。
- コマンド、フック、エージェント定義、アカウント側のストアはまだ使わない。
- 設計と根拠：[docs/evidence/plugin-mechanism.md](docs/evidence/plugin-mechanism.md)。

### 行き詰まったときの同僚

`settings.json` の `roles.colleague` に同僚のモデルを書くと、同じ呼び出しを 3 回したときや、探す・編集・実行のどれかだけを 7 手続けたときに、そのモデルに次の一手を聞き、作業中のモデルに伝える（助言の後 5 手は聞かない）。1 ターンで 2 回助言の後もまだ行き詰まれば、人に質問として回す。着手中のローカル issue（道具 `issue`）が 2 ターン続けて未完了なら、次のターンの始めに同僚に聞き、2 回の助言の後も未完了が続けば人に回す。書かなければ同僚はいない:

```json
{"roles": {"colleague": {"provider": "claude-oauth", "model": "claude-haiku-4-5"}}}
```

- `provider` を省くと、作業中のモデルと同じプロバイダー。`provider` は `providers` の id。
- 前からの書き方 `{"colleague": {"model": …, "provider": …, "base_url": …}}` も、`roles.colleague` が無いときに読む。この `provider` は `providers` の id か、ログインの種類の名前（`claude-oauth` など）。
- 設計と根拠：[docs/evidence/colleague-review.md](docs/evidence/colleague-review.md)。

### 断られたターン

提供元の安全の判定で断られた答え（Claude の `stop_reason: refusal`、`content_filter`、`refusal`、`cyber_policy` などのエラー）は、保存するが以後の要求には送らない。断られたやり取りでスレッドが断られ続けることはない。`roles.refused` に代わりのモデルを優先順に書くと、断られたターンをそのモデルで答える。全部に断られたら、断られたとしてターンを終える:

```json
{"roles": {"refused": {"models": [{"provider": "deepseek", "model": "deepseek-v4-pro"}]}}}
```

- GUI では、設定の「役割ごとのモデル」で既定を、モデルピッカーの下の「フォールバック」でチャットごとに選べる。コマンドでは `/roles refused 〈モデル〉` が既定、`/refused 〈モデル〉`・`/refused none`・`/refused default` がその会話だけ。
- 代わりのモデルには、このターンより前の履歴を、最近の 10 回の答えより古い道具の出力を伏せて渡す（圧縮済みなら要約と最近の部分）。このターンの中はそのまま。
- 次のターンは元のモデルに戻る。断ったモデルには、断られたターン（発言、代わりのモデルの答え、道具の呼び出しと出力）を以後送らず、「別のモデルが扱った」という覚え書きと、編集の道具が変えたファイルの名前に置き換える。画面と保存には残り、ほかのモデルには全部送る。
- 置き換えたあとも元のモデルがまた断ると、そのスレッドは答えたモデルに切り替わる。`stay_after` に数を書くと、代わりに、断られたターンがその回数続いたときに切り替わる。
- `cyber_policy` などアカウントに数えられる止め方では、同じサインインのほかのモデルには聞かず、スレッドは 1 回で答えたモデルに切り替わる。
- 同じ提供元の判定を言い換えなどですり抜けることはしない。
- 文だけで断った答えは、自動では見分けない。最後の返事の下の「別のモデルで」か `/retry 〈モデル〉` で、その返事を外し、同じメッセージを選んだモデルにそのターンだけ答えさせる。`/retry` だけなら、同じモデルがもう一度答える。
- 設計と根拠：[docs/evidence/refusal-fallback.md](docs/evidence/refusal-fallback.md)。

### コンボ（複数のプロバイダーのモデルを 1 つとして選ぶ）

`combos` に書いたモデルの組は、プロバイダー `combo` のモデルとして選べる:

```json
{"combos": {"luna-main": {"strategy": "failover", "targets": [
  {"provider": "gpt-oauth", "model": "gpt-6-luna"},
  {"provider": "deepai", "model": "gpt-6-luna"}
]}}}
```

- `strategy` は、新しい会話のモデルの決め方。`failover`（上から順に）、`round-robin`（`weight` の割合で順番に）、`random`（`weight` の確率で）、`least-used`（直近 7 日の要求が少ない順）、`reset-window`（使用量のリセットが近い順）。
- 会話は最初のターンで決まったモデルを使い続ける。上限・認証・接続・サーバーの失敗で、まだ何も出力していなければ、次のモデルが続きを答え（`moved` の出来事）、会話はそこに留まる。安全の判定で断られたときと、要求そのものの誤りでは切り替えない。
- GUI では、設定の「コンボ」。モデルごとの有効・無効は「プロバイダー」の「モデル」。コマンドでは `/combos`、`/model combo/〈名前〉`、`/models disable 〈プロバイダー〉 〈モデル〉`。
- 設計と根拠：[docs/evidence/model-combos.md](docs/evidence/model-combos.md)。

### 画像とカメラ

- `read` で png・jpg・gif・webp を読むと、画像としてモデルに見せる（長辺 1,568 画素に縮める。`region` で一部を元の解像度で見る）。
- 道具 `camera` で、カメラや UVC の HDMI キャプチャの一覧、調整できる項目、写真、動画（ffmpeg が要る）を扱う。撮影は full モード以外では必ず人の承認を待つ。調整の値に `"auto"`・`"manual"` を書くと、自動・手動を切り替える（Windows。撮影と同じく未試行）。
- 設計と根拠：[docs/evidence/image-input.md](docs/evidence/image-input.md)。

### モデルの一覧の価格とベンチマーク

`models/catalog` で、接続先のモデルの一覧に、価格（models.dev）、ベンチマークの順位（LLMBenchmark、CC BY 4.0）、ここで測った速さ、請求の種類、GPT の fast・flex と Daybreak、DeepAI の Theos、Claude のプランを付けて返す。取得した写しは 12〜24 時間使う。

- 設計と根拠：[docs/evidence/model-catalog.md](docs/evidence/model-catalog.md)。

### 使用量のログ

モデルへの要求を 1 件ずつ記録する（ターン、探索役、同僚）。`stats/models` で、モデルごとの件数・トークン・キャッシュの割合・最初の文字までの時間・tok/s（中央値）を、時間帯ごとにも返す:

```json
{"id": 1, "method": "stats/models", "params": {"days": 30, "utc_offset_minutes": 540}}
```

- 設計と根拠：[docs/evidence/usage-log.md](docs/evidence/usage-log.md)。

### 作業の見積もり

ターンと目標を作業として記録し（頼んだ文、種類、モデル、トークン、時間、道具の内訳、変えた行とファイル、結果）、似た過去の作業から、これからの作業のトークンと分の幅を出す。`/estimate 〈作業〉` か:

```json
{"id": 1, "method": "estimate", "params": {"thread_id": 3, "text": "README を英語に翻訳する"}}
```

ターンの間は、始めとモデルへの要求のたびに `estimate` の出来事で残りの幅を送る（過去の作業が無ければ送らない）。`/goal status` にも目標の残りの幅を出す。

- 設計と根拠：[docs/evidence/effort-estimates.md](docs/evidence/effort-estimates.md)。

### 社員（任せる・レビューを頼む）

モデルに役割を付けた「社員」を `settings.json` の `members` に登録し、呼んでよい社員とモデルを `allow`（既定と、プロジェクトのフォルダごと。リポジトリの `.inocode/models.json` は承認した中身だけ）に書く。一覧に社員がいると、モデルは `delegate`（社員が同じ道具で別の会話として仕事をし、報告・編集したファイル・トークンを返す。1 段まで、予算付き）と `review`（別の会社の社員が読んで指摘を返す）を使える。`/members`（別名 `/profiles`）、`/allow` か:

```json
{"id": 1, "method": "members/add", "params": {"name": "glm-reviewer", "provider": "zai", "model": "glm-5.3", "role": "常に他社のコードを疑うレビュー役"}}
{"id": 2, "method": "allow/set", "params": {"default": ["glm-reviewer", "claude/claude-haiku-5-5"]}}
```

- 設計と根拠：[docs/evidence/company.md](docs/evidence/company.md)。

`/debate 〈問い〉` か、モデルが道具 `debate` を使うと、モデルと社員が設計を交互に直し合う。相手は `/debate with 〈社員の名前〉 〈問い〉` で指定でき、指定しなければ別の会社の社員を選ぶ。各発言の最後の行の `VERDICT: AGREE`（相手の設計をそのまま受け入れる）で止まり、合意しなければ最初の案の後 8 回で止まって、最後の設計と残った指摘を返す。

- 設計と根拠：[docs/evidence/debate.md](docs/evidence/debate.md)。

### 返答の言語

モデルは、OS の表示言語で返答する。話しかけた文から言語を推定はしない。会話の中で別の言語を頼むと、最後に頼んだ言語に変わる。OS と違う言語を既定にするには、`~/.inocode/settings.json`（`inocode.db` と同じフォルダー）に書く:

```json
{"language": "Japanese"}
```

- OS の表示言語は、Windows では表示言語の設定の 1 番目、それ以外では `LC_ALL`・`LC_MESSAGES`・`LANG` の順で最初に値のあるもの（`C`・`POSIX` は言語なしとみなす）。どちらからも決まらなければ、言語の指示を入れない。
- 設定は毎ターンの始めに読む。
- 設計と根拠：[docs/evidence/reply-language.md](docs/evidence/reply-language.md)。

### 画面の言語

GUI の画面は、日本語・英語・簡体字中国語・繁体字中国語・韓国語・ベトナム語・タイ語・インドネシア語で出せる（設定 › 言語、既定はシステムの言語）。ほかの言語は、同じ画面で言語の名前を入れ、自分のモデルを選んで訳を作れる（`~/.inocode/locales/<code>.po`）。作った訳は「プルリクエストを作成」で、このリポジトリへ提案できる（GitHub CLI `gh` にログインしていること）。CUI では:

```bash
cargo run --release -p inocode-server -- locale Deutsch gui/locales/template.pot de.po --model claude-oauth/claude-haiku-5-5
cargo run --release -p inocode-server -- locale-pr de.po
```

設計と根拠：[docs/evidence/gui-languages.md](docs/evidence/gui-languages.md)。

### バージョン、バックアップ、ログ

```bash
cargo run --release -p inocode-server -- version              # 現在のバージョンと、GitHub にアップデートがあるか
cargo run --release -p inocode-server -- backup copy.db       # スレッドのデータベースをバックアップする
```

- データベースを新しい形式へ移行する前に、同じフォルダーへ `inocode.db.v<バージョン>.backup` としてバックアップする。
- GUI が起動したサーバーの出力は `~/.inocode/logs/server.log` に残る（5 MB を超えると `server.log.1` へ移す）。
- GUI は起動時にアップデートを確認し、あればステータス行に表示する（設定 › このアプリについて）。自動では更新しない。
- 根拠：[docs/evidence/release-readiness.md](docs/evidence/release-readiness.md)。

### 開発環境

ソースからビルドした版（`target` の中の実行ファイル）は、`~/.inocode` ではなくリポジトリの `.inocode-dev` を使う。データベース、設定、サインイン、ポートがインストールした版と別になり、両方を同時に動かせる。ウィンドウのタイトルは「InoCode（開発環境）」になる。

- サインインと API キーの保存は、開発環境で別に行う。
- 別の場所を使うときは、環境変数 `INOCODE_HOME` にフォルダーを指定する。
- 設計と限界：[docs/evidence/dev-environment.md](docs/evidence/dev-environment.md)。

### Windows のインストーラー

`v*` のタグを push すると、GitHub Actions（`.github/workflows/release.yml`）が MSI を作り、インストール・上書き・アンインストールを確かめてから、そのリリースに置く。タグなしで手動で動かすと、リリースはせずに MSI だけを作る（実行結果の Artifacts から取れる）。コード署名の証明書はまだ無いので、MSI は署名されていない（Windows が警告を出す）。リポジトリに `WINDOWS_CERT_PFX`（.pfx を base64 にしたもの）と `WINDOWS_CERT_PASSWORD` の secrets を置くと、署名して作る。

### ほかの機械の inocode を操作する

操作される側の GUI の 設定 › リモート接続 で受け口を有効にし、パスワードを決めて、サーバーを再起動する。通信は暗号化しないので、Tailscale などの中で使う。

- GUI：ステータス行の接続の表示（狭い画面では一覧の上）から接続先を追加し、切り替える。
- CUI：パスワードは環境変数 `INOCODE_REMOTE_PASSWORD`、無ければ端末で入力する。

```bash
cargo run --release -p inocode-server -- run --host 100.64.0.1:8788 "テストを実行して"
```

根拠：[docs/evidence/remote-client.md](docs/evidence/remote-client.md)、[docs/evidence/remote-access.md](docs/evidence/remote-access.md)。

### Android のアプリ

同じ画面のアプリ。接続先「このスマホ」では、スマホの中のサーバーがモデルを直接呼び、スマホの中のファイルとコマンドを使う。PC の inocode のリモート操作もできる。Windows の PowerShell で作る：

```powershell
rustup target add aarch64-linux-android
$env:ANDROID_HOME = "<Android SDK>"   # build-tools・platforms\android-35・ndk があること
$env:JAVA_HOME = "<JDK>"              # Android Studio の jbr でもよい
gui\android\build.ps1                 # target\android\inocode-arm64-v8a.apk（エミュレーターは -Abi x86_64）
```

- `-Keystore <ファイル>` と環境変数 `INOCODE_KEYSTORE_PASSWORD` で、自分のキーで署名する。指定しなければ、この PC のデバッグ用のキーを使う。違うキーで署名した APK では上書きのアップデートができない。
- GitHub のリリースには置いていない。署名用のキーがまだ無いため。
- スマホにはサンドボックスが無いので、コマンドは「フルアクセス」でも実行の前に確認する。
- 設定 › このスマホ で、すべてのファイルへのアクセスと、ほかのアプリの操作を許可できる。アプリの操作は、アプリごとに最初に確認する。
- 根拠：[docs/evidence/phone-standalone.md](docs/evidence/phone-standalone.md)、[docs/evidence/mobile-client.md](docs/evidence/mobile-client.md)。

## ビルドとテスト

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --release -- -D warnings
cargo build --workspace --release
cargo nextest run --workspace --release
```

GUI の画面のテスト（本物のウィンドウを画面なしで作る）は、Slint のデバッグ情報を入れてビルドしたときだけ動く:

```bash
SLINT_EMIT_DEBUG_INFO=1 cargo test -p inocode-desktop -- --ignored ui_tests
```

- テストは [cargo-nextest](https://nexte.st/) で 1 件ずつ別のプロセスで動かす。server の統合テストは 1 つの実行ファイル（`server/tests/integration.rs`）にまとめてあり、ファイルが違う試験もホームフォルダーやプロセスに 1 回だけの設定を共有するため、`cargo test` で一度に動かすと互いに影響しうる。
- 統合テストは実際の TCP 接続とループバックの模擬 HTTP API を使う。実 API は叩かない。
- 実 API の確認は `server/tests/live_*.rs` と core の一部のテスト（既定で `ignored`）。

### 実 API のテスト（テスト専用の環境変数）

実 API のテストだけは、接続先をテスト専用の環境変数で選ぶ。製品はこれを読まない。テストの補助（`server/tests/support/mod.rs` の `live_core`・`live_llm`、`core/src/llm.rs` の `live_test_llm`）が、一時フォルダーに `settings.json` を書き、キーはそのフォルダーの認証情報の保管場所に入れる（利用者の `~/.inocode` には書かない）。

| 変数 | 既定 | 用途 |
| --- | --- | --- |
| `INOCODE_TEST_PROVIDER` | `openai`（Messages のテストは `anthropic`） | プロバイダーの種類（`kind` と同じ名前） |
| `INOCODE_TEST_BASE_URL` | 種類の既定 | エンドポイント |
| `INOCODE_TEST_MODEL` | 種類の既定 | モデル |
| `INOCODE_TEST_REASONING` | モデルの既定 | 思考の深さ |
| `INOCODE_TEST_API_KEY` | なし（`openai`・`anthropic`・`responses` では必須） | API キー。ログインの種類は、この機械でログイン済みの認証情報を使う |

```bash
INOCODE_TEST_API_KEY=... cargo test --release -p inocode-server --test integration -- live_api:: --ignored --nocapture
INOCODE_TEST_PROVIDER=claude-oauth INOCODE_TEST_MODEL=claude-haiku-5-5 cargo test --release -p inocode-server --test integration live_api::logfare_generates_and_streams_text_over_tcp -- --ignored --exact --nocapture
```

- `live_tool_search` だけは、利用者の `~/.inocode/settings.json` の `default` で動く（アカウントのコネクタを使うため）。
- `.github/workflows/protocol-test.yml` は手動実行のみ。Ubuntu / Windows / macOS で fmt・clippy・build・test を回し、`LOGFARE_API_KEY` のシークレットがある場合は `INOCODE_TEST_API_KEY` として渡して実 API の生成とストリーミングも 3 OS で確認する。キー未設定のときは実 API ジョブが失敗する（未実施を成功扱いにしない）。キーはログに出力しない。

## 記録

実装した機能・設計判断ごとの根拠（研究・仕様・参照実装・実測・承認）は `docs/evidence/` にある。一覧は [docs/evidence/README.md](docs/evidence/README.md) の「記録の一覧」。

## 現状の範囲

エンジン（`inocode-server` と `core`）は、画面から使うのに必要な部分がそろっている。画面は TCP か WebSocket でつなぎ、要求を送って出来事を受け取る。

実装済み:

- **接続:** フレームプロトコル、合言葉の認証、パスワード必須で回数制限付きのリモート操作（WebSocket）、複数のクライアント、別の接続からのスレッドの購読
- **モデル:** OpenAI 互換・Anthropic Messages・Responses の接続、Claude OAuth・GPT OAuth・Muse Code・DeepAI Code のログイン、アカウントのプール、モデル一覧と価格、使用量
- **ターン:** サーバー側のエージェントループ、ファイル・シェル・検索・Web 取得などの道具、承認の 4 つのモード、サンドボックス、プランモード、圧縮、中断と方向の修正、質問への答え（`turn/answer`）
- **スレッド:** 保存・題名・分岐・巻き戻し（ファイルも戻す）・差分・検索・書き出し・グループ、ターンの間に並べる文の列、裏で動くコマンド
- **広げる仕組み:** MCP（stdio と Streamable HTTP）、コネクタとプラグイン、スキル・スラッシュコマンド・担当者（`.inocode/` と `.claude/`。スキルは Codex の `~/.codex/skills`・`.agents/skills` も）、ほかのハーネスの MCP とプラグインの取り込み（`import mcp`・`import plugins`）、フック、会社の社員への委任とレビュー、goal
- **そのほか:** 規則とローカル issue、記憶、画像・PDF・音声、翻訳、非対話の `run`

未実装:

- 対話式の製品用 CLI（今あるのは `run`・`login`・`key`・`models`・`usage`）
- 編集の後の LSP の診断、ファイルの種類を返す道具（どちらも研究の裏付けが無く、承認待ち）
- モデルの自動の割り振り

機能ごとの設計と根拠の状態は [docs/evidence/README.md](docs/evidence/README.md) の一覧にある。

## ライセンス

[LICENSE](LICENSE) にある「inocode License（GNU AGPL-3.0 に Anthropic の除外を足したもの）1.0」。AGPL-3.0 の本文は変えずに載せ、その前に追加の条項を置いている。

- Anthropic, PBC、その支配下・支配元の会社、それらの現役の役員・社員・契約者（個人としての利用も含む）と、その代わりに動く人には、使う権利を与えない。
- それ以外の人は AGPL-3.0 のすべての権利を持つ。Claude・Claude Code・Claude API を含む、どの AI でもこのソフトと一緒に使ってよく、開発に使ってもよい。
- 除外があるので、ライセンス全体は AGPL-3.0 そのものではなく、OSI の定めるオープンソースにも当たらない（ソースを公開したソフト）。法的にどこまで効くかは確かめていない。

使っている部品の表記は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。画面の部品 Slint は、Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0 で使っている（GPL-3.0 は追加の条項と両立しないため）。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
