# inocode のプラグイン（本体側の実装）

- **対象と範囲：** `docs/plugin-spec.md` の仕様のうち、サーバー（`core`・`server`）側で作る部分。GUI の部分は含まない。
- **関連ソース：**
  - `core/src/plugins.rs`：説明書の読み込みと確かめ、中身の事前表示、導入、削除、一覧。
  - `core/src/plugin_host.rs`：承認の記録、道具の写し、設定と秘密の値、OS ごとのアーカイブ、命令・キー・メニュー・画面・常駐の処理。
  - `core/src/mcp/mod.rs`・`core/src/mcp/connection.rs`：使うときだけの起動、再起動、環境変数、道具の承認の確かめ、モデルに見せない道具。
  - `core/src/hooks.rs`：プラグインの割り込み。
  - `core/src/lib.rs`・`server/src/lib.rs`・`core/src/commands.rs`：要求とスラッシュコマンド。
- **根拠の状態：** UNSUPPORTED_APPROVED。仕様の各候補の根拠と承認は `docs/plugin-spec.md`（効果を測った研究はどの候補にもない）。
- **ユーザーの承認：**
  - 2026-12-01「バックエンドは作成許可。フロントエンドはUI UXモックで詰めてからじゃないとだめだ」。GUI は画面案（claude.ai の artifact `EWoahxzovTDFCjZE9R9phH`）を詰めるまで作らない。
  - 2026-12-01「バックエンドすべて完成させろ」。
  - 2026-12-01、作業場所の信頼をどう決めるかの問いに「新しくフォルダの信頼を作る」。カタログの別のリポジトリを作るかの問いに「作る（mouseos/inocode-plugins）」。

## 作ったもの

| 仕様 | 中身 |
|---|---|
| 候補 6、Q12、7 節 | `.inocode-plugin/plugin.json` があればそれだけを読む。`apiVersion` が 1 でない、名前が ASCII の英数字・`-`・`_`・`.` 以外を含む、`engines.inocode` に今の版が入らない、MCP の設定に `${settings.<KEY>}` がある、秘密の設定に値が書いてある、のどれかなら断る |
| 候補 1 | `${PLUGIN_ROOT}`・`${PLUGIN_DATA}`（`plugins/data/<カタログ>/<名前>`、更新でも消さない）・`${PLUGIN_BIN}`（アーカイブを開いた `bin`） |
| 候補 17 | カタログの外（`url`・`github`・`git-subdir`）から取る inocode のプラグインは、40 桁のコミット SHA で固定していなければ断る |
| Q4 | `binaries` の `<OS>-<CPU>`（例 `windows-x86_64`）のアーカイブを取り、SHA-256 が合わなければ断る。https のみ（同じ PC の http は試験用に許す）、4 GiB まで。開くのはシステムの `tar` |
| 6.1、候補 5 | 中身の事前表示に、版、強い権限（`browser`・`provider`・`background`・割り込み）、宣言だけで強制できない権限、画面・命令・キー・常駐の処理、取るアーカイブ、スキルの中の実行できるファイル、入っている版から変わった欄を出す |
| Q10 | 画面からの導入（`plugins/install`）は、inocode のプラグインなら `plugins/preview` で見せたものだけを入れる。モデルの `plugin_install` は今までどおり（承認の前に見せる） |
| 候補 18 | 導入のときに `consent.json`（プラグイン、SHA、説明書の SHA-256、権限、時刻）を書く。サーバーが承認のあと初めて出した道具の一覧（名前・説明・引数の形の SHA-256）を記録し、違う一覧を出したら道具を使わせず、`plugins/approve` を待つ。更新しても前の道具の記録を残す |
| 候補 7、Q5 | `activation.on` に `startup` がなく、前の道具の一覧があれば、起動せずにその一覧を見せ、道具が初めて呼ばれたときに起動する |
| Q18 | inocode のプラグインのサーバーは、落ちたら 1 秒・2 秒・4 秒あけて 3 回まで起動し直す。それを超えたら `mcp/restart` まで起動しない（ほかのサーバーは今までどおり 1 回） |
| 候補 8 | inocode のプラグインのプロセス（MCP サーバーと割り込みの命令）には、`HOME`・`PATH`・`TMPDIR`・`LANG`・`LC_ALL`（Windows は `USERPROFILE`・`PATH`・`PATHEXT`・`TEMP`・`TMP`・`SystemRoot`・`SystemDrive`・`windir`・`ComSpec`・`APPDATA`・`LOCALAPPDATA`）と、設定と、説明書の `env` だけを渡す |
| 候補 12、Q11 | 設定は型を確かめて `plugins/settings.json` に、秘密は OS の資格情報の保管場所（既定の場所でないときは inocode の暗号化したファイル）に置き、`INOCODE_PLUGIN_OPTION_<KEY>` で渡す。削除のとき `data`・`secrets` で消すものを選ぶ（既定はどちらも残す） |
| 候補 13、Q14、Q17 | 説明書の `hooks` のうち、`permissions.hooks.events` にある場面だけを動かす。種類は `command`（プラグインのフォルダで動く）と `mcp_tool`（そのプラグインの道具を呼ぶ）。止める（block・deny・ask・`continue: false`）と知らせる（`systemMessage`・`additionalContext`）だけを使い、`allow` と入力の書き換えは捨てる。時間は 10 秒まで |
| 候補 2 | MCP Apps の `_meta.ui.visibility` に `"model"` のない道具は、モデルに見せない |
| 候補 11、9 | `plugins/list` の `inocode` に、権限で許された画面、`<プラグイン>.<id>` に直した命令・キー・メニュー、常駐の処理、権限、強制できるもの、作業場所の信頼の宣言を出す。`plugins/command/run` は、画面なら開く画面の名前を、道具なら人の操作として呼んだ結果を、プロンプトなら入力欄に入れる文を返す |
| 候補 16 | 新しく「フォルダの信頼」を作った。`~/.inocode/folders-trusted.json` に信頼したフォルダを持ち、そのフォルダの中も信頼する。フォルダの無いスレッドは信頼する（VS Code の空のウィンドウと同じ）。信頼していないフォルダでは、`workspaceTrust.untrusted` が `"full"` のプラグインはすべて、`"limited"` は `limitedTools` の道具だけ、宣言が無いか `"none"` なら何も使わない。道具はモデルに見せず、`tool_search` でも出さず、呼ばれても断る。割り込みは `"full"` のときだけ動かす |
| 候補 17（カタログ） | 公開のリポジトリ `https://github.com/mouseos/inocode-plugins`（`.claude-plugin/marketplace.json`、まだ空）を作り、公式のカタログの一覧に足した |
| 常駐の処理 | `permissions.background` が `true` のプラグインの `background` だけを、`plugins/background/start` で道具を呼んで動かし、`stop` で止める。`list` で動いているものと終わったものを出す |

