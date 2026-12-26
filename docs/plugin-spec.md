# inocode のプラグインの仕組み（仕様の案）

この文書はプラグインの仕組みの仕様です。人が決めたものは「承認済み」、まだ決めていない細部は「未決」と各節に書きます。未決のものは、人が個別に決めるまで作りません（`AGENTS.md` の 3 節）。

- 下敷きにした調べもの：`reports/プラグインの仕組みの比較.md`（コミットしていない作業用の報告。調査日 2026-12-01。以下「比較の報告」）。候補の番号はこの報告の表に合わせます。
- 関係する記録：`docs/evidence/panel-plugins.md`、`docs/evidence/plugin-mechanism.md`、`docs/evidence/plugin-management.md`、`docs/evidence/hooks.md`、`docs/evidence/mcp-client.md`。
- 確かめていない事実には「未確認」と書きます。比較の報告の出典の強さ（査読済み・査読前・公式・推論）は、そのまま引き継ぎます。

## 人が決めたこと

- 2026-12-01「パネル用プラグイン機能は欲しい。なぜならCEF以外にもwebkit埋め込んだり独自ツール入れたりでいるからだ」
- 2026-12-01「足して。規定は全OSCEFでプラグインはレポジトリ別にする。プラグインシステムとしてどういったほかの機能が考えられるか？仕様策定してから決めるべき。」
  - 「足して」は、CEF のプラグインの MCP の道具に DevTools（F12）でできることを一式入れる案への答え（`panel-plugins.md`）。
  - 「規定は全OSCEF」：既定のブラウザーのエンジンは、すべての OS で CEF。
  - 「プラグインはレポジトリ別」：プラグインは inocode 本体と別のリポジトリに置く。
  - 「仕様策定してから決めるべき」：この文書を書いてから、残りの機能を一つずつ決める。
- 同じ日の前の指示「あとでブラウザや独自ビューなどプラグインで入れること前提でui　ux組んでほしい。プラグインはmcpとして露出する。」：すべてのプラグインは、エージェントには MCP として見える。
- GUI は Slint で作る。
- 2026-12-01、8 節の質問への答え：
  - Q1「専用のファイル」：説明書は `.inocode-plugin/plugin.json`。
  - Q3「CEF プラグインが描く」：`html` の画面は、すべての OS で CEF のプラグインが描いて `frames` として渡す。
  - Q5「使うときだけ」：道具が呼ばれるか画面を開いたときに起動し、道具の一覧は前回の写しを見せる。
  - Q6「宣言＋通り道で縛る」：権限は説明書で宣言し、inocode が握る通り道（MCP・画面・設定）でだけ強制する。プロセスの中の動きは縛れないと明記する。
  - Q8「入れる」：承認の画面はいつも inocode がプラグインの領域の外に描き、その間プラグインの画面への入力を止める。
  - Q4「OS ごとの固めたアーカイブ」：大きな実行ファイルは、プラグインのリポジトリが OS ごとに作って置き、説明書の sha256 で固定して取る。
  - Q2「Claude と同じ形」：カタログは Claude Code の `marketplace.json` の形。
  - Q7「AV1など効率よく遅れ」（「送れ」の意と読む）：遠隔の GUI にも `frames` の画面を出す。絵は AV1 などの効率のよい動画の形に圧縮して送る。同じ PC の GUI は共有メモリで受ける。
  - Q9「宣言して使うときに聞く」：`html` の画面のカメラ・マイク・位置・クリップボードの書き込みは、説明書で宣言したものだけ、初めて使うときに人に聞く。
  - Q10「inocode のプラグインでは出す」：人が画面から選んだ導入でも、inocode のプラグインは中身を見せて承認を取る。
  - Q11「消すときに聞く」：削除のとき、データと秘密の値も消すかをその場で聞く。
  - Q14「止める・知らせるだけ」：割り込みを作る場合、プラグインは止めることと知らせることだけができ、中身は書き換えられない（割り込みを作るかどうかは Q13）。
  - Q12「inocode のだけ読む」：両方の説明書があれば `.inocode-plugin/plugin.json` だけを読む。
  - Q16「chrome-devtools-mcp に揃える」：DevTools の道具の名前は chrome-devtools-mcp に揃え、無いもの（Debugger など）だけ inocode が名前を付ける。
  - Q18「間をあけて 3 回まで」：落ちたら間をあけて 3 回まで起動し直し、それでも落ちたら止めて「もう一度起動」を出す。
  - Q13：作る＝命令・キー・メニュー（候補 11）、設定項目と秘密の値（候補 12）、処理の途中への割り込み（候補 13）、モデルの提供元の追加（候補 14）、作業場所の信頼（候補 16）、更新時の承認の取り直し（候補 18）、常駐の処理、説明文が変わったら承認し直し（候補 1）、秘密を求める頼みへの注意（候補 4）、起動する実行ファイルの表示（候補 5）、結果の見せ方の差し替え。今は作らない＝テーマの追加（候補 10。inocode のテーマの値を画面に渡すことは候補 2・9 のとおり行う）。候補 6・7・8・15・17 は Q1・Q2・Q4・Q5・Q6・Q18 の答えで決まった。
  - Q15：専用のプロファイル、ページの文章への印、開いてよいサイトの制限、危ない操作の承認制をすべて入れる。サイトの制限について、ユーザーの言葉「開いてよいサイトの承認は権限レベルによって変えること。許可疲れにつながる。ブラックリスト方式のほうが多分よい。」：サイトを開く前に聞くかどうかは、権限の段階（inocode の承認モード）で変える。既定は、許したサイトだけ開ける形（許可の一覧）ではなく、禁じたサイトだけ止める形（禁止の一覧）にする。「許可疲れ」はユーザーの判断で、この文書では研究で確かめていない。
  - Q17「10 秒」：プラグインの割り込みの時間の上限は 10 秒。時間切れは止めない扱い。
  - 比較の報告の「DSH」は DeepSeek Harness（`dsh`）のことと確かめた。
- 2026-12-02、残りの未決への答え（ユーザーの言葉「残っている決めるべきものははよ決める。」のあとの問い）：
  - モデルの提供元を足す取り決め（候補 14）：「opencodex準拠で。あれから移植すると早いので。こうなると多分変換先はopenai api形式かな」。プラグインは opencodex（https://github.com/lidge-jun/opencodex）が受ける形と同じ OpenAI の Responses API（`POST /v1/responses`、`GET /v1/models`）を同じ PC の中で開き、inocode は今ある Responses の形の提供元としてつなぐ。opencodex の各社への変換（`src/adapters`）をプラグインへ移せる。
  - 秘密を求める頼み（候補 4）：「注意の帯を付けて出す」。ホストの枠に、頼んだプラグインの名前と「秘密の値はプラグインの設定から入れてください」という注意を付けて出す。入力はできる。
  - ページの文章の印（Q15）：「乱数入りのタグで囲む」。毎回変わる乱数を入れたタグでページから取った文章を囲み、その中の指示に従わないようモデルに伝える。
  - ブラウザーの危ない操作の承認（Q15）：「承認モードに従う」。スクリプト実行・フォーム送信・ファイル取得・通信の書き換え・クッキーなどを読むことは、ほかの道具と同じくスレッドの承認モードで 1 回ごとに決める。
  - `frames` の `hello` を待つ時間：「30 秒」。待ちきれなければ起動の失敗として扱う。
  - 更新で起動し直すときの開いている画面：「閉じて開き直す」。更新の前に閉じ、起動し直したら同じ場所に同じ画面を開き直す。
  - 古い `apiVersion`：「1 つ前まで」。今の版と 1 つ前の版を動かし、それより古いものは導入で理由を付けて断る。
  - chrome-devtools-mcp に無い DevTools の道具の名前：「同じ書き方で足す」。`block_network_request`・`rewrite_network_request`・`get_dom_tree`・`get_computed_style` のように「動詞_名詞」で付ける。

## 1. 目的と範囲

### 目的

- 人やほかの開発者が、inocode 本体を変えずに、エージェントが使う道具と、GUI の画面を足せるようにする。
- 足したものは、どれもエージェントには MCP の道具・リソース・プロンプトとして見せる。
- 既にある Claude Code・Codex のプラグインの読み込み（スキルと MCP サーバー、承認と中身の事前表示つきの導入）は、そのまま動かし続ける。

### 範囲

- 範囲に入るもの：プラグインの説明書（manifest）の形、画面の 2 つの種類（`html`・`frames`）、`frames` の受け渡しの取り決め、導入から削除までの流れ、権限の宣言、版の互換、比較の報告の候補ごとの扱い。
- 範囲に入らないもの：GUI の画面の配置そのもの（`docs/gui-screens.md`）、MCP の受け口の細部（`docs/evidence/mcp-client.md`）、個々のプラグインの中身の作り方（CEF のプラグインの内部など。ただし外から見える道具と権限は書く）。

### 用語

