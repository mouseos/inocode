# SSD への書き込みを減らす（調査と案）

- **対象と範囲：** inocode が SSD に書く量を減らす仕組みの調査と案。どの案も実装しない。
- **きっかけ：** 2026-12-16。
  - ターン前の写しで C: がいっぱいになった。
  - ユーザーが「codexやclaudeのせいでssd壊れたって報告が多い」と言い、「ssd摩耗を減らす仕組みを考えたり調べたりして」と指示した。
  - ターン前の写しは、同じ日に Claude Code と同じ形に変えた（`file-snapshots.md`）。
- **根拠の状態：** 案 1 はユーザーの判断でやらない。案 2〜4 は、下の「コードを読んだ結果」により実装しない（2026-12-16、ユーザーの指示「意味があると判断したもの実装して」に対し、作業者が意味のあるものは無いと判断した）。

## ほかのツールで報告された大量書き込み（2026-12-16、調査用のエージェントが読んで報告。作業者は一次資料を直接読んでいない）

| 出典 | 何が書いていたか | 量（測り方） | 状況 |
|---|---|---|---|
| openai/codex#28224 | TRACE のログを SQLite に入れ、同じトランザクションで古い行を消す | 21 日で 37 TB（報告者の実測）。年 640 TB は外挿 | 修正の PR がマージ済み、閉じた |
| openai/codex#32496 | `models_cache.json`（約 270 KB）などを、小さな変化ごとに丸ごと書き直す | 約 24.9 GB／週（`fs_usage` の実測） | 未修正 |
| anthropics/claude-code#16093 | `~/.claude/debug/` に、遅いログ書き込みそのものを記録し続けた | 7 日で約 42 GB（ファイルの分析） | 公式の対応なし |
| anthropics/claude-code#10505 | 16 MB の `~/.claude.json` を何度も丸ごと書き直す | 約 1.2 TB（ログの行数からの推計） | 公式の対応なし |
| anthropics/claude-code#10107 | file-history が自分の状態ファイルを写し続けた | 容量 約 300 GB（書き込み量ではない） | 重複として閉じた |
| anthropics/claude-code#14634 | `~/.claude.json`（約 104 KB）を 1 秒に約 1.5 回書き直す | ログの数え上げ | 未修正 |
| anthropics/claude-code#110631 | 22 時間で 557 GB | — | 報告者が撤回（テストのプロセスの分だった） |

共通する原因：
- 細かいログを既定で保存する。
- 挿入と削除を同時に回す。
- 小さな変化のたびにファイル全体を書き直す。
- 自分の書き込みをまた記録する輪ができる。
- 上限の無いキャッシュや履歴。

## 研究と公式の資料

- He ほか「The Unwritten Contract of Solid State Drives」EuroSys 2017、DOI 10.1145/3064176.3064187（査読付き）。
  - 書き込みの局所性や、寿命の近いデータをまとめることが、SSD の中のデータの移動（GC）を減らす。
  - SQLite の WAL は局所性が良い。
  - 限界：シミュレータでの解析。実機の内部は公開されていない。
- Jeong ほか「I/O Stack Optimization for Smartphones」USENIX ATC 2013（査読付き）。
  - ext4 が SQLite のジャーナルをさらにジャーナルする無駄を示した。ジャーナルの方式の中で WAL が最もよかった。
  - 限界：2013 年の Android（eMMC）での性能の測定。
- Mohan ほか「Analyzing IO Amplification in Linux File Systems」arXiv:1707.08514（プレプリント、査読前）。
  - 4 KB を追記して fsync するたびに、ext4 で約 6 倍を書く。rename 1 回でも、ファイルシステムの管理情報を書く。
  - 限界：Linux のファイルシステムでの測定。Windows の NTFS は測っていない。
- Schroeder ほか「Flash Reliability in Production」FAST 2016（査読付き）。
  - Google の運用データ。摩耗によるエラーの増え方は、通説より緩やか。
  - 限界：データセンター向けの SSD で、消費者向けとは条件が違う。
- SQLite 公式（wal.html、pragma.html）。
  - WAL は fsync が少なく、書き込みが順に並ぶ。
  - チェックポイントで、WAL の中身を本体にもう一度書く。
- 内容が同じなら書かない、まとめて書く、同じ中身を 1 つにまとめる。この 3 つの効果を示す査読付きの研究は、見つからなかった。

## inocode の今（2026-12-16、作業者がコードを読んで確かめた分）

- store は `journal_mode = WAL`、`synchronous = NORMAL`（`core/src/store.rs`）。
- メッセージは、ストリームの細切れごとではなく、まとまったメッセージごとに保存する（`turn.rs` の `store.append`）。
- モデルの一覧のキャッシュ（`core/src/catalog.rs`）は、期限が切れて取り直したときだけ書く。
- 確かめていないこと：
  - inocode-server が 1 日に書く量（実測していない）。

## コードを読んだ結果（2026-12-16、作業者が確かめた分）

- 細かいログ：既定では保存しない。
  - GUI のログは、環境変数 `INOCODE_GUI_RPC_LOG`、`INOCODE_GUI_STEP_LOG` を設定したときだけ書く（`gui/src/client/notify.rs`、`gui/src/client/session.rs`、`gui/src/models_enrich.rs`、`gui/src/snapshot.rs`）。
  - inocode-server は、ログをファイルに書く仕組みを持っていない（`tracing_subscriber` などは使っていない）。
  - store の `requests` 表は、モデルへの要求 1 回につき数値の 1 行で、要求や応答の本文は入れない。
  - バックグラウンドのシェルの出力（`inocode.files/logs/job-*.log`）は、コマンドの出力そのもの。モデルが後で読むので、既定で捨てることはできない。
- 内容が変わらないファイルの書き直し：小さな変化のたびに書き直す箇所は見つからなかった。
  - `auth.json`（`core/src/secrets.rs`）は、トークンの更新、鍵の追加・削除、保存先の移し替えのときだけ書く。
  - `settings.json`（`core/src/settings.rs` の `update`）は、設定を変える操作のときだけ書く。ログインのあとの `add_signed_in` は、変化が無くても書き直すが、ログインのときだけで回数が少ない。
  - GUI の設定（`gui/src/gui_prefs.rs`）は、利用者の操作のときだけ書く。
  - 2026-12-16 時点の `C:\Users\yuuma\.inocode` の大きさ：`inocode.db` 約 6.1 MB、`inocode.db-wal` 約 2.8 MB、`auth.json` 354 バイト、`settings.json` 178 バイト。
- WAL の大きさの上限（`journal_size_limit`）：ディスクを占める量を減らす設定で、書く量は減らない。WAL は、チェックポイントのあと同じファイルを先頭から上書きして使い回すため。摩耗への対策にはならない。

## 案（どれも実装しない）

1. 実測：inocode-server の書き込み量（Windows の `WriteTransferCount`）を 1 日分測り、多い所から直す。ユーザーの判断（2026-12-16）：本格的な開発の段階ではないので、やらない。
2. 内容が変わらないファイルは書かない（`auth.json`、`settings.json`、キャッシュ）。研究の根拠は無く、ほかのツールの不具合報告から考えた案。対象になる、何度も書き直す箇所が無いので実装しない。
3. 細かいログを既定で保存しない。保存するログに上限を付ける。根拠は Codex の修正の実測（研究ではない）。既定で保存する細かいログが無いので実装しない。
4. WAL の大きさに上限を付ける（`journal_size_limit`）。書く量は減らず、摩耗の対策ではないので実装しない。
