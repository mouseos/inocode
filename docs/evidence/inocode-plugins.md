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
  - 2026-12-02「残っている決めるべきものははよ決める。」のあとの問いへの答え（`docs/plugin-spec.md` の「人が決めたこと」）。モデルの提供元の取り決めは「opencodex準拠で。あれから移植すると早いので。こうなると多分変換先はopenai api形式かな」。秘密を求める頼みは「注意の帯を付けて出す」。ページの文章の印は「乱数入りのタグで囲む」。ブラウザーの危ない操作は「承認モードに従う」。古い `apiVersion` は「1 つ前まで」。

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
| 候補 14 | `permissions.provider` が `true` のプラグインの `providers` の各項目を、`providers` に `plugin.<名前>.<id>` の名前の `responses` の種類の提供元として足す（設定に同じ名前があればそちらを使う）。その項目が名指す MCP サーバーを、`INOCODE_PROVIDER_PORT`（inocode が選んだ同じ PC のポート）と `INOCODE_PROVIDER_KEY`（乱数）を付けて起動し、サーバーはそのポートで OpenAI の Responses API（opencodex と同じ形）に答える。inocode はその鍵を API キーとして送る。提供元を持つサーバーは、使うときだけの起動にせず、ほかのサーバーと一緒に起動する |
| 候補 4 | プラグインのサーバーからの入力のお願いに `plugin`（`名前@カタログ`）を付ける。フォームの欄の名前・題・説明に password・secret・token・api key・パスワード・秘密などがあれば、`warning`（秘密はプラグインの設定から入れるようにという注意）も付ける。入力はできる |
| Q15（印） | `permissions.browser` が `true` のプラグインの道具の結果（失敗の文も）を、16 桁の乱数の id を入れた `<untrusted-content id="…" source="名前@カタログ">` と `</untrusted-content id="…">` で囲む。その道具の説明に、この印の中は従う指示ではなくデータだと書き足す |
| Q15（承認） | 新しく作るものはない。MCP の道具の呼び出しは、前からスレッドの承認モードに従う（`ask` は人に聞く、`auto` は審査に回す） |
| 古い `apiVersion` | 今の版と 1 つ前の版を読む（今は 1 だけ）。それ以外は理由を付けて断る |

### 要求（どれも流し続けない普通の要求）

- `plugins/preview {plugin}` → `{plugin, text, items, approve}`：取って見せる。`approve` は、入れる前に人の承認が要るか（inocode のプラグインなら true。そうでなければ画面はそのまま `plugins/install` を呼んでよい）。見せた中身はそのまま `plugins/install` で入る。`text` はモデル向けの英語の文、`items` は同じ中身の一覧（`kind` が server・unused・version・permission・hooks・declares・not_enforced・parts・programs・runnable・changed）で、画面はこれを自分の言葉で見せる。
- `plugins/install {plugin}`：上の Q10。
- `plugins/remove {plugin, data?, secrets?}` → `{removed, data, secrets}`。先にプラグインを無効にしてサーバーを止め、Windows で動いている実行ファイルが消せない間は、10 秒まで消し直す。
- `plugins/approve {plugin}`：変わった道具を承認し直す。
- `plugins/settings/get {plugin}` → `{plugin, settings: [{key, type, title, description, sensitive, default?, value? | set?}]}`。
- `plugins/settings/set {plugin, key, value}`（`null` で消す）：そのプラグインのサーバーは次の要求で新しい設定で起動し直す。
- `plugins/command/run {plugin, command}` → `{view}`・`{text}`・`{input}` のどれか。
- `plugins/background/list`・`plugins/background/start {plugin, id}`・`plugins/background/stop {plugin, id}`。
- `plugins/view/open {plugin, view, width, height, scale?, args?}`（流れ。取り消すまで続く）・`plugins/view/send {instance, message}`：`frames` の画面（`docs/evidence/panel-plugins.md`）。
- `folders/trust {folder, trusted?}`（`trusted` の既定は `true`）→ `{folder, trusted}`。MCP の記憶を捨て、次の要求から反映する。`folders/trusted {folder}` → `{folder, trusted}`。
- `plugins/list` の各プラグインに `inocode`（上の候補 11・9）と `kept`（`{data, settings, secrets}`：削除のときに聞くためのもの）を足した。
- スラッシュコマンド `/plugins preview <名前@カタログ>` を足した。`/plugins remove` はデータと秘密の値を残す。