| 言葉 | 意味 |
|---|---|
| ホスト | inocode。サーバー（`core`・`server`）と GUI（Slint）を合わせて言う。分けて言うときは「サーバー」「GUI」 |
| プラグイン | 別のリポジトリにある、説明書を 1 枚持つフォルダ。中に MCP サーバー、スキル、画面などを持つ |
| 説明書（manifest） | プラグインのフォルダの `.inocode-plugin/plugin.json`（名前は案）。ホストがコードを動かす前に読む静的な JSON |
| 画面（view） | プラグインが GUI に足す領域。種類は `html` と `frames` |
| `html` の画面 | MCP Apps の `ui://` の HTML。ホストのウェブビューが描く |
| `frames` の画面 | プラグインのプロセスが自分で描いた絵を、共有メモリでホストに渡し、GUI が Slint のテクスチャとして貼る画面 |
| 横の通り道 | `frames` の画面のために、MCP の stdio とは別に開く、ローカルのパイプかソケット |
| カタログ | プラグインの一覧を持つリポジトリ（Claude Code の `marketplace.json` に当たる） |
| 固定 | プラグインの中身を、40 桁の git のコミット SHA か、アーカイブの sha256 で指定すること |
| 中身の事前表示 | 承認の前に、取ってきた中身（起動する命令、つなぐ先、権限など）を人に見せること。今の `plugin_install` が `~/.inocode/plugins/previews/` で行っていること |
| 権限 | 説明書で宣言する、プラグインが使う能力（ネットワークの接続先、ファイル、画面、割り込みなど） |

### 根拠の状態のまとめ

`AGENTS.md` の 3 節では、学術研究で効果が確かめられたものだけが `RESEARCH_SUPPORTED` です。比較の報告で見つかった査読済みの研究は、どれも「全部まとめての許可が過剰な権限を生む」など**問題の側**を測ったもので、ここで提案するどの仕組みについても「そうすれば被害や手間がどれだけ減るか」は測っていません。そのため、この文書の候補に `RESEARCH_SUPPORTED` のものはありません。

| 状態 | 対象 |
|---|---|
| `UNSUPPORTED_APPROVED` | パネル用プラグイン（`html`・`frames`）、既定のブラウザーを全 OS で CEF にすること、CEF のプラグインに DevTools の道具を入れること、プラグインを別のリポジトリに置くこと。既存の Claude Code・Codex のプラグインの読み込み、MCP の受け口、人が設定するフック（それぞれの記録で承認済み） |
| `UNSUPPORTED_PENDING` | それ以外の候補すべて（3 節） |

## 2. 二層の構造

プラグインの仕事を、MCP が受け持つ層と、inocode の説明書が受け持つ層に分けます。比較の報告で調べたハーネスとエディタは、ほぼすべてがこの二層に収まっていました（公式）。MCP の 2026-07-28 版は、ツール・リソース・入力の求め・長い処理・HTML の画面（MCP Apps）までを持ち、作業途中への割り込み、モデル提供元の追加、ネイティブの絵の画面、キー割り当て、設定画面、導入から削除までの管理、権限の宣言は持っていません（公式）。

### MCP が受け持つもの（エージェントとプラグインの間）

| 仕事 | MCP の仕組み |
|---|---|
| モデルが使う道具 | Tools（`tools/list`・`tools/call`） |
| 資料 | Resources（読む・テンプレート・購読） |
| 定型文 | Prompts（inocode ではスラッシュコマンドになる） |
| 長い処理の進み具合と取り消し | Tasks 拡張、Progress、Cancellation |
| 人への入力のお願い | Elicitation |
| `html` の画面の中身 | MCP Apps の `ui://` 資料と、道具の `_meta.ui` |
| 通信の版の確かめ | `server/discover`（2026-07-28 版）、それより前は `initialize` |

通信は今の MCP の受け口（`core/src/mcp/`）をそのまま使います。プラグインの MCP サーバーの名前は、今の Claude Code・Codex のプラグインと同じ `plugin_<プラグイン>_<サーバー>` です（2 つのカタログに同じ名前があれば `plugin_<カタログ>_<プラグイン>_<サーバー>`）。

### 説明書が受け持つもの（ホストとプラグインの間）

| 仕事 | 説明書の欄（案） |
|---|---|
| 名前・版・説明・作者 | `name`・`version`・`displayName`・`description`・`author` |
| 対応するホストの版 | `apiVersion`・`engines.inocode` |
| 起動の仕方 | `mcpServers`（今の `.mcp.json` と同じ形）、`binaries` |
| 起動の時期 | `activation` |
| 画面 | `views` |
| 命令・キー・メニュー | `commands`・`keybindings`・`menus` |
| 設定と秘密の値 | `settings` |
| 権限 | `permissions` |
| 作業途中への割り込み | `hooks` |
| スキル | `skills` |
| 見た目 | `theme` |

`frames` の画面の受け渡しだけは、MCP でも説明書でもない第三の取り決め（5 節の横の通り道）です。MCP の流れはファイル記述子や共有メモリを運べないためです（`panel-plugins.md`）。

## 3. 候補ごとの仕様

候補の番号は比較の報告の表と同じです。各節の「根拠の状態」は 1 節の表のとおりで、効果を測った研究はどの候補にもありません。

### 候補 1：モデルが使う道具・資料・定型文

- **何をするか：** プラグインの MCP サーバーの道具・リソース・プロンプトを、エージェントに渡す。
- **形：** 説明書の `mcpServers`（今の `.mcp.json` と同じ形）。

```json
{
  "mcpServers": {
    "main": {
      "command": "${PLUGIN_ROOT}/bin/tool",
      "args": ["--mcp"],
      "env": { "TOOL_HOME": "${PLUGIN_DATA}" }
    }
  }
}
```

- **ホストの動き：** 今の MCP の受け口と同じ。道具が合わせて 100 個以上なら `tool_search` で探させる（`plugin-mechanism.md`）。`${PLUGIN_ROOT}`（と互換の `${CLAUDE_PLUGIN_ROOT}`）はプラグインの場所、`${PLUGIN_DATA}` はプラグインごとのデータのフォルダ（案）。ほかの `${名前}` は、今と同じく `mcp.json` の `pluginVariables` に人が書いた環境変数だけを入れる。
- **危険と抑え方：** 道具の説明文に悪い指示を仕込める（査読前の研究で、最も従ったモデルで 72.8%）。承認のときに、道具ごとの名前・説明文・引数の形のハッシュを保存し、変わったら承認を取り直す（候補 18）。道具の注釈（読むだけ、など）は信用せず、呼び出しは変更として扱う（今の扱い）。
- **MCP か独自か：** MCP。
- **根拠の状態：** MCP の受け口は `UNSUPPORTED_APPROVED`（`mcp-client.md`）。説明文のハッシュでの承認し直しは `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 2：HTML のパネル（`html` の画面）

- **何をするか：** プラグインが MCP Apps の `ui://` の HTML を渡し、ホストのウェブビューが補助パネルなどに描く。
- **形：** 説明書で画面を宣言し、中身は MCP の資料として出す。

```json
{
  "views": [
    {
      "id": "results",
      "kind": "html",
      "title": "テスト結果",
      "resource": "ui://test-board/results",
      "places": ["inline", "side"],
      "server": "main"
    }
  ]
}
```

道具の側（MCP Apps の形。公式の仕様 SEP-1865）：

```json
{
  "name": "show_results",
  "description": "最後のテスト結果を画面に出す",
  "inputSchema": { "type": "object", "properties": {} },
  "_meta": { "ui": { "resourceUri": "ui://test-board/results", "visibility": ["model", "app"] } }
}
```

- **ホストの動き：**
  - 枠・題名・閉じるボタン・置き場所の切り替えはホストが説明書から描き、HTML は中身の領域だけを埋める。
  - HTML は、ホストと別オリジンの囲いの中に置き、資料が宣言した接続先だけを許す CSP を組む。宣言がなければ外への接続を一切許さない（MCP Apps の決まり）。
  - `visibility` に `"model"` のない道具はモデルの道具一覧に入れない。`"app"` のない道具を画面から呼ぶことは断る。
  - 画面から「メッセージを送る」頼みが来たら、入力欄に入れるだけで、送るのは人（VS Code と同じ控えめな扱い）。
  - カメラ・マイク・位置は、最初は許さない（未決の質問 Q9）。
- **危険と抑え方：** 悪い HTML、外への持ち出し、偽の画面。上の別オリジン・CSP・道具の分け方で抑える。承認の画面はホストが HTML の外に描く（5.7）。
- **MCP か独自か：** 中身は MCP（MCP Apps）。置き場所と枠は独自。
- **根拠の状態：** `UNSUPPORTED_APPROVED`（パネル用プラグイン）。
- **状態：** 承認済み。HTML はすべての OS で CEF のプラグインが描く（8 節 Q3 の答え）。
- **確かめていないこと：** Linux の Wayland では、システムのウェブビューを子ウィンドウとして埋め込めない（`panel-plugins.md`）。既定のブラウザーが CEF のプラグインであることから、`html` の画面も CEF のプラグインに `frames` として描かせる案があるが、決めていない（未決の質問 Q3）。