### 要求（どれも流し続けない普通の要求）

- `plugins/preview {plugin}` → `{plugin, text}`：取って見せる。見せた中身はそのまま `plugins/install` で入る。
- `plugins/install {plugin}`：上の Q10。
- `plugins/remove {plugin, data?, secrets?}` → `{removed, data, secrets}`。
- `plugins/approve {plugin}`：変わった道具を承認し直す。
- `plugins/settings/get {plugin}` → `{plugin, settings: [{key, type, title, description, sensitive, default?, value? | set?}]}`。
- `plugins/settings/set {plugin, key, value}`（`null` で消す）：そのプラグインのサーバーは次の要求で新しい設定で起動し直す。
- `plugins/command/run {plugin, command}` → `{view}`・`{text}`・`{input}` のどれか。
- `plugins/background/list`・`plugins/background/start {plugin, id}`・`plugins/background/stop {plugin, id}`。
- `folders/trust {folder, trusted?}`（`trusted` の既定は `true`）→ `{folder, trusted}`。MCP の記憶を捨て、次の要求から反映する。`folders/trusted {folder}` → `{folder, trusted}`。
- `plugins/list` の各プラグインに `inocode`（上の候補 11・9）と `kept`（`{data, settings, secrets}`：削除のときに聞くためのもの）を足した。
- スラッシュコマンド `/plugins preview <名前@カタログ>` を足した。`/plugins remove` はデータと秘密の値を残す。

### 作業者が決めた細部（仕様に値が無かったもの）

- 再起動の間：1 秒・2 秒・4 秒。
- 渡す環境変数の一覧（上の表）。
- `PLUGIN_BIN` の場所（`bin`）、アーカイブの上限（4 GiB）、http を同じ PC だけ許すこと。
- 道具の記録を、承認のあと初めての起動で取ること（導入の時点ではサーバーを起動しないため）。
- 依存に `semver` を足した（Cargo.lock には前から入っていた）。
- フォルダの信頼で、親のフォルダの信頼を中にも効かせること、フォルダの無いスレッドを信頼すること（どちらも VS Code に合わせた）、要求の名前。

## テスト

- `plugins::tests`：`inocode_manifests_are_checked`、`the_inocode_manifest_is_read_alone_and_names_the_data_folder`、`an_inocode_plugin_is_shown_pinned_and_installed_with_its_programs`（見せずに入れると断る、固定していない遠くのものを断る、SHA-256 の合わないアーカイブを断る、事前表示の中身、アーカイブを開く、`consent.json`、`${PLUGIN_BIN}`、削除でデータを消す）。
- `plugin_host::tests`：`a_trusted_folder_trusts_the_folders_in_it`、`changed_tools_wait_for_the_person`、`settings_are_typed_and_reach_the_environment`、`commands_run_only_what_is_declared`。
- `mcp::tests::an_inocode_plugin_starts_when_used_with_its_settings_and_approved_tools`：設定が環境変数で届き、ほかの環境変数は届かない。次は起動前に前の一覧を見せる。変わった道具は承認し直すまで断る。
- `hooks::tests::a_plugins_hooks_can_only_stop_or_tell`：許されていない場面の割り込みは使わない。`allow` と入力の書き換えは捨て、知らせと `deny` は通す。時間は 10 秒まで。
- 秘密の値の保管は、OS の保管場所を使うため自動のテストでは試していない（未確認）。

## 作っていないもの

- **仕様で未決のもの：** モデル提供元を足す取り決めの形（候補 14）、`frames` の受け渡しの細部（5 節）、秘密を求める頼みへの注意の形（候補 4）、ページの文章の印の形とブラウザーの承認制の細部。
- **画面を開いたときの起動（`view:<id>`・`command:<id>`）：** 道具の呼び出しで起動する。画面を開いて起動するのは、`frames` の受け渡しと GUI ができてから。
- **カタログの中身：** CEF のブラウザーなどのプラグインはまだ無い（GUI と `frames` の受け渡しのあと）。
