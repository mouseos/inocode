# GUI の画面とプロトコルの対応

GUI が今のプロトコルで何をどこまで作れるか、何が足りないかを、画面ごとにまとめる。画面の骨組みは調査報告（`reports/多機能GUIのUI UX設計.md`。コミットしていない作業用の報告）の結論に沿う：配置を固定し、すべての操作を 1 つの命令の一覧からメニュー・ショートカット・コマンドパレットで呼べるようにし、状態をいつも見せ、確認より取り消しを使う。画面の分け方は案で、まだ決めていない。

- 記号：○ 今のメソッドと出来事で作れる。△ スラッシュコマンド（`command/run`）を通せば作れるが、決まった形の答えがない。× 足りない。
- 出来事：ターンの流れ（`turn/start` の流れの `started`・`delta`・`thinking`・`message`・`elicitation`・`answered`・`mcp_progress`・`mcp_log`・`estimate`・`usage`・`shell_started`・`helper`・`delegated`・`compaction_*`・`hook`・`title`・`title_proposed`・`diff`・`plan_mode`・`completed`・`length`・`interrupted`・`failed`）と、`thread/subscribe` のスレッドの出来事（ターンの始まりと終わり、巻き戻し、状態、待ち行列、変更：作成・削除・アーカイブ・題、ジョブ）。

## 骨組み

| 場所 | 中身 | 主なメソッド・出来事 | 状況 |
| --- | --- | --- | --- |
| 左のサイドバー | グループ・プロジェクト・スレッドの木、検索、アーカイブ | `thread/list`・`groups/*`・`projects/group`・`thread/group`・`thread/search`・`thread/archive`・`thread/unarchive`・`thread/titles/subscribe`・スレッドの変更の出来事 | ○ |
| 中央：会話 | 発言・答え・思考（と翻訳）・道具の呼び出しと結果・画像、続きの読み込み | `thread/read`（`before`・`limit`）・`thread/subscribe`・`turn/start` の流れ・`thinking_translation` | ○ |
| 中央：入力欄 | 送る・途中で足す・止める・横から聞く・添付・待ち行列・返信先 | `turn/start`（`attach`・`reply_to`・`mode`）・`turn/steer`・`turn/interrupt`・`thread/btw`・`thread/queue/*`・`files/search`（@ で選ぶ） | ○ |
| 中央：問い | 承認・計画・質問（ask）・MCP の聞き返し・プロジェクトの MCP・取り込みの抜き出し | `elicitation`（`mode`：`approval` の `tool` で種類が分かる）・`turn/answer` | ○ |
| 右の補助パネル | 計画・goal・約束・差分・ジョブの画面・ファイル | `goal/*`・`thread/diff`・`diff` の出来事・`thread/jobs/*`（`watch` で画面）・`fs/*`（`watch` で変更） | 計画と約束は △（`/plan`・`/promise`） |
| 下の状態の帯 | モデル・深さ・モード・サンドボックス・アカウントと残り・使った量・見積もり・遠隔操作 | `thread/settings`・`pool/status`・`accounts/list`・`usage`・`usage` と `estimate` の出来事・`settings/get`（`server`） | ○ |
| コマンドパレット | すべての操作とスラッシュコマンド、スキル、MCP のプロンプト | `commands/list`・`command/run` | ○（GUI の操作の登録は GUI 側で作る） |
| 通知の受け箱 | 待っている問い、委任の終わり、ほかのスレッドのターンの終わり | `thread/subscribe` の状態（待ち）・`delegated` の出来事・`thread/list` の状態 | 一部 ×（下の「足りないもの」） |

## 設定の画面（別のウィンドウか全面のページ）

