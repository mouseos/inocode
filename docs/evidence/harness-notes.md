# ハーネスが毎回付ける状態の発言を、利用者の発言と分ける

- **対象と範囲：**
  - 要求ごとに会話の後ろに付ける状態の発言（時刻、題名、git、目標、計画、ジョブ、教訓、スキル、MCP の問題、約束、返事の言語）の見せ方。
  - 中身（何を入れるか）は変えない。中身ごとの根拠は `environment-context.md`・`git-context.md`・`promise-list.md` などにある。
- **きっかけ：**
  - 2026-12-04〜05 の実測（`memory-integration.md` の「見せ方の実測」）で、モデルが状態の発言を利用者の指示と受け取り、要求のたびに `git status` などを実行していた。課題には git は要らない。
  - モデルの思考の例："since that system note came in the user's turn and I should act on it"、"the note asked for that"（three_hop-07・10）。
  - ユーザーの指示（2026-12-05）：「問題を直して。それと起こりうる問題も事前に対策して精度大幅向上して。ベンチはしらせて」。
- **関連ソースコード：**
  - `core/src/turn.rs`：`STATE_TAG`、`STATE_GUIDE`、`system_prompt`、`Thread::state`
  - `core/src/git.rs`：git の行の文
- **根拠の状態：** UNSUPPORTED_APPROVED（間接の根拠のみ。論文は査読前）。上の 2026-12-05 の指示による。

## 変えたこと

1. **git の行の命令をやめる。**
   - 旧：「… Run git yourself for the current state and the file names.」は命令文で、毎回の要求に付いていた。
   - 新：「… It may have changed since; run git only when the task needs the current state or the file names.」
2. **状態の発言を `<inocode-state>` の印で囲む。**
   - 中身は利用者の役割（user）の発言として送るので、印がないと利用者の新しい発言と区別がつかない。
3. **システムプロンプトに読み方を書く。**
   - 印の中はハーネスが毎回書くもので、利用者の新しい発言ではない。
   - 目標・スキル・返事の言語・利用者の約束は、従う指示。
   - 時刻・git・計画・ジョブ・教訓・MCP は背景。課題に要るときだけ使い、確かめたり話題にしたりしない。
   - 約束と目標まで「背景」にすると、守るべき指示が弱まる。そのため、指示と背景を名指しで分けた。

## 起こりうる問題への対策

- **MCP の問題の行。** つながらない MCP サーバーの行も毎回付く。実測の返事では、使っていない MCP の 401 を毎回話題にしていた。3 の「背景、話題にしない」で扱う。
- **教訓の行。** 「Lessons from earlier work that may apply」も同じ発言に入る。利用者の主張と見て確かめ直すのを防ぐため、2・3 の印と読み方を適用する。
- **ジョブの行。** 終わったジョブの行に「call job with its id for the output」とある。これは出力を見る方法の説明で、要るときだけ使えばよい。3 の背景に入れた。

## 資料

- **Hines et al., "Defending Against Indirect Prompt Injection Attacks With Spotlighting", arXiv 2403.14720, 2024（査読前）。**
  - 入力のうち指示でない部分に印を付け、その意味をシステムプロンプトで説明する方法。
  - 要旨の結果：攻撃の成功率が 50% 超から 2% 未満に下がった。課題の出来への影響は「最小」（要旨に数値なし）。GPT 系のモデル。
  - 当てはまる点：印のない文の中の命令を、モデルが従うべき指示と取り違える問題。本件は攻撃ではなくハーネス自身の文の取り違え。
  - 限界：査読前。モデルは GPT 系。攻撃の文を対象にしており、作業の効率は測っていない。
- **Claude Code 2.1.181 の実装（`refs/claude-2.1.181/bundle-slice.js`）。**
  - ハーネスが足す文を `<system-reminder>` で囲む。
  - 記憶から引いた文には、システムプロンプトで「背景の情報で、利用者の直接の指示ではない」と書いている。
  - 他の道具の作りで、効果の根拠ではない。
- **プロジェクト内の実測（`memory-integration.md` の「見せ方の実測」）。**
  - 渡す答えに印・出所・システムプロンプトの説明を付けると、確かめ直しが中央値 3 回から 1 回に減った（15 問、p = 0.017）。
  - 状態の発言そのものには印を付けていない条件だった。

## 検証

- 単体テスト：git の行の文（`git.rs` の試験）、システムプロンプトが読み方の文と印を含むこと（`the_tool_guide_names_every_tool_of_the_harness`）。
- TCP テスト：状態の発言が印で囲まれ、中身は従来どおりであること（`turn_tcp.rs` の `after_the_time`）。
- 効果：下の「実測」。

## 実測

未記入（測定中）。
