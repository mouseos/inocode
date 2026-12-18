# 動作を変えないリファクタリング（量を減らす・速くする）

- **対象と範囲：** core・server・gui のコードを、動作を変えずに短くする、または速くする。公開の型・関数の形、JSON の出力、画面の表示、エラーの扱いは変えない。
- **ユーザーの指示（2026-12-18）：** 「コードの動作を変えずに量減らしたり高速化できないかのリファクタリングを行うこと。リファクタリングで機能を損なうことは禁止。競技プログラミングの知識やりふぁくらリング手法を収集してから行うこと。スキルがあれば最適なものをgiithubから探して入れること。」「私に問うことなく進めなさい。」
- **根拠の状態：** 動作を変えない整理は AGENTS.md の「機械的な保守」にあたる。下の研究は、やり方と危険の根拠として集めた（作業者の調査、2026-12-18）。アルゴリズムを入れ替えるもの（線形の探索を表引きに替えるなど）は、同じ結果になることをテストで確かめた場合だけ行う。新しい依存（rustc-hash など）は入れない。

## 集めた根拠

- **リファクタリングの危険：** Bavota ほか「When Does a Refactoring Induce Bugs?」SCAM 2012（DOI 10.1109/SCAM.2012.20）は、Java の 3 システムの 15,008 件のリファクタリングのうち約 15% が不具合を生んだ変更に結びついたと報告した。クラス階層の移動が最も危なかった。Di Penta ほか ESEC/FSE 2020（DOI 10.1145/3368089.3409695）が 103 システムで再現した。限界：Java。
- **量は減るとは限らない：** Kim・Zimmermann・Nagappan「An Empirical Study of Refactoring Challenges and Benefits at Microsoft」IEEE TSE 2014（DOI 10.1109/TSE.2014.2318734）では、多くリファクタリングされたモジュールは依存と複雑さが減ったが、大きさは増えた。限界：1 社の相関の研究。
- **小さく分ける：** Murphy-Hill・Parnin・Black、IEEE TSE 2012（DOI 10.1109/TSE.2011.41）は、リファクタリングと他の変更が混ざることが多いと報告した。ここから「整理だけの小さな変更を、それぞれ確かめる」方針を取る（推論）。
- **Rust 特有：** Thy ほか「Adventure of a Lifetime: Extract Method Refactoring for Rust」OOPSLA 2023（DOI 10.1145/3622821）は、所有権と寿命のため Rust の関数の切り出しは自明でないと示した。
- **自動の道具も動作を変えうる：** Daniel ほか FSE 2007（DOI 10.1145/1287624.1287651）、Soares ほか IEEE TSE 2013（DOI 10.1109/TSE.2012.19）。`cargo clippy --fix` の「機械的に適用可」はコンパイルが通るという意味で、動作が同じという保証ではない（https://doc.rust-lang.org/cargo/commands/cargo-fix.html ）。
- **遅さの多くはループ：** Jin ほか PLDI 2012（DOI 10.1145/2254064.2254075）、Nistor ほか「Toddler」ICSE 2013（DOI 10.1109/ICSE.2013.6606602）。後者では性能の不具合の約 90% がループにかかわり、50% 超が二重以上のループだった。限界：C/C++/Java。Rust の研究は見つからなかった。
- **競技プログラミングの手法：** Laaksonen『Competitive Programmer's Handbook』（https://cses.fi/book/book.pdf ）と CP-Algorithms（https://cp-algorithms.com/ ）。
  - ループの中の線形の探索を表引き（HashMap・HashSet）にする（4.2–4.3 章）。
  - ソートして二分探索する（3 章）。
  - 累積和（9 章）。
  - 早く抜ける・枝刈り（5.4 章）。
  - 同じ計算をループの外へ出す・覚えておく（7 章）。
  - 「コードを短くする」型の書き方（1.4 章のマクロなど）は保守性を下げるので使わない。
- **Rust の手引き：** The Rust Performance Book（https://nnethercote.github.io/perf-book/ ）。
  - 割り当てを減らす（`with_capacity`、不要な `clone`・`format!`・`collect` をやめる）。
  - `filter_map`、`extend` を使う。