### 候補 3：長い処理の進み具合と取り消し

- **何をするか：** プラグインの長い処理の進み具合を見せ、止められるようにする。
- **形：** MCP の Tasks 拡張、`notifications/progress`、`notifications/cancelled`。説明書には何も足さない。
- **ホストの動き：** 今の MCP の受け口と同じ（`mcp-client.md`：`mcp_progress` の出来事、`tasks/get` での問い合わせ）。GUI は状態の帯に、どのプラグインの何の処理かを出し、止めるボタンを置く。
- **危険と抑え方：** 見えない処理が続く。状態の帯に必ず出し、プラグインを止めれば処理も終わる（候補 8）。
- **MCP か独自か：** MCP。
- **根拠の状態：** MCP の受け口として `UNSUPPORTED_APPROVED`（`mcp-client.md`）。
- **状態：** 受け口は既存。プラグインの画面での見せ方は未決（承認待ち）。

### 候補 4：人への入力のお願い

- **何をするか：** プラグインが人に値や確認を求める。
- **形：** MCP の Elicitation（2026-07-28 版では `input_required` で返す形。form と url）。
- **ホストの動き：** 今の受け口と同じく、ターンの `elicitation` の出来事として出し、`turn/answer` で答える。GUI は、どのプラグインからのお願いかを必ず書いた枠をホストが描く。プラグインの画面の中には描かせない（5.7）。
- **危険と抑え方：** 偽の確認でパスワードなどを聞き出す。ホストが描く枠に出し、出どころのプラグイン名を明示する。秘密の値の入力は候補 12 の設定に寄せ、Elicitation の form で秘密を求める頼みには注意を添える（形は未決）。
- **MCP か独自か：** MCP。
- **根拠の状態：** 受け口は `UNSUPPORTED_APPROVED`。秘密を求める頼みへの注意は `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 5：スキル（手順書）の同梱

- **何をするか：** プラグインが `SKILL.md` を同梱し、モデルが必要なときに読む。
- **形：** 今の Claude Code・Codex の形と同じ（`skills/<名前>/SKILL.md`、または説明書の `skills`）。

```json
{ "skills": "./skills/" }
```

- **ホストの動き：** 今と同じ。名前・説明・場所を要求ごとにモデルに見せ、モデルが `read` で読む。名前は `<プラグイン>:<スキル>`。
- **危険と抑え方：** 実行できるスクリプトを同梱するスキルは、文章だけのものより弱点を含む確率が 2.12 倍（査読前）。スキルの中のスクリプトは、モデルがシェルの道具で動かすので、今のシェルの承認とサンドボックスがそのまま効く。導入の承認の画面に、スキルの中に実行できるファイルがあることを出す（案）。
- **MCP か独自か：** MCP の Skills 拡張もあるが、その本文は未確認。今はファイルを読む形。
- **根拠の状態：** スキルの読み込みは `UNSUPPORTED_APPROVED`（`plugin-mechanism.md`）。実行ファイルの表示は `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 6：説明書（manifest）

- **何をするか：** コードを動かす前に読める 1 枚の JSON に、名前・版・対応するホストの版・起動の仕方・画面・命令・権限を書く。ホストは説明書から、枠や入口を先に描き、承認の画面を作り、説明書にない能力を断る。
- **形：** 4 節の完全な例。置き場所は `.inocode-plugin/plugin.json`（案。Claude Code の `.claude-plugin/plugin.json`、Codex の `.codex-plugin/plugin.json` に並べた名前。未決の質問 Q1）。
- **ホストの動き：**
  - 知らない欄は無視せず、`apiVersion` が対応する範囲より新しければ導入を断る（7 節）。
  - 説明書にない画面・命令・割り込み・権限の使用は断る。
  - 説明書は承認のときに保存し、更新のときに新旧を比べる（候補 18）。
- **危険と抑え方：** 説明書と実際の動作の食い違い。ホストが握る通り道（MCP、横の通り道、割り込み、設定）では説明書にないものを断る。プロセスの中でプラグインが勝手にすること（ファイルを読むなど）は、OS の閉じ込めがなければ止められない（候補 8）。
- **MCP か独自か：** 独自（`server/discover` は通信の版だけ）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。パネル用プラグインの承認で「画面は宣言する」形の案は出ているが（`panel-plugins.md` の「形（案）」）、説明書の形そのものは決まっていない。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 7：必要になったときだけ起動

- **何をするか：** プラグインのプロセスを、使われるまで起動しない。
- **形：**

```json
{
  "activation": {
    "on": ["view:browser", "tool", "command:browser.open"],
    "toolsCache": true
  }
}
```

  - `view:<id>`：その画面を人が開いたとき。
  - `tool`：モデルがそのプラグインの道具を初めて呼んだとき。
  - `command:<id>`：その命令が使われたとき。
  - `startup`：スレッドの始まり（今の MCP サーバーと同じ）。
- **ホストの動き：** モデルに道具の一覧を見せるには、起動前に一覧が要る。案では、最後に起動したときの道具の一覧（と説明文のハッシュ）を保存しておき、起動前はそれを見せ、呼ばれたら起動する。一覧が変わっていたら、候補 18 の承認し直しの扱いにする。初めての起動の待ち時間は状態の帯に出す。
- **危険と抑え方：** 危険は小さい。保存した一覧と実際の一覧の食い違いは、呼び出しの前に確かめる。
- **MCP か独自か：** 独自。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 8：1 プラグイン 1 プロセス、止める＝終了させる

- **何をするか：** プラグインごとに 1 つのプロセスを起動する。止めるときはプロセスを終わらせる。
- **形：** 説明書の `mcpServers` が 1 つなら、そのプロセスが MCP も横の通り道も受け持つ。`mcpServers` が複数あるときは、それぞれが別のプロセス（今と同じ）。画面を持つプラグインは、画面を受け持つサーバーを `views[].server` で名指す。
- **ホストの動き：**
  - プロセスは利用者と同じ権限で動く。三つの OS で同じ強さの閉じ込めはない（比較の報告。OpenAI は Windows に汎用の閉じ込めが標準でないと書いている、公式）。inocode が約束できるのは、別プロセスにすることと、MCP の通り道で何を通すかを決めることまで。
  - OS ごとの閉じ込め（macOS の Seatbelt、Linux の Landlock など）は任意の強化として後から足す。Windows では弱いことをこの文書と画面に書く。
  - 渡す環境変数は `HOME`・`PATH`・`TMPDIR`（Windows は `USERPROFILE`・`PATH`・`TEMP` など、未確認）、Linux で画面につなぐための `DISPLAY`・`WAYLAND_DISPLAY`・`DBUS_SESSION_BUS_ADDRESS` など（Linux での動作は未確認）と、説明書で宣言した設定だけにする（Gemini CLI と同じ考え方、公式）。
  - 落ちたときの扱いは 6 節。
- **危険と抑え方：** 同じプロセスにいる拡張どうしでの資格情報の漏れ（VS Code 拡張の 8.5%、査読前）は、別プロセスで避けられる。ただし OS の上ではプラグインは利用者のファイルを読める。
- **MCP か独自か：** 独自（通信は MCP の stdio）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。`panel-plugins.md` の「形（案）」に「プラグインは別のプロセス」とあるが、決まっていない。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 9：絵の画面（`frames` の画面）

- **何をするか：** プラグインが自分で描いた絵を、共有メモリでホストに渡し、GUI が Slint のテクスチャとして貼る。CEF・WPE・Servo など、自分で描くエンジンのための画面。
- **形：** 説明書では `kind: "frames"`。受け渡しは 5 節。

```json
{
  "views": [
    { "id": "browser", "kind": "frames", "title": "ブラウザー", "places": ["side", "expanded", "window"], "server": "browser" }
  ]
}
```

