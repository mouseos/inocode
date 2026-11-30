# 断られたターンを代わりのモデルで答える

- **対象と範囲：** 提供元のモデルが安全の判定でターンを断ったとき（誤った断りを含む）、(1) 断りを見分け、(2) 断られた出力を以後の要求から外し、(3) そのターンを `settings.json` の `roles.refused` に優先順で書いた代わりのモデルで答える。代わりのモデルに渡すのは、古い道具の出力を伏せた履歴（圧縮済みのスレッドでは、要約と最近の部分がもともとそうなっている）。次のターンは元のモデルに戻る。同じスレッドで続けて断られたら（既定 2 回）、そのスレッドは代わりのモデルに留まる。
  - 作らないもの：同じ提供元の判定を、言い換え・分割・符号化などですり抜けること（提供元の規約に反し、断られが重なるとアカウントの警告や停止につながる）。
- **関連コード：** `core/src/llm.rs`（断りの見分け）、`core/src/conversation.rs`（`StopReason::Refused` を送らない）、`core/src/turn.rs`（代わりのモデルへの切り替えと、渡す履歴）、`core/src/settings.rs`（`roles.refused`）、`core/src/lib.rs`（代わりのモデルの用意と、留まる切り替え）。
- **根拠の状態：** 部分ごと。
  - 断りの見分け方と、断られた出力を送らないこと：公式の仕様（下記）。機能の有効性の研究ではない。
  - 代わりのモデルに減らした履歴を渡すこと：一部に研究あり（査読前を含む。下記）。
  - 断られたターンを別のモデルに回すと完走が増えること、1 ターンだけ答えて元に戻す形、「続けて断られたら留まる」、代わりのモデルの選び方、伏せる境目の 10：UNSUPPORTED_APPROVED（研究なし）。
- **ユーザーの承認：** 2026-11-30。断りでスレッドが応答しなくなる問題について、「断られたターンのみそのモデルに渡すのはどうだろうか？gpt→deepseek回答→gpt戻る。拒否履歴ない」「断りを履歴から外す」。渡す中身の質問で「要約＋最近で作る」、根拠のない部分の質問で「承認して作る」（`roles.refused` に優先順、留まるまでの既定 2 回）、戻り方の質問で「戻る。続くなら留まる」。
  - ユーザーの判断（研究ではない）：「gpt がやらないことは deepseek など中華がやってくれる。これは確かで根拠がある」。

## 公式の仕様（2026-11-30 に確認）

- Anthropic Messages：断りは HTTP 200 で `stop_reason: "refusal"`、`stop_details`（`category` は `cyber`・`bio`・`frontier_llm`・`reasoning_extraction`・`general_harms`・`null`）。「続ける前に会話の文脈を戻さなければならない。断りを引き起こしたターンを外すか言い換えるか、履歴を消す。戻さずに続けると断られ続ける」。途中までの出力は捨てる。手で代わりのモデルに切り替えるときは「元に戻さず代わりのモデルで続ける」よう勧める。出力の前の断りは `bio`・`frontier_llm`・`reasoning_extraction` だけ課金（2026-09 時点）。
  - https://platform.claude.com/docs/en/test-and-evaluate/strengthen-guardrails/handle-streaming-refusals
  - https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback
- OpenAI Responses：内容の部品 `{type: "refusal"}`（流れでは `response.refusal.delta`）、`status: "incomplete"` と `incomplete_details.reason: "content_filter"`。サイバーの保護による止め方は、ヘルプでは「cyber_policy などの API のエラー」とだけ書かれ、形は OpenAI の Codex のソースから：HTTP 400 のエラー `code: "cyber_policy"`、または流れの `response.failed` の `response.error.code: "cyber_policy"`（`bio_policy` も同じ）。
  - https://help.openai.com/en/articles/20001326
  - https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/api_bridge.rs 、 https://github.com/openai/codex/blob/main/codex-rs/codex-api/src/sse/responses.rs
  - https://github.com/openai/openai-python/blob/main/src/openai/types/responses/response.py
- Chat Completions（OpenAI・DeepSeek）：`finish_reason: "content_filter"`、`message.refusal`。
  - https://api-docs.deepseek.com/api/create-chat-completion
- キャッシュ（代わりのモデルへの寄り道の費用）：どの提供元も前から一致した部分だけが当たる。DeepSeek はディスクのキャッシュで数時間から数日残り、当たりは外れの約 2〜3% の値段。OpenAI は自動で 1,024 トークンから、保持は数分から 24 時間。
  - https://api-docs.deepseek.com/guides/kv_cache 、 https://developers.openai.com/api/docs/guides/prompt-caching