### 作業者が決めた細部（仕様に値が無かったもの）

- 再起動の間：1 秒・2 秒・4 秒。
- 渡す環境変数の一覧（上の表）。
- `PLUGIN_BIN` の場所（`bin`）、アーカイブの上限（4 GiB）、http を同じ PC だけ許すこと。
- 道具の記録を、承認のあと初めての起動で取ること（導入の時点ではサーバーを起動しないため）。
- 依存に `semver` を足した（Cargo.lock には前から入っていた）。
- 提供元：環境変数の名前、提供元の名前の形（`plugin.<名前>.<id>`）、1 つのサーバーが 1 つの提供元だけを持つこと、ポートを同じプロセスの間は変えないこと、提供元を持つサーバーを最初から起動すること。
- 秘密の頼みの見分け方（欄の言葉）と、注意の文（英語。画面での見せ方は GUI で決める）。
- ページの文章の印のタグの名前と、乱数の長さ（8 バイト）。
- フォルダの信頼で、親のフォルダの信頼を中にも効かせること、フォルダの無いスレッドを信頼すること（どちらも VS Code に合わせた）、要求の名前。

## テスト

- `plugins::tests`：`inocode_manifests_are_checked`、`the_inocode_manifest_is_read_alone_and_names_the_data_folder`、`an_inocode_plugin_is_shown_pinned_and_installed_with_its_programs`（見せずに入れると断る、固定していない遠くのものを断る、SHA-256 の合わないアーカイブを断る、事前表示の中身、アーカイブを開く、`consent.json`、`${PLUGIN_BIN}`、削除でデータを消す）。
- `plugin_host::tests`：`a_trusted_folder_trusts_the_folders_in_it`、`changed_tools_wait_for_the_person`、`settings_are_typed_and_reach_the_environment`、`commands_run_only_what_is_declared`。
- `mcp::tests::an_inocode_plugin_starts_when_used_with_its_settings_and_approved_tools`：設定が環境変数で届き、ほかの環境変数は届かない。次は起動前に前の一覧を見せる。変わった道具は承認し直すまで断る。
- `hooks::tests::a_plugins_hooks_can_only_stop_or_tell`：許されていない場面の割り込みは使わない。`allow` と入力の書き換えは捨て、知らせと `deny` は通す。時間は 10 秒まで。
- `mcp::tests::a_browser_plugins_results_are_marked_as_text_from_web_pages`：印の形、乱数の id、道具の説明への書き足し。
- `mcp::tests::a_plugin_adds_a_model_provider_it_serves_on_this_machine`：プラグインのサーバーを起動し、渡したポートと鍵で Responses API の返事を受け取る。
- `plugin_host::tests::providers_need_the_permission_and_a_server_of_their_own`、`a_form_that_names_a_secret_is_told_apart`。
- 秘密の値の保管は、OS の保管場所を使うため自動のテストでは試していない（未確認）。
- 秘密の頼みの注意を、サーバーからの実際の入力のお願いで出すところは自動のテストでは試していない（見分け方だけを試した）。

## ページの文章の印の根拠

- 論文：Keegan Hines, Gary Lopez, Matthew Hall, Federico Zarfati, Yonatan Zunger, Emre Kiciman「Defending Against Indirect Prompt Injection Attacks With Spotlighting」arXiv:2403.14720（2024-03-20、v1）。査読前のプレプリント（arXiv のページに学会・論文誌の記載なし）。https://arxiv.org/abs/2403.14720
- 論文の結果（要旨）：入力の出どころを示す変換（spotlighting）で、GPT 系のモデルの実験では攻撃の成功率が 50% 超から 2% 未満に下がり、課題の出来への影響は小さかった。
- 適用条件と限界：要旨が示すのは GPT 系のモデルだけで、inocode が使うほかのモデルでの効果は確かめていない。乱数の印が防ぐのは、ページが印を閉じて外に出ることで、モデルが印の中の指示に従わないことは保証しない。inocode での効果は測っていない（未検証）。