- **ホストの動き：** 5 節。
- **危険と抑え方：** プラグインは何でも描けるので、ホストの承認画面そっくりの絵を出せる（MCP Apps の仕様もフィッシングを脅威に挙げている、公式）。枠・題名・アイコン・閉じるボタン・誰が操作しているかの帯はホストが描き、承認と入力のお願いは必ずプラグインの領域の外にホストが描く（5.7）。パネルが開くのは、人が開いたときか、人が承認した道具の呼び出しの結果のときだけ（Chrome の横のパネルと同じ考え方、公式）。
- **MCP か独自か：** 独自。調べた範囲のどのホストにも前例がない（比較の報告）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`（パネル用プラグイン）。
- **状態：** 承認済み。受け渡しの細部（5 節）は未決。

### 候補 10：見た目の合わせ込み（テーマの値）

- **何をするか：** ホストの色・文字の大きさなどの値をプラグインの画面に渡し、見た目を合わせる。プラグインが新しいテーマを足すことも含む。
- **形：**
  - `html` の画面：MCP Apps の `host-context-changed` 通知で渡す。値の名前は inocode が決める（案：`--inocode-color-bg` など）。
  - `frames` の画面：横の通り道の `theme` メッセージ（5.4）。
  - テーマを足す：

```json
{ "theme": { "contributes": [ { "id": "solarized", "label": "Solarized", "file": "./themes/solarized.json" } ] } }
```

- **ホストの動き：** テーマが変わるたびに、開いている画面すべてに送る。プラグインが足したテーマの値の名前には、プラグイン名を前に付ける。
- **危険と抑え方：** 危険は小さい。足したテーマで承認の枠の色を変え、見分けにくくすることはできないようにする（承認の枠の色はテーマから外す、案）。
- **MCP か独自か：** 一部 MCP（`html` の通知）。値の名前と `frames`・テーマの追加は独自。
- **根拠の状態：** 値を渡すことは、承認済みの `frames` の受け渡しの一部（`panel-plugins.md`：「テーマ」）で `UNSUPPORTED_APPROVED`。テーマを足す機能は `UNSUPPORTED_PENDING`。
- **状態：** テーマの追加は今は作らない（2026-12-01、8 節 Q13 の答え）。inocode のテーマの値を画面に渡すことは候補 2・9 のとおり。

### 候補 11：命令・キー割り当て・メニュー

- **何をするか：** プラグインがコマンドパレットの命令、キー、メニューの項目を足す。
- **形：**

```json
{
  "commands": [
    { "id": "browser.open", "title": "ブラウザーを開く", "run": { "view": "browser" } },
    { "id": "browser.devtools", "title": "DevTools を開く", "run": { "tool": "show_devtools", "arguments": {} } }
  ],
  "keybindings": [ { "command": "browser.open", "key": "Ctrl+Shift+B" } ],
  "menus": [ { "place": "view/browser/title", "command": "browser.devtools" } ]
}
```

  - `run.view`：画面を開く。`run.tool`：そのプラグインの MCP の道具を、人の操作として呼ぶ。`run.prompt`：MCP のプロンプトを入力欄に入れる。
- **ホストの動き：** 命令の名前は `<プラグイン>.<id>` に直して登録する。キーが既存の割り当てとぶつかれば、ホストの割り当てを優先し、プラグインの割り当ては無効にして設定画面に出す。人の操作として道具を呼ぶときも、承認のモードは今の扱いのまま。
- **危険と抑え方：** 既存のキーや命令の横取り。名前の前置とホスト優先で抑える。
- **MCP か独自か：** 独自（MCP の Prompts は、今もスラッシュコマンドとして出ている。その部分だけ代用できる）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 12：型付きの設定項目と秘密の値

- **何をするか：** プラグインが設定項目を宣言し、ホストが設定画面を描く。秘密の値は OS の安全な保管場所に入れる。
- **形：**

```json
{
  "settings": {
    "homePage": { "type": "string", "title": "最初に開くページ", "default": "about:blank" },
    "blockedHosts": { "type": "array", "items": { "type": "string" }, "title": "開かないサイト", "default": [] },
    "apiToken": { "type": "string", "title": "API のトークン", "sensitive": true }
  }
}
```

- 文字の設定は `enum`（選べる値）と `enumItemLabels`（人に見せる名前）を持てる。ホストは選択の欄で描き、ほかの値は断る（VS Code の `contributes.configuration` と同じ、公式）。例：`"searchEngine": {"type": "string", "enum": ["google", "bing"], "enumItemLabels": ["Google", "Bing"], "default": "google"}`。
- **ホストの動き：**
  - GUI は設定画面のプラグインの所に、CUI は `/plugins settings`・`/plugins set` で出す。
  - 値は、`sensitive` でなければ inocode の設定ファイルに、`sensitive` なら OS の資格情報の保管場所に置く（Claude Code の `userConfig` と同じ考え方、公式）。
  - プラグインには、起動時の環境変数（`INOCODE_PLUGIN_OPTION_<KEY>`、案）で渡す。`mcpServers` の `args` やシェルの文字列に `${settings.KEY}` を埋め込むことは断る（文字列の読み直しによる注入を防ぐ、Claude Code と同じ、公式）。
  - 説明書に秘密の値そのものを書くことは断る（Codex の `clientSecret` の扱いと同じ、公式）。
- **危険と抑え方：** 秘密の値が平文の設定に残る。上の保管場所で抑える。
- **MCP か独自か：** 独自。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 13：作業途中への割り込み

- **何をするか：** プラグインが、道具の前後、ターンの前後、要約の前、承認の判断などの場面で、止める・知らせることができる。
- **形：** 今の人が設定するフックと同じ形（Claude Code の形、`hooks.md`）を、説明書の `hooks` に書く。種類は `command` に加え、そのプラグインの MCP の道具を呼ぶ `mcp_tool`（案）。

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "shell", "hooks": [ { "type": "mcp_tool", "server": "main", "tool": "check_command", "timeout": 10 } ] }
    ]
  },
  "permissions": { "hooks": { "events": ["PreToolUse"] } }
}
```

- **ホストの動き：**
  - 割り込みは別の権限として承認する（候補 15）。場面ごとに承認する。
  - 割り込みは「止める・知らせる」だけができる（8 節 Q14 の答え）。書き換えと、人の承認を代わりに出すことはできない。プラグインのフックの `permissionDecision: "allow"` と `PermissionRequest` の `allow` は無視し、`ask` か `deny` だけを効かせる（Gemini CLI が拡張の規則に「許可」を出させないのと同じ考え方、公式）。
  - 引数の書き換え（`updatedInput`）や結果の書き換えは無視する。
  - 時間の上限は 10 秒（8 節 Q17 の答え。人が設定するフックは 60 秒）。時間切れは止めない扱い。
  - Claude Code・Codex のプラグインのフックは、今と同じく動かさない（`plugin-mechanism.md` の「まだしないこと」。Codex も「プラグインを有効にしても、その hook は信頼しない」、公式）。
- **危険と抑え方：** 引数の書き換え、勝手な許可、持ち出し。上の線引きで抑える。
- **MCP か独自か：** 独自（MCP の Interceptors は草案で、どれが正本かも未確認）。
- **根拠の状態：** 人が設定するフックは `UNSUPPORTED_APPROVED`（`hooks.md`）。プラグインの割り込みは `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 14：モデル提供元の追加

- **何をするか：** プラグインが新しいモデルの提供元（API の種類）を足す。
- **形（案）：** MCP ではなく、横の通り道に似た別の取り決めで、ホストが会話と道具の定義を渡し、プラグインが答えの流れを返す。

```json
{
  "providers": [
    { "id": "example-llm", "label": "Example LLM", "server": "main", "auth": { "kind": "api_key", "setting": "apiKey" } }
  ],
  "permissions": { "provider": true }
}
```

- **ホストの動き：** 会話全部と API キーに触れるので、最も強い権限として個別に承認する。取り決めの形は書いていない（未決）。
- **危険と抑え方：** 会話・道具の結果・API キーの持ち出し。最も強い権限として扱い、導入の承認で特に目立たせる。
- **MCP か独自か：** 独自。MCP の Sampling は 2026-07-28 版で非推奨になり、モデルの API に直接つなぐ方向が示されている（公式）。MCP で提供元を足すのは仕様の流れと逆。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 15：権限の宣言と、後から絞れる仕組み

- **何をするか：** プラグインが使う能力を範囲付きで宣言し、人が導入時に見て、後から絞れるようにする。
- **形：** Zed の capability（引数ごとに範囲を付ける、公式）に倣う。

```json
{
  "permissions": {
    "network": { "hosts": ["api.example.com"] },
    "files": { "read": ["${PROJECT}"], "write": ["${PLUGIN_DATA}"] },
    "process": { "exec": [ { "command": "git", "args": ["status", "*"] } ] },
    "views": ["results"],
    "hooks": { "events": [] },
    "provider": false,
    "browser": false,
    "optional": { "network": { "hosts": ["*.example.org"] } }
  }
}
```

- **ホストの動き：**
  - ホストが握る通り道（MCP、横の通り道、割り込み、設定、`html` の CSP）では、宣言していない能力を断る。断ったときは止めずにエラーを返す（Zed と同じ）。
  - `optional` の権限は、導入時には与えず、プラグインが使おうとしたときに人に聞く（Chrome の任意権限と同じ考え方、公式）。
  - 人は設定画面で、与えた権限を後から外せる。
  - `network`・`files`・`process` は、OS の閉じ込めがない環境ではプラグインのプロセスの中で強制できない。画面には「宣言」と「強制できているか」を分けて出す（案）。
- **危険と抑え方：** 導入時の全部まとめての許可は過剰な権限を生む（査読済み：IJIS 2022、SOUPS 2021。問題の側の研究で、対策の効果は測っていない）。
- **MCP か独自か：** 独自（MCP は `html` の画面の CSP とブラウザー権限だけ）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 16：作業場所の信頼

- **何をするか：** 信頼していないフォルダでは、プラグインを使わない、または一部だけ使う。
- **形：**

```json
{ "workspaceTrust": { "untrusted": "limited", "limitedTools": ["read_page", "take_snapshot"] } }
```

  - `untrusted` は `"none"`（使わない）・`"limited"`（挙げた道具だけ）・`"full"`。宣言がなければ `"none"`（VS Code と同じ、公式）。
- **ホストの動き：** 今のプロジェクトの MCP とフックの信頼（`mcp-trust.json`・`hooks-trusted.json`）と同じ「フォルダの信頼」を使う。道具の一覧から外すだけでなく、呼び出しも断る（VS Code が、画面で隠した命令も呼べてしまうと注意している、公式）。
- **危険と抑え方：** 隠した命令の呼び出し。呼び出しの時点でも止める。
- **MCP か独自か：** 独自。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 17：配布・中身の固定・名前の偽装防止・版の互換

- **何をするか：** プラグインを別のリポジトリから配り、中身を固定し、紛らわしい名前を断る。
- **形：** カタログの例（Claude Code の `marketplace.json` に揃える案。未決の質問 Q2）。

```json
{
  "name": "inocode-plugins",
  "owner": { "name": "inocode" },
  "plugins": [
    {
      "name": "cef-browser",
      "description": "CEF のブラウザーと DevTools の道具",
      "source": { "source": "git", "url": "https://example.invalid/inocode-cef-browser.git", "sha": "0123456789abcdef0123456789abcdef01234567" }
    }
  ]
}
```

  - URL は例。CEF のプラグインのリポジトリはまだない。
- **ホストの動き：**
  - 中身は 40 桁のコミット SHA か、アーカイブの sha256 で固定する。一致しなければ入れない。
  - 名前に ASCII でない文字、文字の向きを変える制御文字、公式の名前の表記違いがあれば断る（Claude Code と同じ、公式）。
  - npm の導入時のスクリプトは動かさない（今の `plugin_install` は `npm`・`command`・`archive` を入れない）。
  - 版の互換は 7 節。
- **危険と抑え方：** 登録所の無審査による乗っ取り（67,057 サーバーの調査、査読前）。固定と名前の確認で抑える。「自動で検査済み」を安全の印として見せない（自動の検査は 96.89% を危険と判定し、著者らもその判定を信用できないとしている、査読前）。
- **MCP か独自か：** 独自（通信の版は `server/discover`）。
- **根拠の状態：** 別のリポジトリに置くことは `UNSUPPORTED_APPROVED`。固定・名前の確認・カタログの形は `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### 候補 18：更新時の再同意