| まとまり | 中身 | メソッド | 状況 |
| --- | --- | --- | --- |
| プロバイダーとアカウント | 追加・削除・ログイン・鍵・名前・一時停止・優先・使う | `providers/*`・`accounts/*`（`login/start`・`status`・`code`・`cancel`） | ○ |
| アカウントの束 | 振り分けの設定、待ちの解除、状況 | `pool/get`・`pool/set`・`pool/status`・`pool/reset_affinity`・`accounts/clear_cooldown` | ○ |
| モデル | 一覧、表示する・しない、カタログ、統計 | `models/list`・`models/catalog`・`models/visibility`・`stats/models` | ○ |
| 既定と役 | `default`・`roles`（審査・圧縮・探索・判定・同僚・断られたとき）・圧縮 | `settings/get`・`settings/set`（`default`・`roles`・`compaction`） | ○ |
| 許可の一覧 | 使ってよいモデル・リポジトリ | `allow/get`・`allow/set`・`allow/approve_repository` | ○ |
| 会社 | 社員の追加・変更・削除 | `members/*` | ○ |
| MCP | サーバーの一覧・サインイン・再起動、プロジェクトのサーバーの許可 | `mcp/login/*`・`mcp/logout`・`/mcp`・`/mcp restart` | 一覧と再起動は △、プロジェクトの許可は ×（ターンの中で聞くだけ） |
| プラグイン | 探す・入れる・消す・オンオフ | `plugins/*` | ○ |
| スキルとコマンド | 一覧 | `commands/list`・`/skills` | ○ |
| フック | 一覧・信頼 | `hooks/list`・`hooks/trust` | ○ |
| 翻訳 | 設定・翻訳のモデル | `settings/translation`・`translation/models*` | ○ |
| サーバーと遠隔操作 | ポート・サンドボックス・遠隔・パスワード・ストリームの待ち時間 | `settings/get`・`settings/set`（`server`） | ○ |
| 取り込み | 会話の履歴（チェックボックスで選ぶ・全部選ぶ）、MCP、プラグイン | `import/history/list`・`import/history` | 履歴は ○、MCP とプラグインは ×（CLI だけ） |

## そのほかの画面

| 画面 | 中身 | メソッド | 状況 |
| --- | --- | --- | --- |
| 教訓とルールの候補 | モデルが出した候補を確かめて採る・捨てる（抜き出したものも） | `/notes`・`/rules` | × 決まった形の一覧と採る・捨てるのメソッドがない |
| issue | ローカルの issue の一覧と状態 | `/issues` | △ |
| スレッドの操作 | 分ける・巻き戻す・名前・削除・書き出し・フォルダー・worktree | `thread/fork`・`thread/rewind`・`thread/rename`・`thread/delete`・`thread/export`・`thread/folder`・`thread/worktree` | ○ |
| 取り込んだスレッド | どこから来たか、抜き出すか | `thread/read` の `imported`・`thread/extract` | ○ |
| 断られたターン | 断ったモデルと答えたモデル | 警告の文だけ | × 決まった形の出来事がない |
| 初めての起動 | ログイン、既定のモデル、取り込みの案内 | `accounts/login/*`・`settings/set`・`import/history/list` | ○ |

## 足りないもの（GUI の前に作るか決める）

1. 教訓・ルールの候補の一覧と、採る・捨てるのメソッド（取り込みの抜き出しと lesson の道具の結果を人が確かめる場所）。
2. MCP の一覧（`/mcp` と同じ中身）と再起動、プロジェクトのサーバーの許可・取り消しのメソッド（今はターンの中の問いだけ）。
3. `import mcp`・`import plugins` のメソッド（今は CLI だけ。同じ名前のときに聞くところは、GUI では一覧で選ばせる形になる）。
4. 断られたターンの出来事（断ったモデル、理由、答えたモデル、留まったか）。今は警告の文だけ。
5. 後で動く仕事の終わりの知らせ（取り込みの抜き出しの終わり・失敗など）。今は標準エラーだけ。
6. 計画と約束の決まった形の読み出し（今は `/plan`・`/promise`）。

どれも新しい仕組みなので、作るなら機能ごとに根拠を調べて承認をもらう（`AGENTS.md` の 3）。
