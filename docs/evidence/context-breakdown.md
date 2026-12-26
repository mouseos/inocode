# スレッドのコンテキストの内訳

- **対象と範囲：** 要求 `thread/context {thread_id}`。そのスレッドで次に送る要求が、コンテキストの何をどれだけ使うかを、種類ごとに返す。送信はしない。画面（GUI）と CUI の表示はここでは作っていない。
- **答えの形：**
  - `model`、`window`（上限。分からなければ `null`）、`used`（`parts` の合計）、`percent`（上限に対する百分率）、`free`（空き）。`window` が `null` なら、`percent` と `free` も `null`。
  - `compact_at`：自動で圧縮を始める量（上限の 80 %）。`compaction.auto` が `false` のとき、失敗が続いて自動の圧縮が止まっているとき、上限が分からないときは `null`。
  - `parts`：`{kind, tokens, percent}` の並び。

    | `kind` | 中身 |
    |---|---|
    | `system_prompt` | システムプロンプトのうち、`AGENTS.md` を除いた分 |
    | `tools` | 組み込みの道具の定義 |
    | `mcp_tools` | 今送る MCP の道具の定義。`tool_search` と、MCP のリソースを読む道具も含む |
    | `memory` | プロジェクトの `AGENTS.md` |
    | `skills` | スキルの一覧 |
    | `messages` | 会話の履歴。圧縮の要約と画像を含む |
    | `state` | 毎回最後に付ける状態の文（時刻・git・計画・教訓など）のうち、スキルを除いた分 |

  - `deferred`：`{count, tokens}`。`tool_search` で探すまで送らない MCP の道具。`used` には入れない。
  - `estimated`：いつも `true`。`rate`：割合の出どころ。`measured` か `assumed`。
- **数え方：** 次に送る中身のバイト数を種類ごとに数え、1 トークンあたりのバイト数で割る。自動の圧縮の判定と同じ数え方。
  - 割合は、このスレッドの最後の要求で測ったもの（プロバイダーが知らせた入力 ÷ 送ったバイト数）を使う。
  - サーバーを起動してからまだ測っていなければ、保存してある最後の要求の入力と、最後の答えより前の履歴から求める。モデルを替えた後や、最後のメッセージがモデルの答えでないときは使わない。
  - どちらも無ければ 1 トークン 3 バイトとみなし、`rate` を `assumed` にする。
- **限界：**
  - 1 つの割合を全部の種類に使う。日本語と JSON では実際の割合が違うので、合計より、種類ごとの値の方がずれやすい。
  - 教訓は人の指示に合わせて選ぶので、次の指示を書く前の値とは変わりうる。
  - メンバーのスレッドで道具を絞っていても、全部の道具を数える。
  - MCP のサーバーが起動していなければ、`/mcp` の一覧と同じように、この要求で起動する。
- **関連ソースコード：** `core/src/turn.rs`（`context`・`Thread::skills`・`Thread::compacts_itself`）、`core/src/compaction.rs`（`threshold`・`request_bytes`）、`core/src/mcp/mod.rs`（`offered_and_deferred`）、`core/src/usage_log.rs`（`last_turn_input`）、`core/src/lib.rs`（`Core::thread_context`）、`server/src/lib.rs`（`screen_request`）。
- **根拠の状態：** UNSUPPORTED_APPROVED。画面に出す数を返すだけで、効き目を示す研究は調べていない。
- **ユーザーの承認：** 2026-12-23、プラグイン開発のセッションを通して届いた依頼。ユーザーの言葉は「claude codeのようなこんな感じのコンテキスト表示できる？」。本体側に頼むと決めたことも、そのセッションからの伝言で、このリポジトリの作業者は直接聞いていない。
  - 種類の分け方の案は、依頼に書かれていたもの。`state`、`rate`、`percent`、`deferred.tokens` を加えたことと、保存した記録から割合を求めることは、作業者（Claude）が決めた。

## 実測（2026-12-23）

手元の会話のデータベースのコピーで、過去の要求 1 回ずつの時点まで履歴を戻して `thread/context` を呼び、プロバイダーが知らせた入力（`usage` の `context_used` と同じ値）と比べた。モデルへの送信はしていない。モデルは GLM・Beam・Nemotron・Claude・GPT。

| 割合 | 件数 | ずれの中央値 | 90 % が収まる範囲 | 最小〜最大 |
|---|---|---|---|---|
| 直前の要求で測ったもの | 52 | 1.5 % | 6.8 % | −22.4 %〜+14.5 % |
| 3 バイトとみなす | 75 | 17.4 % | 44.7 % | −57.0 %〜−1.5 % |

- 「直前の要求で測ったもの」は、1 つ前の要求の割合を使って次の要求の入力を当てた結果を、上の値から計算したもの。
- 今の版のシステムプロンプトと道具で数え直した。当時の MCP の道具・スキルは入っていないので、「3 バイトとみなす」のずれには、その分も含まれる。
- モデルの指定が無いスレッド 6 本と、記録の数が合わないスレッド 1 本は除いた。

## 検証

- テストで確かめたこと：
  - `server/tests/compaction_tcp.rs` の `the_context_is_told_by_kind_and_follows_the_measured_input`：合計が `parts` の和で、知らせた入力との差が 5 % 未満。自動の圧縮を切ると `compact_at` が `null`。サーバーを起動し直しても `measured` で、値がほぼ同じ。
  - `server/tests/turn_tcp.rs` の `the_context_tells_the_mcp_tools_sent_from_those_left_to_the_search`：道具が 120 個の MCP サーバーで、`deferred.count` が 120、`mcp_tools` は `tool_search` の分だけ。無いスレッドは誤りになる。
- 確かめていないこと：本物のモデルに送った直後の値との差（DeepAI のサインインが切れていて、送れなかった）。圧縮した後の値。