- **何をするか：** 更新で中身が変わったら、何が変わったかを見せて、もう一度承認を取る。
- **形：** 承認のときに次の値を保存する（`~/.inocode/plugins/installed/<カタログ>/<名前>/consent.json`、案）。

```json
{
  "plugin": "cef-browser@inocode-plugins",
  "sha": "0123456789abcdef0123456789abcdef01234567",
  "manifestSha256": "…",
  "permissions": { "network": { "hosts": ["*"] }, "browser": true },
  "tools": { "navigate_page": "sha256 of name+description+inputSchema", "click": "…" },
  "uiResources": { "ui://test-board/results": "sha256 of html" },
  "consentedAt": "2026-12-01T00:00:00Z"
}
```

- **ホストの動き：**
  - 更新は、カタログの SHA の変化として見る。
  - 権限が広がったとき、割り込み・命令・スキル・MCP サーバーの起動の仕方が変わったときは、承認を取り直す（Gemini CLI と同じ考え方、公式）。それまでは古い版を使う。
  - 道具の説明文・引数の形、`ui://` の中身のハッシュが変わったときも、承認を取り直す（承認後のすり替えへの対策、査読前の研究で論じられている。MCP Apps も宣言した画面資料のハッシュでの審査を挙げている、公式）。
  - 権限が狭まっただけなら、知らせるだけにする（案）。
- **危険と抑え方：** 承認後のすり替え。上の比較で抑える。
- **MCP か独自か：** 独自。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

### ブラウザーのプラグイン（既定の CEF）と DevTools の道具

- **何をするか：** 既定のブラウザーを、すべての OS で CEF のプラグインにする。画面は `frames`。中身の操作と DevTools（F12）でできることを、MCP の道具として出す。
- **道具（案）：** 名前と形は Google の chrome-devtools-mcp に揃える案（下の名前は記憶によるもので、今の版の名前は未確認。CEF にそのままつなげるかも未確認）。

| まとまり | 道具（案） |
|---|---|
| ページ | `new_page`・`list_pages`・`select_page`・`close_page`・`navigate_page`・`wait_for` |
| 操作 | `click`・`hover`・`fill`・`fill_form`・`drag`・`handle_dialog`・`upload_file` |
| 読む | `take_snapshot`（読み上げ用の木）・`take_screenshot` |
| Console | `list_console_messages`・`evaluate_script` |
| Network | `list_network_requests`・`get_network_request`、止める・書き換える（inocode が足す。名前は未決） |
| DOM と CSS | 要素の木・計算後のスタイル・レイアウト（inocode が足す。名前は未決） |
| Debugger | ブレークポイント・一歩ずつ・変数・ソースマップ（chrome-devtools-mcp にはない、未確認。inocode が足す） |
| Performance | `performance_start_trace`・`performance_stop_trace`・`performance_analyze_insight`、`emulate_cpu`・`emulate_network`・`resize_page` |

- **ホストとプラグインの動き：**
  - DevTools のプロトコル（CDP）は、CEF のプラグインのプロセスの中から使う（`CefBrowserHost::SendDevToolsMessage` など。今の CEF の版で未確認）。`--remote-debugging-port` でポートは開かない（同じ PC のほかのプログラムからも操作できてしまうため）。
  - 普段使いのブラウザーと分けた専用のプロファイルを使う（推論）。
  - ページから取った文章・画面は「外から来た信頼できない文章」として印を付けてモデルに渡す（推論。印の形は未決）。
  - 開いてよいサイトは、禁じたサイトだけを止める形（禁止の一覧、`settings.blockedHosts`）を既定にする。禁止の一覧にないサイトを開く前に聞くかどうかは、inocode の承認モードで変える（8 節 Q15 の答え。許可の一覧を既定にしないのは「許可疲れにつながる」というユーザーの判断で、研究では確かめていない）。
  - ページ上でのスクリプト実行（`evaluate_script`）、フォームの送信、ファイルの取得、Network の書き換え、クッキー・保存データ・トークンを読むことは承認制にする（推論。形は未決）。
  - エージェントが画面を操作している間は、ホストが「エージェントが操作中」の帯を枠に描く（`panel-plugins.md`）。
- **危険と抑え方：** 閲覧先のページの文章がそのままモデルに入る。ページの中身から入る指示を DevTools 経由で測った査読済みの研究は見つからなかった。道具の説明文に仕込んだ指示に最も従ったモデルで 72.8%（査読前）は、ページの中身にも警戒が要ることを示す。全プラグインの中で最も強い権限（`permissions.browser: true`）として扱う。
- **根拠の状態：** CEF を既定にすること、DevTools の道具を入れることは `UNSUPPORTED_APPROVED`。上の抑え方（専用のプロファイル、印、サイトの制限、承認制）も `UNSUPPORTED_APPROVED`（8 節 Q15）。
- **状態：** CEF を既定にすること、DevTools の道具一式（名前は chrome-devtools-mcp に揃える）、上の抑え方はすべて承認済み。印の形と承認制の細部は未決。

### 小さめの候補

#### 常駐の処理

- **何をするか：** プラグインが、道具の呼び出しと関係なく動き続ける処理を持つ（Claude Code の monitors、DeepSeek Harness の `ctx.jobs`、公式）。
- **形：** `{"background": [{"id": "watch", "label": "ファイルの見張り", "server": "main", "tool": "start_watch"}], "permissions": {"background": true}}`（案）。
- **ホストの動き：** 動いている間は状態の帯に必ず出し、止められるようにする。長い処理そのものは MCP の Tasks で表す。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

#### 道具の結果の見せ方の差し替え

- **何をするか：** 会話の中の道具の結果を、プラグインの画面で見せる（Pi の `renderResult`、Claude Code の mods の `ToolResult`、公式）。
- **形：** `html` なら MCP Apps の `tool-result` 通知で足りる。道具の `_meta.ui.resourceUri` を持つ結果は、会話の中の `inline` の置き場所に画面を出す。
- **ホストの動き：** 画面を出しても、モデルに渡すのは MCP の結果の文字だけ（画面はモデルに見えない）。
- **根拠の状態：** `html` の画面の一部としては `UNSUPPORTED_APPROVED`。`frames` で結果を描くことは `UNSUPPORTED_APPROVED`。
- **状態：** 承認済み（2026-12-01、8 節の答え。「人が決めたこと」を参照）。

#### 他製品の配布形式の読み込み

- 7 節「Claude Code・Codex のプラグインの読み込み」。

## 4. 説明書の例

