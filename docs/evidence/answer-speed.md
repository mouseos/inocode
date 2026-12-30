# 回答ごとのトークン数と速度（tok/s）

- **対象と範囲：** 会話の各回答の下に、その回答を書いた要求の出力トークン数と速度（1 秒あたりの出力トークン）を出す（例「81 トークン · 45 tok/s」）。実行中の回答にも、開き直した会話の過去の回答にも出す。CUI（`inocode-server run`）は、出す回答のあとに同じ形の 1 行を標準エラーに書く。
  - 範囲外：道具を呼ぶだけで文章のない回答（下に出す文章がない）、ほかの用途（`explore`・`colleague`・題名など）の要求。
- **関連コード：**
  - サーバー：`core/src/usage_log.rs`（`answer_requests`、`speed`）、`core/src/lib.rs`（`Core::answer_stats`）、`server/src/lib.rs`（`thread/read` の各メッセージに `answer: {output, tokensPerSecond}`）。
  - GUI：`gui/src/client/ino.rs`（`usage` 知らせの `purpose: "turn"` を覚え、次の回答のメッセージで `Event::AnswerStats`。`history` は `answer` を回答の最後の文章の行に付ける）、`gui/src/events.rs`、`gui/src/metrics.rs`（`answer_label`）、`gui/ui/state.slint`（`Message.stats`）、`gui/ui/home.slint`。
  - CUI：`server/src/run.rs`（`answer_stats`）。
- **根拠の状態：** UNSUPPORTED_APPROVED（機能の有効性を示す研究は確かめていない）。
- **ユーザーの判断（2026-12-15）：** 「tok/sがメッセージごとに欲しい」。表示の範囲は「過去の回答も含め全部」、根拠なしでの実装を承認。

## 実装での判断（推測やこちらの選択を含む）

- 速度の計算は、モデルの一覧の実測と同じ `usage_log::speed`：出力トークン数 ÷ 要求全体の時間。出力トークンには画面に出ない思考の分も入り、その時間は最初の文章が出る前にあるため、最初の文章からの時間では割らない（2026-12-22 の実測：DeepAI の `gpt-6-luna` は 924 トークンに 40.7 秒かかり約 23 tok/s だが、最初の文章からで割ると 2,640 tok/s になった）。接続と待ち時間も含むので、短い回答ほど遅めに出る。ターンの合計の行も、終わったら同じ計算にする。実行中は、届いた文章から見積もった速さに「~」を付ける。実行中の表示はサーバーが `usage` 知らせで送る `output_per_second`（同じ計算）。
- 要求の記録（表 `requests`）はメッセージと結び付いていない（ターンの終わりにまとめて書かれる）。そこで、回答が保存された時刻の前で、その前のメッセージが保存された後に送られた、同じ会話の `turn` の要求のうち最後のものを、その回答を書いた要求とする。ターンの中では「要求を送る → 答えを受け取る → 道具を実行 → 回答と道具の結果を保存 → 次の要求を送る」の順なので、この区間には 1 つの答えの要求だけが入る（失敗してやり直した要求があれば最後のもの）。データベースの形は変えないので、この機能より前の会話にも出る。
- 要求が見つからない回答（記録の前の会話、ログに書けなかったターン、別の会話から分けたもの）には何も出さない。
- 実行中のターンの合計（「N トークン · X tok/s」の 1 行）は、回答ごとの数字がまだない間だけ、流れてくる回答の下に出す。

## 検証

- 単体テスト：`core/src/usage_log.rs` の `each_answer_finds_the_request_that_wrote_it`（失敗した要求の後の要求を選ぶ、要求のない回答は何もない）。
- 本物のサーバーでの確認（2026-12-15、DeepAI の無料モデル GLM 5.3 Flash）：
  - GUI で 2 往復させ、各回答の下に「89 トークン · 254 tok/s」「83 トークン · 200 tok/s」が出た（実行中の回答）。
  - この機能より前の会話（Claude Haiku 5.5 の「おはよう」）を開き直し、回答の下に「81 トークン · 228 tok/s」が出た（`thread/read` の `answer`）。
  - CUI `inocode-server run --thread 22 "次に7から9まで数えて"`：回答「7, 8, 9」のあとに「(8 トークン · 21 tok/s)」。
- GUI の単体テスト：`cargo test -p inocode-desktop` 139 件成功、2 件無視。CUI：`cargo test -p inocode-server --bin inocode-server` 4 件成功。
- 速度の計算を要求全体の時間に変えたあと、実際の記録の写しを新しいサーバーで読んだ（2026-12-22）：81,000 tok/s と出ていた回答が 59 tok/s、`gpt-6-luna`（DeepAI）の中央値が 1,859 から 24 tok/s になった。