- **clippy：** `complexity` と `perf` の群を候補にする。`pedantic`・`nursery` は一件ずつ判断する。`restriction` は全体では使わない（https://doc.rust-lang.org/clippy/usage.html ）。

## 動作が変わる落とし穴（守ること）

- HashMap・HashSet の並び順。BTreeMap に替えると順が変わる。順が JSON や画面に出る所では替えない。
- `sort_unstable` は同じ値の順を保たない。
- 値が捨てられる順（ロック、ファイル、送信口）。
- 条件をまとめる、ループを `any`・`find` に替えると、副作用のある呼び出しの回数が変わる。
- 浮動小数の足し算の順。
- `unwrap`・添字・`as` を別の書き方に替えると、失敗の仕方が変わる。
- `cfg` で外れるコード（他の OS 向け）は、ここではコンパイルもテストもされない。

## スキル

- GitHub から探した（作業者の調査、2026-12-18）。anthropics/skills、obra/superpowers、travisvn/awesome-claude-skills にはリファクタリングのスキルがなかった。
- 入れたもの：nwiizo/cargo-coupling の `.agents/skills/refactor/SKILL.md`（MIT、Markdown だけで実行するスクリプトはない）。Rust 向けで、動作を保つこと（公開の形と出力を保つ、古いコードで通るテストを先に書く）を明記している唯一のものだった。`~/.claude/skills/rust-refactor/` に、ライセンスと出典を付けて置いた。
- 入れなかったもの：actionbook/rust-skills（ライセンスがなく、ほぼ毎回の入力でシェルを動かすフックを足す）。

## 確かめ方

- 変更ごとに `cargo check`。最後に core・server・desktop の全テストと `git diff --check`。
- 速さの主張は、測ったものだけ書く。測っていないものは「計算量の改善（未計測）」と書く。

## 行ったこと（2026-12-19）

- 3 つの作業者（エージェント）が、重ならないファイルを受け持った。①`core/src/turn.rs`・`pool.rs`・`conversation.rs`・`store.rs`、②`core/src/llm.rs`・`mcp/mod.rs`・`mcp/connection.rs`・`connectors.rs`・`commands.rs`・`company.rs`、③`gui/src/`（`client/ino_rpc.rs`・`settings_plugins.rs` を除く）と `server/src/lib.rs`。他の人の未コミットの変更があるファイルには触れていない。
- 変更の種類：同じ処理の重複を 1 つの関数にまとめた、不要な複製（clone・collect・format!）をやめた、ループの中の線形の探索を HashMap・HashSet にした（サイドバーの子セッション、フォルダーの組分け、モデル一覧の重複の確認、差分のコメント行）、並べ替えの鍵を比べるたびに計算していたのを 1 回にした、受け取ったフレームを 1 回でまとめて捨てる、使われていない関数（`sandbox_label`）を消した。並び順・送る JSON・エラーの文言・副作用の順は変えていない。
- 行数（`git diff --numstat` の合計）：① 追加 196・削除 216、② 追加 145・削除 161、③ 追加 189・削除 196。合わせて 43 行減った。速さは測っていない（割り当てと複製が減ったことはコードで確かめただけ）。
- 確かめたこと：`cargo test`（core 510 件、desktop 151 件、server 274 件と 5 件）がすべて通った。`git diff --check` も問題なし。作業者の変更のうち、並びが変わりうるもの（`pool.rs` の `eligible`、`store.rs` の関連の計算、GUI のサイドバーの親子の並び、フレームの切り出しと長さ）は、作業を指示した側でも差分を読んで同じ結果になることを確かめた。本物のサーバーにつないだ GUI で、スレッドを開いて、サイドバー・会話の履歴・モデル名が出ることを画面写しで見た。
- 見送ったもの（危ない、または得が小さい）：BM25 の数え方の変更、モデル一覧の作り直しの回数を減らすこと（他のファイルの関数の形を変える必要がある）、小文字にする比較の書き換え（ギリシャ文字の語末のシグマで結果が変わる）、`core/src/sse.rs` などの受け持ち外のファイル。