置き場所はどちらも `.inocode-plugin/plugin.json`（案）。欄のうち未決の候補に当たるもの（`commands`・`keybindings`・`settings`・`permissions`・`activation`・`hooks` など）は、決まるまで作らない。例は形を見せるためのもの。

### 4.1 既定のブラウザー（CEF）

```json
{
  "apiVersion": 1,
  "name": "cef-browser",
  "version": "0.1.0",
  "displayName": "ブラウザー（CEF）",
  "description": "CEF で描くブラウザーの画面と、ページの操作・DevTools の道具",
  "author": { "name": "inocode" },
  "license": "BSD-3-Clause",
  "engines": { "inocode": ">=0.1.0" },

  "binaries": {
    "windows-x86_64": { "url": "https://example.invalid/cef-browser-0.1.0-windows-x86_64.zip", "sha256": "…" },
    "linux-x86_64": { "url": "https://example.invalid/cef-browser-0.1.0-linux-x86_64.tar.gz", "sha256": "…" },
    "macos-aarch64": { "url": "https://example.invalid/cef-browser-0.1.0-macos-aarch64.tar.gz", "sha256": "…" }
  },

  "mcpServers": {
    "browser": {
      "command": "${PLUGIN_BIN}/inocode-cef",
      "args": ["--mcp", "--profile", "${PLUGIN_DATA}/profile"]
    }
  },

  "activation": { "on": ["view:browser", "tool", "command:browser.open"], "toolsCache": true },

  "views": [
    {
      "id": "browser",
      "kind": "frames",
      "title": "ブラウザー",
      "icon": "./icons/browser.svg",
      "places": ["side", "expanded", "window"],
      "server": "browser",
      "input": { "keyboard": true, "pointer": true, "ime": true },
      "accessibility": true
    },
    {
      "id": "devtools",
      "kind": "frames",
      "title": "DevTools",
      "places": ["side", "window"],
      "server": "browser",
      "input": { "keyboard": true, "pointer": true, "ime": true },
      "accessibility": true
    }
  ],

  "commands": [
    { "id": "open", "title": "ブラウザーを開く", "run": { "view": "browser" } },
    { "id": "devtools", "title": "DevTools を開く", "run": { "view": "devtools" } }
  ],
  "keybindings": [ { "command": "devtools", "key": "F12", "when": "view:browser" } ],

  "settings": {
    "homePage": { "type": "string", "title": "最初に開くページ", "default": "about:blank" },
    "blockedHosts": { "type": "array", "items": { "type": "string" }, "title": "開かないサイト", "default": [] },
    "askBeforeReadingStorage": { "type": "boolean", "title": "クッキーと保存データを読む前に聞く", "default": true }
  },

  "permissions": {
    "browser": true,
    "network": { "hosts": ["*"] },
    "files": { "read": [], "write": ["${PLUGIN_DATA}", "${DOWNLOADS}"] },
    "process": { "exec": [ { "command": "${PLUGIN_BIN}/inocode-cef", "args": ["--type=*"] } ] },
    "views": ["browser", "devtools"],
    "hooks": { "events": [] },
    "provider": false
  },

  "workspaceTrust": { "untrusted": "full" }
}
```

- `binaries`：CEF は大きな実行ファイルで、git のリポジトリから毎回作るのは重い。OS ごとのアーカイブを sha256 で固定して取る案（未決の質問 Q4）。`${PLUGIN_BIN}` は取ったアーカイブを開いた場所。
- `process.exec`：CEF は描画などに子プロセスを起動する（CEF の仕組み。引数の形は未確認）。
- `workspaceTrust` が `full` なのは、ブラウザーは作業場所のファイルを使わないため（案）。

### 4.2 小さな自作の道具のパネル（`html`）

テストの結果を表で見せ、行を押すとその失敗をエージェントに頼む文が入力欄に入る、という小さなプラグイン。

```json
{
  "apiVersion": 1,
  "name": "test-board",
  "version": "0.1.0",
  "displayName": "テスト結果の表",
  "description": "最後のテスト結果を表で見せる",
  "author": { "name": "example" },
  "engines": { "inocode": ">=0.1.0" },

  "mcpServers": {
    "main": { "command": "python", "args": ["${PLUGIN_ROOT}/server.py"] }
  },

  "activation": { "on": ["view:results", "tool"], "toolsCache": true },

  "views": [
    {
      "id": "results",
      "kind": "html",
      "title": "テスト結果",
      "resource": "ui://test-board/results",
      "places": ["inline", "side"],
      "server": "main"
    }
  ],

  "commands": [ { "id": "show", "title": "テスト結果を見る", "run": { "view": "results" } } ],

  "skills": "./skills/",

  "permissions": {
    "network": { "hosts": [] },
    "files": { "read": ["${PROJECT}"], "write": [] },
    "process": { "exec": [] },
    "views": ["results"],
    "hooks": { "events": [] },
    "provider": false,
    "browser": false
  },

  "workspaceTrust": { "untrusted": "none" }
}
```

この MCP サーバーが出すもの：

- 道具 `show_results`（`_meta.ui.resourceUri: "ui://test-board/results"`、`visibility: ["model", "app"]`）。
- 道具 `read_report`（`visibility: ["app"]`。画面からだけ呼べ、モデルの一覧には出ない）。
- 資料 `ui://test-board/results`（`text/html;profile=mcp-app`。外への接続は宣言しないので、ホストは一切許さない）。

## 5. `frames` の画面の受け渡し

承認済みの「パネル用プラグイン」の `frames` を、どう受け渡すかです。細部は人の決定（2026-12-15「マルチプラットフォーム共通仕様で出いること。この条件で最善で」）のもとで作業者が選んだ（`docs/evidence/panel-plugins.md`）。

### 5.1 通り道の開き方

- サーバー（`core`）は、`frames` の画面を持つプラグインを起動する前に、ローカルの通り道を 1 本作る。すべての OS で 127.0.0.1 の TCP（空いているポート）。
- 起動時の環境変数で、場所（`INOCODE_VIEW_ENDPOINT`、`127.0.0.1:<ポート>`）と一度だけ使う合言葉（`INOCODE_VIEW_TOKEN`、128 ビットの乱数の 16 進）を渡す。プラグインはつないだら最初に `hello` で合言葉を送る。合わなければ切る。30 秒以内に言わなければ切る。
- メッセージは、4 バイトの長さ（リトルエンディアン）のあとに UTF-8 の JSON。メッセージの名前は JSON の `type`（例 `{"type": "frame.ready", "instance": 7, …}`）。画素は載せない（5.3）。
- GUI がサーバーと同じ PC にいるとき：サーバーは GUI とプラグインの間のメッセージを中継し、共有メモリは GUI が直接開く。GUI が別の PC にいるとき（遠隔操作）の `frames` の画面の扱いは未決（未決の質問 Q7）。
- 中継せず GUI とプラグインを直接つなぐ形もありうる（未決の質問 Q7）。中継の遅れが入力に効くかは未確認。

### 5.2 画面の実体

- 1 つのプラグインが、同じ画面を何枚も開ける（ブラウザーのタブを 2 つの窓に出すなど）。開いた 1 枚ごとに、ホストが `instance`（数）を振る。メッセージはすべて `instance` を持つ。
- 座標はすべて、その画面の画素（物理ピクセル）。`scale` は論理ピクセルとの比。

### 5.3 絵の置き場

- まず CPU の共有メモリだけを使う。Slint の `SharedPixelBuffer` で確実に貼れるため（`panel-plugins.md`）。
- 画素の形は RGBA8、アルファは乗算済み（`rgba8_premultiplied`、`stride` は幅×4）。CEF は BGRA で描くので、並べ替えはプラグインが行う。
- 共有メモリはプラグインが名前を付けて作り、`buffer.add` の `shm` で名前を渡す。Windows は名前付きのファイル対応付け（`Local\inocode-view-<乱数>`、開くのは `OpenFileMappingW`）、macOS と Linux は `shm_open`（`/iv-<乱数>`）。
- 1 つの画面に 3 枚のバッファを持ち、ホストが貼り終えて返すまで、プラグインはそのバッファに描かない。
- GPU のまま渡す形（Linux の dmabuf、Windows の D3D11 共有テクスチャ、macOS の IOSurface）は後から足す。Slint に GPU のテクスチャをプロセスをまたいで取り込めるかは未確認（`panel-plugins.md`）。

### 5.4 ホストからプラグインへ

