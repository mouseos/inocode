# 別のモデルでやり直す

- **対象と範囲：** 最後の返事を会話から外し、同じ依頼を、選んだ別のモデルに 1 回だけ答えさせる操作。
- **関連コード：** `core/src/lib.rs`（`begin_again`、`take_last_turn`、`Claim.once`）、`core/src/turn.rs`（`Prompt.again`、`Models.once`）、`core/src/commands.rs`（`/retry`）、`server/src/lib.rs`（`run_turn`）、`gui/src/chat_actions.rs`（`retry`）、`gui/ui/model_field.slint`（`RetryButton`）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`
  - ユーザーの言葉：「inocodeではこういったものも断らないように作る」。返事ごとのボタンと `/retry 〈モデル〉` の案に対して「足す」（2026-12-31）。
  - 論文は調べていない。

## 動作

- CUI：`/retry provider/model`、または今のプロバイダーのモデル名だけ。コンボの名前も使える。モデルを書かない `/retry` は、会話のモデルにもう一度答えさせる。
- GUI：最後の返事の下、「再生成」の隣の「別のモデルで」。モデルの一覧から選ぶと、すぐ送る。「再生成」は、モデルを書かない `/retry` を送る。
- 外すのは、人が最後に送ったメッセージと、それより後のすべて。ツールの呼び出しと結果も外れる。同じメッセージを、文・画像・添付の内容・返信の引用ごと、そのまま送り直す。言い換えも、断られたことの説明も足さない。
- 選んだモデルが答えるのは、そのターンだけ。次のターンは会話のモデルに戻る。選んだモデルがサービス側に拒否されても、会話のモデルは変わらない。
- 断りかどうかは人が決める。文だけの断りを自動で見分けることはしない（[refusal-fallback.md](refusal-fallback.md)）。
- 次のときは何も外さずに断る：会話に人のメッセージが無い（`nothing_to_retry`）、ターンの実行中（`turn_running`）、チャットの制限の外のモデル（`model_not_allowed`）、画像を読めないと分かっているモデルに画像つきのメッセージ（`invalid_params`）、モデルを用意できない。

## 限界

- 外した返事は元に戻せない。モデル名の打ち間違いのように、送ってから失敗したときも戻らない。人のメッセージは残るので、もう一度 `/retry` できる。
- 外したターンが変えたファイルは、変わったまま残る。戻すのは「巻き戻し」の役目（[thread-rewind.md](thread-rewind.md)）。
- 選んだモデルも断ることがある。

## 検証

- `server/tests/turn_tcp.rs` の `retry_has_another_model_answer_the_last_message_once_without_the_answer_taken_back`：画像と返信の引用を含めて同じメッセージが届くこと、外した返事が次のどの要求にも入らないこと、2 回続けてやり直せること、モデルを書かないと会話のモデルが同じメッセージに答えること、次のターンで元のモデルに戻ること。
- `server/tests/combos_tcp.rs` の `a_limited_thread_sends_nothing_to_other_models`：制限の外のモデルではやり直せないこと。
- GUI：本物の `inocode-server` につなぎ、ボタンとモデルの一覧の表示、返事が外れて人のメッセージが残ること、選んだモデルへ送られることを確かめた（2026-12-31）。`claude-haiku-5-5` で 1 回やり直し、元の返事がその答えに置き換わり、会話のモデルの設定は変わらなかった。