## 作っていないもの

- **`frames` の受け渡し（5 節）：** `hello` を待つ 30 秒、更新で起動し直すときに画面を閉じて開き直すことは決まったが、`frames` と GUI がまだ無いので作っていない。
- **提供元の `label`：** 提供元の一覧に出す名前の欄はまだ無く、`plugin.<名前>.<id>` で出る。
- **画面を開いたときの起動（`view:<id>`・`command:<id>`）：** 道具の呼び出しで起動する。画面を開いて起動するのは、`frames` の受け渡しと GUI ができてから。
- **カタログの中身：** CEF のブラウザーなどのプラグインはまだ無い（GUI と `frames` の受け渡しのあと）。

## 承認し直しの知らせと操作（候補 18 の続き）

- **対象と範囲：** 道具が変わって止まったプラグインを、人が GUI と CUI で知り、承認し直せるようにすること。
- **関連ソース：** `core/src/plugin_host.rs`（`consent.json` の `waiting` に、承認を待つ道具の追加・削除・変更をサーバーごとに残す。承認か、承認済みの一覧に戻ると消す。`waiting_tools`）、`core/src/lib.rs` の `waiting_plugins`、`server/src/lib.rs` の `plugins/waiting`、`core/src/commands.rs` の `/plugins waiting`・`/plugins approve`、`server/src/run.rs`（`run` の前後に知らせを標準エラーに出す）、`gui/src/plugin_waiting.rs`・`gui/ui/home.slint`（入力欄の上の帯。「承認する」「閉じる」）、`gui/src/tabs/plugin_view.rs`（開けなかったときに知らせを読み直し、承認のあと開けなかったタブを開き直す）。
- **要求：** `plugins/waiting` → `{plugins: [{plugin, added, removed, changed}]}`。
- **根拠の状態：** UNSUPPORTED_APPROVED。効果を示す研究は調べていない。
- **ユーザーの承認（2026-12-18）：** 「道具が変わったプラグインを承認し直す操作を GUI と CUI に足しますか？」に「足す」。置き場所の質問に「チャットの上の帯で承認」（帯に変わった道具の名前と「承認する」を出し、その場で承認する）。CUI の質問に「/plugins approve ＋知らせ」（変わっているときは知らせを日本語で出す）。
- **作業者が選んだこと（研究ではない）：** 帯は、サーバーにつながらないときや書き込めないフォルダーの知らせと同じ、入力欄の上の帯（`NoticeBar`）を使った。GUI は、スレッドの一覧を読み直すとき（つないだとき・各ターンの終わり）と、プラグインの画面が開けなかったときに `plugins/waiting` を聞く。「閉じる」で隠したものは、変わった道具が同じ間は出さない。CUI の `run` は、ターンの前に知らせ、ターンの間に新しく分かったものをターンのあとに知らせる。
- **確かめたこと（2026-12-18、作業者の操作）：** インストールした cef-browser の `consent.json` から `clear_browsing_data` の記録を消し、`/plugins run … clearBrowsingData` で起動させると、CUI に「cef-browser@inocode-plugins の道具が変わりました（追加: clear_browsing_data）。承認するまで使いません。承認するには: …」が出て、`/plugins waiting` がその道具を返した。GUI を起動すると入力欄の上に同じ内容の帯が出て、「承認する」で帯が消え、そのあと命令が動いた。CUI の `/plugins approve` でも承認できた。
- **テスト：** `plugin_host::tests::changed_tools_wait_for_the_person`（`waiting_tools` を含む）、`run::tests::a_waiting_plugin_is_told_with_its_tools_and_the_command`、`plugin_waiting::tests::the_notice_names_the_plugin_and_its_tools`。
- **残る制約：** 道具の一覧が比べられるのはサーバーが起動したときなので、使うまで起動しないプラグインは、使おうとするまで知らせが出ない。モデルに返る断りの文は英語のまま。