| メッセージ | 中身（例） | いつ |
|---|---|---|
| `hello_ok` | `{"api": 1, "inocode": "0.1.0"}` | 合言葉が合ったとき |
| `view.open` | `{"instance": 7, "view": "browser", "width": 1280, "height": 800, "scale": 1.5, "theme": {…}, "args": {"url": "https://example.com"}}` | 画面を開いたとき |
| `view.close` | `{"instance": 7}` | 画面を閉じたとき |
| `view.resize` | `{"instance": 7, "width": 1440, "height": 900, "scale": 1.5}` | 大きさか拡大率が変わったとき |
| `view.visible` | `{"instance": 7, "visible": false}` | 隠れた・見えたとき（隠れている間は描かなくてよい） |
| `theme` | `{"instance": 7, "mode": "dark", "tokens": {"color.bg": "#1e1e1e", "color.fg": "#d4d4d4", "font.ui": "Noto Sans JP", "font.size": 13}}` | テーマが変わったとき |
| `focus` | `{"instance": 7, "focused": true}` | キーの行き先が変わったとき |
| `key` | `{"instance": 7, "kind": "down", "key": "a", "code": "KeyA", "text": "a", "modifiers": ["ctrl"], "repeat": false}` | キーを押した・離したとき |
| `pointer` | `{"instance": 7, "kind": "down", "x": 120, "y": 48, "button": "left", "buttons": ["left"], "modifiers": [], "clicks": 1}` | マウスを動かした・押した・離した・出たとき（`kind`：`move`・`down`・`up`・`leave`） |
| `wheel` | `{"instance": 7, "x": 120, "y": 48, "dx": 0, "dy": -3, "unit": "line", "modifiers": []}` | スクロールしたとき（`unit`：`line`・`pixel`） |
| `ime.preedit` | `{"instance": 7, "text": "にほんご", "cursor": [4, 4], "segments": [{"range": [0, 4], "style": "underline"}]}` | 変換中の文字が変わったとき（空の文字で終わり） |
| `ime.commit` | `{"instance": 7, "text": "日本語"}` | 確定したとき |
| `frame.release` | `{"instance": 7, "buffer": 2}` | そのバッファを貼り終えたとき |
| `a11y.action` | `{"instance": 7, "node": 42, "action": "click"}` | 読み上げソフトが要素を操作したとき |
| `paused` | `{"instance": 7, "paused": true}` | ホストが承認などを出していて、画面への入力を止めているとき（5.7） |
| `context.select` | `{"instance": 7, "command": 100}` | `context.menu` の項目を人が選んだとき |
| `context.cancel` | `{"instance": 7}` | `context.menu` を選ばずに閉じたとき |

### 5.5 プラグインからホストへ

| メッセージ | 中身（例） | いつ |
|---|---|---|
| `hello` | `{"token": "…", "api": 1, "plugin": "cef-browser"}` | つないだ直後 |
| `buffer.add` | `{"instance": 7, "buffer": 2, "shm": "Local\\inocode-view-…", "width": 1920, "height": 1200, "stride": 7680, "format": "rgba8_premultiplied"}` | バッファを作ったとき |
| `buffer.remove` | `{"instance": 7, "buffer": 2}` | 大きさが変わってバッファを捨てるとき |
| `frame.ready` | `{"instance": 7, "buffer": 2, "damage": [[0, 0, 1920, 64], [300, 400, 200, 120]]}` | 描けたとき（`damage` は変わった範囲 `[x, y, 幅, 高さ]`。空なら全体） |
| `cursor` | `{"instance": 7, "shape": "text"}` | マウスの形が変わったとき（`default`・`pointer`・`text`・`wait`・`crosshair`・`move`・`ew-resize`・`ns-resize`・`not-allowed` など） |
| `ime.state` | `{"instance": 7, "enabled": true, "rect": [300, 412, 2, 18]}` | 文字を打てる所にカーソルが入った・出たとき。`rect` は変換の候補の窓を出す位置 |
| `a11y.update` | `{"instance": 7, "root": 1, "focus": 42, "nodes": [{"id": 42, "role": "button", "name": "送信", "bounds": [10, 10, 80, 24], "children": []}]}` | 読み上げ用の木が変わったとき（AccessKit の形に寄せる案） |
| `status` | `{"instance": 7, "text": "example.com を読み込み中"}` | 枠の題の横に添える文（ホストが描く。長さに上限） |
| `context.menu` | `{"instance": 7, "x": 120, "y": 48, "items": [{"command": 100, "label": "戻る", "enabled": true}, {"separator": true}]}` | ページで右クリックされたとき。ホストがメニューを描き、`context.select` か `context.cancel` で答える |
| `view.title` | `{"instance": 7, "title": "天気 - Yahoo!検索"}` | その画面の名前が変わったとき。ホストは画面のタブの名前に使う（長さに上限） |

- プラグインから、画面を開く・前に出す・大きさを変えるメッセージは出せない。画面が開くのは、人が開いたときか、人が承認した道具の呼び出しの結果のときだけ（候補 9）。
- CEF の `<select>` などのポップアップは、プラグインが同じ絵の中に合成する（ホストの外に窓を出させない、案）。
- ホストは、同じ画面の開いた 1 枚ごと（`instance`）にタブを描く。名前は `view.title`、来るまでは説明書の `title`。「＋」は `args` なしの `view.open`、タブの × は `view.close`。タブの列の「⋯」には、説明書の `menus` のうち `place` が `view/<画面の id>/title` の命令を出す（候補 11）。タブの中身（ブラウザーなら戻る・進む・更新・アドレス欄）はプラグインが描く（VS Code の簡易ブラウザーと同じ分け方。2026-12-18 のユーザーの選択「タブは本体、中はプラグイン」、`docs/evidence/browser-basics.md`）。
- 右クリックのメニューは、ホストが自分の部品で描く（`context.menu`）。開発者ツール（F12、メニューの「検証」）だけは、CEF が別のウィンドウで開く（2026-12-18 のユーザーの選択）。
- 読み上げ：プラグインから来た木を、Slint が使う AccessKit の木に足す公開の API があるかは未確認（`panel-plugins.md`）。
- 日本語入力：Slint から変換中の文字を受け取り、外部の絵の上で候補の窓の位置を指定できるかは未確認（`panel-plugins.md`）。

### 5.6 フレームの流れ

1. ホスト：`view.open`。
2. プラグイン：`buffer.add` を 2〜3 回。描いて `frame.ready`。
3. ホスト：共有メモリから Slint の画像に写して貼り、`frame.release`。
4. 大きさが変わったら、ホスト：`view.resize`。プラグイン：古いバッファを `buffer.remove` し、新しいものを `buffer.add`。
5. 返されていないバッファがないときは、プラグインは描くのを待つ（次の `frame.release` まで）。

### 5.7 承認の画面は、いつもホストがプラグインの領域の外に描く

- 承認、MCP の入力のお願い、プラグインの導入と更新の確認、秘密の値の入力は、すべてホストが描く。描く場所は、どのプラグインの画面（`html`・`frames`）とも重ならない所。
- それらが出ている間、ホストはプラグインの画面への入力を止め（`paused`）、キーの行き先をホストの枠に移す。
- プラグインの画面の枠（題名・アイコン・閉じるボタン・置き場所の切り替え・「エージェントが操作中」の帯）はホストが描き、プラグインはその内側だけを埋める。
- プラグインの画面は、ホストの枠やポップアップより手前に出ない。`frames` はテクスチャとして貼るので、ネイティブの子ウィンドウのように手前に出る問題（Slint issue #3930・#4640）は起きない（`panel-plugins.md`）。
- この決まりは、`frames` が承認画面そっくりの絵を描けることへの抑え方（候補 9）。根拠の状態は `UNSUPPORTED_APPROVED` の画面の一部として扱うが、この決まりそのものは人に確かめていない（未決の質問 Q8）。

## 6. 導入から削除まで

### 6.1 導入

1. カタログ（別のリポジトリ）を git で取る。プラグインは固定した 40 桁のコミット SHA で取り、`binaries` があれば OS に合うアーカイブを取って sha256 を確かめる。一致しなければ止める。
2. 取った中身を `~/.inocode/plugins/previews/<カタログ>-<名前>/` に置く（今の `plugin_install` と同じ）。
3. 人に見せる（中身の事前表示）：
   - 名前・版・カタログ・コミット SHA・アーカイブの sha256。
   - 権限の一覧（`browser`・`provider`・`hooks` は目立たせる）。
   - MCP サーバーごとの起動する命令と引数、サンドボックスの外で動くこと、つなぐ先のホスト、求める環境変数の名前（今と同じ）。
   - 画面・命令・キー・割り込みの一覧。
   - スキルの中に実行できるファイルがあること。
   - OS の閉じ込めがない環境では、権限の宣言を強制できないこと。
4. 人が承認したら、見せたその中身をそのまま `~/.inocode/plugins/installed/<カタログ>/<名前>/` に入れる（取り直さない、今と同じ）。承認の内容を `consent.json` に残す（候補 18）。
5. モデルが頼んだ導入（`plugin_install`）は、承認の要らない `full` モード以外は必ず人に聞く（今と同じ）。人が画面から頼んだ導入（`plugins/install`）でも、inocode のプラグインは中身の事前表示を出す（案。今の `plugins/install` は承認を聞かない。未決の質問 Q10）。

### 6.2 起動

- 候補 7 の `activation` で決まった時に、1 プラグイン 1 プロセス（候補 8）で起動する。
- 起動したら、MCP の `server/discover`（古い版は `initialize`）で通信の版を確かめ、`frames` の画面があれば横の通り道の `hello` を待つ（待ち時間の上限は未決）。
- 道具の一覧を取り、`consent.json` のハッシュと比べる。違えば道具を出さず、承認の取り直しを人に頼む（候補 18）。