## 研究

- 渡す履歴を減らすこと：
  - Ganz ら「The Handoff Tax: Continuing Non-Native Trajectories in LLM Agents」arXiv 2608.24358（2026、査読前）。SWE-bench Verified で途中から別のモデルに引き継ぐとき、全履歴の代わりに前のモデルの要約を渡すと、上のモデルへの引き継ぎで Claude 69.2%→71.8%（費用 $1.61→$0.75）、GPT 67.5%→68.8%（$0.36→$0.27）。下のモデルへはほぼ同じ。何も渡さないと下がる。限界：各 1 回、2 組、引き継いだモデルが最後までやる（1 ターンで戻らない）、費用はドル。https://arxiv.org/abs/2608.24358
  - Lindenbauer ら「The Complexity Trap」arXiv 2508.21433（NeurIPS 2025 の DL4C ワークショップ）。SWE-bench Verified で、10 ターンより古い道具の出力を置き換えるだけで、モデルの要約と同じくらいの解決率を約半分の費用で（例：53.4%・$1.29→54.8%・$0.61）。思考ありの Gemini 2.5 Flash では下がった。同じモデルのまま。https://arxiv.org/abs/2508.21433
  - Kang ら「ACON」ICML 2026（PMLR 306、査読あり）：道具の出力と履歴を圧縮し、最大のトークンを 26〜54% 減らして成績をほぼ保つ。同じモデルのまま。https://proceedings.mlr.press/v306/kang26b.html
  - 限界：どれも「1 ターンだけ別のモデルが答えて戻る」形ではない。Khraishi ら arXiv 2603.03111（査読前）は、最後の 1 ターンだけ別のモデルが全履歴で答えても結果が -8〜+13 点動くとした（減らした履歴は試していない）。
- 誤った断りがあること（回す価値の前提。回すと完走が増えることは示していない）：Röttger ら「XSTest」NAACL 2024、DOI 10.18653/v1/2024.naacl-long.301。Cui ら「OR-Bench」ICML 2025（PMLR 267）。

## 実装の選択

- 渡す履歴：このターンより前の履歴は、最近の 10 回の答えより古い道具の出力を短い置き換えにする（Complexity Trap の 10）。あなたの発言、モデルの答えと呼び出しはそのまま。このターンの中のものはそのまま。ターンの間は置き換えを動かさない（代わりのモデルのキャッシュが毎回崩れないように。`observation-masking.md` で、要求ごとに伏せ直すとキャッシュが崩れて費用が増えた）。新しい要約は作らない（その分の費用がかかり、Handoff Tax では引き継ぐ側が書く要約は前のモデルの要約より弱かった）。
- 断られた出力：保存はするが（画面で断られたと分かるように）、どのモデルにも送らない。

## 検証

- `core/src/llm.rs` の `refusals_are_told_apart_in_every_format`：Anthropic の `stop_reason: "refusal"`、Chat の `finish_reason: "content_filter"` と `delta.refusal`（後の `stop` でも断りのまま）、Responses の `response.refusal.delta` と `incomplete_details.reason: "content_filter"` が断りになり、ふつうの終わりは断りにならない。`response.failed` の `cyber_policy` が断りの誤り、ほかの誤りは今まで通り。
- `core/src/conversation.rs` の送らない答えの試験に `Refused` を足した。
- `core/src/turn.rs` の `a_model_answering_a_refused_turn_gets_the_recent_outputs_and_the_refusals_are_counted`：最近の 10 回の答えより古い道具の出力だけが伏せられ、10 回以下なら何も変わらない。続けて断られたターンの数え方。
- `core/src/settings.rs`：`roles.refused.models` の知らないプロバイダーが誤りになる。
- `server/tests/turn_tcp.rs` の `a_refused_turn_is_answered_by_the_model_for_refusals_and_the_thread_goes_back`（模擬サーバー）：断られたターンを代わりのモデルが答え、次のターンは元のモデルに戻る。2 回続けて断られると、その次のターンから代わりのモデルになる。断りの文はどの要求にも送られない。断られた発言は代わりのモデルに届き、その答えは元のモデルに届く。
- 未検証：実際の提供元での断り（模擬サーバーでの形だけ確かめる）、費用の実測（本物のモデルでの実行は承認が要る）、戻ったあとに元のモデルが断る割合。
