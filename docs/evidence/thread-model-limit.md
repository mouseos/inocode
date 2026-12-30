# チャットごとに使ってよいモデルを限る

- **対象と範囲：** チャットごとに、使ってよいプロバイダーとモデルを決め、それ以外へは会話を送らない仕組み。
- **関連コード：** `core/src/lib.rs`（`ThreadChoice.allowed_models`、`Allowed`、`Choice::refuses`、`client`、`helper_client`、`set_thread_settings`）、`core/src/company.rs`、`core/src/machines.rs`、`core/src/commands.rs`（`/only`）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`
  - ユーザーの言葉：「案件ごとの送信先の制限＝ちゃっとごとに使ってモデルの指定だよな。実装して。」「こんなもんの実装に研究調べる必要ないだろ」
  - 論文は調べていない。

## 動作

- `thread/settings` の `allowed_models`：`[{"provider": …, "model": …}]`。`model` を省くとそのプロバイダーの全モデル。`null` は制限なし。空の一覧と、設定にないプロバイダーは `invalid_params`。ターンの実行中は変えられない（`turn_running`）。
- CUI：`/only provider/model,provider`、`/only off`。
- 制限の外のモデルへは、会話のモデル、コンボの切り替え先、拒否されたときの引き継ぎ先、承認の判定・要約・探索・ゴールの確認・同僚の各役、チームのメンバーのどれとしても送らない。会話のモデルが制限の外なら、ターンは `model_not_allowed` で始まらない。
- チャットを分けたとき、作業を任せた子のチャットにも、同じ制限が付く。
- 制限のあるチャットでは、ほかの PC に作業を任せる `pc_task` を断る。相手の PC が自分のモデルを選ぶため。

## 限界

- 制限するのはモデルへの送信だけ。`fetch`、検索、音声の文字起こし、翻訳、MCP サーバーへ送るものは対象外。

## 検証

- `server/tests/combos_tcp.rs` の `a_limited_thread_sends_nothing_to_other_models`、`server/tests/settings_tcp.rs`。