### 6.3 落ちたとき

- プラグインのプロセスが落ちても、inocode 本体は落ちない。
- 待っていた道具の呼び出しは、エラーの結果（「プラグインが止まった」）を返す。
- 開いていた画面は、ホストが「止まりました」と再起動のボタンを枠の中に描く。共有メモリのバッファは捨てる。
- 自動の再起動は、間をあけて数回まで（回数と間は未決）。上限を超えたら、人が押すまで起動しない。
- 落ちた記録（終わりの番号、標準エラー出力の最後の部分）は `/mcp` と設定画面に出す。

### 6.4 更新

- カタログを取り直し、SHA が変わっていれば更新がある。
- 新しい中身を中身の事前表示の場所に置き、`consent.json` と比べる（候補 18）。権限が広がった、割り込み・命令・スキル・MCP サーバーの起動の仕方・道具の説明文・`ui://` の中身が変わったときは、人に差分を見せて承認を取り直す。承認されるまでは古い版のまま。
- 入れ替えは今と同じく、新しい中身をすべて用意してから、古いものを脇に移して置き換え、失敗したら戻す。
- 動いているプロセスは、画面を閉じてから止めて起動し直す（開いている画面の扱いは未決）。

### 6.5 無効化と削除

- 無効化と有効化は今と同じ（`disabled.json`、`plugins/enable`・`plugins/disable`）。無効にしたら、プロセスを止め、画面を閉じる。
- 削除は、プロセスを止め、画面を閉じ、入れたフォルダと `consent.json` を消す。データのフォルダ（`${PLUGIN_DATA}`）と、OS の保管場所の秘密の値を消すかどうかは未決（未決の質問 Q11）。

## 7. 互換

### 7.1 版

- 説明書の `apiVersion`（整数）は、この説明書と横の通り道の取り決めの版。ホストは対応する範囲を持ち、範囲外なら導入を断る。
- `engines.inocode` は、プラグインが求める inocode の最小の版（範囲の書き方は semver の範囲、案）。満たさなければ導入を断り、その理由を見せる。
- 通信（MCP）の版は、起動のたびに `server/discover` で確かめる（今の MCP の受け口のまま）。
- 古い `apiVersion` の取り決めを、ホストがどこまで残すかは未決（Zed がホストの版と API の版の対応表を持ち、古い取り決めを残している例、公式）。

### 7.2 Claude Code・Codex のプラグインの読み込み

- 今の読み込みは変えない。`.claude-plugin/plugin.json`・`.codex-plugin/plugin.json` を持つプラグインは、今と同じく次のものだけを使う：
  - スキル（`skills/<名前>/SKILL.md`、または plugin.json の `skills`）。
  - MCP サーバー（`.mcp.json`、または plugin.json の `mcpServers`）。`plugin_<プラグイン>_<サーバー>` の名前、`${CLAUDE_PLUGIN_ROOT}`・`${PLUGIN_ROOT}`、`pluginVariables` の扱いも今と同じ。
- 今と同じく使わないもの：コマンド（`commands/*.md`）、フック、エージェント定義、Codex の `.app.json`、アカウント側のストア。これらを使うかは、この文書とは別に決める。
- 導入の承認と中身の事前表示、無効化・削除（`plugin-mechanism.md`、`plugin-management.md`）もそのまま。
- 1 つのリポジトリに `.inocode-plugin/plugin.json` と `.claude-plugin/plugin.json` の両方があるときは、inocode の説明書を読む（案）。inocode の説明書の `skills`・`mcpServers` が無いときに Claude の側を読むかは未決（未決の質問 Q12）。
- Claude Code・Codex のプラグインには、画面・命令・割り込み・設定の宣言はない（inocode の形では）ので、それらは足されない。

## 8. 未決の質問

どれも人が決めることです。2026-12-01 にすべて答えをもらいました（各行の「決定」と、冒頭の「人が決めたこと」）。

| # | 質問 | 選択肢 |
|---|---|---|
| Q1 | 説明書の置き場所と名前 | (a) `.inocode-plugin/plugin.json`（Claude・Codex と並ぶ形）、(b) リポジトリの直下の `inocode-plugin.json`、(c) Claude の `.claude-plugin/plugin.json` に inocode 用の欄を足す **決定：(a)。** |
| Q2 | inocode のプラグインのカタログの形 | (a) Claude Code の `marketplace.json` と同じ形、(b) Codex の `.agents/plugins/marketplace.json` と同じ形、(c) inocode 独自の形 **決定：(a)。** |
| Q3 | `html` の画面を誰が描くか | (a) すべての OS で CEF のプラグインに描かせ、`frames` として受け取る、(b) OS のシステムのウェブビュー（Wayland では使えない）、(c) GUI に CEF を組み込む **決定：(a)。** |
| Q4 | CEF のような大きな実行ファイルの配り方 | (a) OS ごとのアーカイブを sha256 で固定して取る、(b) 導入時に人の PC でソースから作る、(c) inocode 本体と一緒に配る **決定：(a)。** |
| Q5 | 起動の時期（候補 7） | (a) 使われたときだけ起動し、道具の一覧は前回の写しを見せる、(b) スレッドの始まりにすべて起動する（今の MCP と同じ）、(c) プラグインごとに説明書で選ばせる **決定：(a)。** |
| Q6 | 権限の宣言（候補 15）を入れるか、どこまで強制するか | (a) 宣言と、ホストが握る通り道での強制だけ、(b) (a) に加えて OS の閉じ込めを macOS と Linux だけで足す、(c) 入れない（導入時の承認だけ） **決定：(a)。** |
| Q7 | `frames` の通り道を GUI とどうつなぐか、遠隔の GUI でどうするか | (a) サーバーが中継し、同じ PC の GUI だけ共有メモリを直接開く、遠隔では `frames` を出さない、(b) GUI とプラグインを直接つなぐ、(c) 遠隔の GUI には圧縮した絵を送る **決定：(c)。AV1 などで圧縮。** |
| Q8 | 承認の画面をいつもプラグインの領域の外にホストが描き、その間プラグインの画面への入力を止める決まりを入れるか | (a) 入れる、(b) 入れず、承認の枠の見た目を変えるだけにする **決定：(a)。** |
| Q9 | `html` の画面にカメラ・マイク・位置・クリップボードの書き込みを許すか | (a) 許さない、(b) 説明書で宣言し、使うときに人に聞く、(c) 宣言だけで許す **決定：(b)。** |
| Q10 | 人が画面から頼んだ導入でも、中身の事前表示と承認を出すか | (a) inocode のプラグインでは出す、(b) 今と同じく出さない、(c) Claude・Codex のプラグインも含めて出す **決定：(a)。** |
| Q11 | 削除のときにデータのフォルダと秘密の値を消すか | (a) 消す、(b) 残す、(c) 削除のときに人に聞く **決定：(c)。** |
| Q12 | inocode と Claude の説明書が両方あるとき | (a) inocode の説明書だけ読む、(b) inocode の説明書に無い `skills`・`mcpServers` を Claude の側から足す **決定：(a)。** |
| Q13 | 候補ごとに、作るかどうか | 候補 1（説明文のハッシュでの承認し直し）、4（秘密を求める頼みへの注意）、5（実行ファイルの表示）、6、7、8、10（テーマの追加）、11、12、13、14、15、16、17（固定・名前の確認）、18、常駐の処理、`frames` での結果の見せ方。それぞれ (a) 作る、(b) 作らない、(c) 後で決める **決定：上の「人が決めたこと」のとおり。** |
| Q14 | プラグインの割り込み（候補 13）を作るなら、何を許すか | (a) 止める・知らせるだけ、(b) (a) に加えて人が承認したときだけ書き換え、(c) 人が設定するフックと同じ（許可も出せる） **決定：(a)。** |
| Q15 | ブラウザーのプラグインの抑え方 | 専用のプロファイル、ページの文章への印、開いてよいサイトの制限、スクリプト実行・フォーム送信・ファイル取得・Network の書き換え・クッキーを読むことの承認制。それぞれ (a) 入れる、(b) 入れない、(c) 設定で選べる **決定：すべて入れる。サイトは禁止の一覧で、聞くかは承認モードで変える。** |
| Q16 | DevTools の道具の名前 | (a) chrome-devtools-mcp に揃える（足りない Debugger などは inocode が名前を付ける）、(b) inocode 独自の名前 **決定：(a)。** |
| Q17 | プラグインのフックの時間の上限 | (a) 10 秒、(b) 人が設定するフックと同じ 60 秒、(c) 説明書で宣言させ、上限を設ける **決定：(a)。** |
| Q18 | 落ちたときの自動の再起動 | (a) 間をあけて 3 回まで、(b) しない（人が押す）、(c) 回数を設定で選べる **決定：(a)。** |
