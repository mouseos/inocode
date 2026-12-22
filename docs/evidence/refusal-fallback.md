# 断られたターンを代わりのモデルで答える

- **対象と範囲：** 提供元のモデルが安全の判定でターンを断ったとき（誤った断りを含む）、(1) 断りを見分け、(2) 断られた出力を以後の要求から外し、(3) そのターンを `settings.json` の `roles.refused` に優先順で書いた代わりのモデルで答える。代わりのモデルに渡すのは、古い道具の出力を伏せた履歴（圧縮済みのスレッドでは、要約と最近の部分がもともとそうなっている）。次のターンは元のモデルに戻り、(4) 断ったモデルに送る履歴では、断られたターンを短い覚え書きに置き換える。そのあとも同じモデルがまた断るか、アカウントに数えられる止め方をされたら、そのスレッドは代わりのモデルに留まる。
  - 作らないもの：同じ提供元の判定を、言い換え・分割・符号化などですり抜けること（提供元の規約に反し、断られが重なるとアカウントの警告や停止につながる）。
- **関連コード：** `core/src/llm.rs`（断りの見分け、同じサインインかどうか）、`core/src/refused.rs`（断られたターンの範囲と覚え書き）、`core/src/conversation.rs`（`StopReason::Refused` を送らない）、`core/src/turn.rs`（代わりのモデルへの切り替えと、渡す履歴）、`core/src/settings.rs`（`roles.refused`）、`core/src/lib.rs`（代わりのモデルの用意、スレッドごとの選択、留まる切り替え）、`core/src/commands.rs`（`/refused`、`/roles refused`）、`gui/src/settings_roles.rs`（既定の選択）、`gui/src/refused_model.rs` と `gui/ui/pickers.slint`（チャットごとの選択）。
- **根拠の状態：** 部分ごと。
  - 断りの見分け方と、断られた出力を送らないこと：公式の仕様（下記）。機能の有効性の研究ではない。
  - 代わりのモデルに減らした履歴を渡すこと：一部に研究あり（査読前を含む。下記）。
  - 断られたターンを別のモデルに回すと完走が増えること、1 ターンだけ答えて元に戻す形、「続けて断られたら留まる」、代わりのモデルの選び方、伏せる境目の 10：UNSUPPORTED_APPROVED（研究なし）。
- **ユーザーの承認：** 2026-11-30。断りでスレッドが応答しなくなる問題について、「断られたターンのみそのモデルに渡すのはどうだろうか？gpt→deepseek回答→gpt戻る。拒否履歴ない」「断りを履歴から外す」。渡す中身の質問で「要約＋最近で作る」、根拠のない部分の質問で「承認して作る」（`roles.refused` に優先順、留まるまでの既定 2 回）、戻り方の質問で「戻る。続くなら留まる」。
  - 2026-12-22。「推奨でつくって」。下の「検討」の案 1〜3 を作るかの問いへの答え。案 4（回数を数えて画面に出す）は問いに含めておらず、未承認。
  - 2026-12-22。代わりのモデルを GUI の設定画面で選べるようにするかの問いに、「設定ではデフォルトを、チャット画面でもチャットごとに選べるほうがいい」。設定の既定と、チャットごとの選択の承認（UNSUPPORTED_APPROVED、研究なし）。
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
- 断られたターンの置き換え（案 1、UNSUPPORTED_APPROVED）：
  - 範囲は、あなたの発言（返信の引用があればそれも）から次の発言の前まで。道具の実行中に送った追加の発言も同じターンに含める。
  - 断ったモデル（形式とモデル名の組）にだけ効く。どのモデルも答えなかったターンも置き換える。
  - 保存した履歴から毎回求めるので、再起動・圧縮のあとも効く。圧縮で残る発言の原文も置き換わる。
  - 元のモデルのスレッドを圧縮するときの要約にも、そのターンは入らない。そのため、圧縮のあとに代わりのモデルが受け取る要約にも入らない（原文は `recall` で読める）。
  - 覚え書きのファイル名は、成功した `edit`・`edits`・`write` の呼び出しから取る。`shell` で変えたファイルは分からない。
- 留まる条件（案 2、UNSUPPORTED_APPROVED）：置き換えたターンがあるモデルがまた断ったら 1 回で留まる。間に答えたターンがあっても同じ。`stay_after` を書いたスレッドは、今まで通り続いた回数で決める。
- アカウントに数えられる止め方（案 3、UNSUPPORTED_APPROVED）：`cyber_policy`・`bio_policy`・`misalignment_policy_violation`。サインインの種類と接続先が同じ代わりのモデルは飛ばし、答えたモデルに 1 回で留まる。代わりのモデルが 1 つも無ければ移る先が無いので、スレッドは元のモデルのまま（断られたターンは置き換わる）。人が手で GPT に戻すことは止めない。
- 代わりのモデルの選び方（UNSUPPORTED_APPROVED）：
  - 既定は `roles.refused`。GUI の設定の「役割ごとのモデル」と `/roles refused 〈モデル〉` で選ぶ。どちらも 1 つを選び、`stay_after` は残す。2 つ以上の優先順は `settings.json` に書く（画面には順に並べて出す）。
  - チャットごとの選択は、そのスレッドの設定 `refused`（`thread/settings`）。無ければ既定に従い、既定を変えると付いてくる。空の一覧は「使わない」。GUI はモデルの一覧の下の「断られたとき」、CUI は `/refused 〈モデル〉`・`/refused none`・`/refused default`。次のターンから効く。分岐したスレッドには引き継ぐ。
  - このターンをもう断ったモデル（同じサインインの同じモデル）には聞かない。会話のモデルと同じものが選ばれていても、同じ要求を送り直さないため。
  - スレッドが選んだ代わりのモデルのプロバイダーは、会話のモデルのプロバイダーと同じく、使っているスレッドがある間は消せない。
- 対象外：承認の審査（`auto` モード）とゴールの判定には、置き換えない履歴を渡す。審査では、断られたターンに書かれた禁止や制限が見えなくなると、許してはいけない呼び出しを通しかねないため。

## 検証

- `core/src/llm.rs` の `refusals_are_told_apart_in_every_format`：Anthropic の `stop_reason: "refusal"`、Chat の `finish_reason: "content_filter"` と `delta.refusal`（後の `stop` でも断りのまま）、Responses の `response.refusal.delta` と `incomplete_details.reason: "content_filter"` が断りになり、ふつうの終わりは断りにならない。`response.failed` の `cyber_policy` が断りの誤り、ほかの誤りは今まで通り。
- `core/src/conversation.rs` の送らない答えの試験に `Refused` を足した。
- `core/src/turn.rs` の `a_model_answering_a_refused_turn_gets_the_recent_outputs_and_the_refusals_are_counted`：最近の 10 回の答えより古い道具の出力だけが伏せられ、10 回以下なら何も変わらない。続けて断られたターンの数え方。
- `core/src/settings.rs`：`roles.refused.models` の知らないプロバイダーが誤りになる。
- `server/tests/turn_tcp.rs`（模擬サーバー）：
  - `a_refused_turn_is_answered_by_the_model_for_refusals_and_the_thread_goes_back`：断られたターンを代わりのモデルが答え、次のターンは元のモデルに戻る。元のモデルへの要求には、断られた発言も代わりの答えも入らず、覚え書きが入る。もう一度断られると留まり、代わりのモデルには全部届く。断りの文はどの要求にも送られない。
  - `a_set_number_of_refused_turns_in_a_row_decides_when_the_thread_stays`：`stay_after: 3` なら 3 回続いたときに留まる。
  - `an_account_block_asks_no_other_model_of_the_account_and_leaves_the_model`：`cyber_policy` のあと、同じサインインの代わりのモデルには聞かず、別のプロバイダーのモデルが答えて留まる。
  - `a_thread_chooses_its_own_model_for_refused_turns`：スレッドの選択が既定に優先し、「使わない」なら断られたとしてターンが終わり、既定に戻すと既定のモデルが答える。断った会話のモデルが一覧にあっても、もう一度は聞かない。知らないプロバイダーは誤りになる。
- GUI の選択：`gui/src/settings_roles.rs` と `gui/src/refused_model.rs` の試験（今の値の見つけ方、一覧に無いものと 2 つ以上のときの表示、既定・使わない・選んだモデルの区別）。本物の `inocode-server` につないだ GUI で、設定画面とチャットの両方から選んだモデルが保存されて画面に出ることと、CUI の `/refused` で読み書きできることを確かめた（2026-12-22。モデルへの送信はしていない）。
- `core/src/refused.rs`：ターンの範囲、変えたファイルの名前（失敗した編集は入らない）、途中で止めたターンの次のターンを巻き込まないこと、圧縮のあとも置き換わること。
- 画面の文：GUI の `a_refused_turn_tells_who_answered_and_whether_the_thread_moved`、CUI の `a_refused_turn_tells_who_answers_and_whether_the_thread_stays`。本物の GUI での表示は、実際の断りが要るため未確認。
- 未検証：実際の提供元での断り（模擬サーバーでの形だけ確かめる）、費用の実測（本物のモデルでの実行は承認が要る）、戻ったあとに元のモデルが断る割合。

## 検討：断りが続く原因と、断りを「なかったこと」にする方法（2026-12-22。案 1〜3 は UNSUPPORTED_APPROVED、案 4 は UNSUPPORTED_PENDING）

- **きっかけ（ユーザーの指示）：** 「拒否履歴が１回でも残ると拒否続き。拒否履歴なかったことにはできるのか？これも私寝ている間に検討しておいて」。調べて案を出すまでの記録。実装は上の「実装の選択」。
- **調べた時点で残っていたもの（コードで確認）：** 断られた答えは送っていない（`conversation.rs`）。ただし、断りのきっかけになったあなたの発言と、代わりのモデルの答え、そのターンの道具の呼び出しと出力は、元のモデルに戻ったあとも毎回送っている（`turn.rs` の `Refusal`、`server/tests/turn_tcp.rs` の試験も「断られた発言は代わりのモデルに届き、その答えは元のモデルに届く」を確かめている）。
- **Anthropic の公式の扱い（2026-12-22 に再確認。ページに更新日の表示なし）：** 流れの途中の断りでは「断られたターンを履歴から外す」とし、見本のコードは断りのあと最後の発言（きっかけになった利用者の発言）を `messages.pop()` で取り除く。外さないと「そのターンが履歴にある間、同じモデルへの以後の要求は断られ続ける」。API はアカウント側に断りの記録を持つとは書いていない（残るのは送る履歴だけ）。代わりのモデルに切り替えたあとは「以後のターンも答えたモデルに送る」よう勧め、元に戻すことは書いていない。断りもレート制限には数える。
  - https://platform.claude.com/docs/en/test-and-evaluate/strengthen-guardrails/handle-streaming-refusals
  - https://platform.claude.com/docs/en/build-with-claude/refusals-and-fallback/pricing
- **OpenAI の公式の扱い（2026-12-22 に確認）：** `store: false` で `previous_response_id` を使わなければ、会話は提供元に残らない（inocode はこの形）。ただし `cyber_policy` の止めは会話でなくアカウント（組織、または `safety_identifier` を送れば利用者ごと）に対して働き、警告ののち、続けば一定期間（多くは 7 日）使えなくなることがある。誤りだと思うときは、サポートへの連絡、異議申し立て、または Trusted Access for Cyber（個人は https://chatgpt.com/cyber ）を申し込む。inocode 側の操作では消せない。履歴から外すことについての公式の指示は見つからなかった。
  - https://developers.openai.com/api/docs/guides/safety-checks/cybersecurity.md 、 https://developers.openai.com/api/docs/guides/safety-checks.md 、 https://learn.chatgpt.com/docs/cyber-safety
  - Codex の利用者の報告（公式の回答なし）：openai/codex#68502 は「新しい会話にしても直らなかった」、#69416 は 1 つのスレッドで 5 ターン続けて `cyber_policy`。会話の外（アカウント側）にも状態がある可能性を示すが、確かではない。
- **結論：**
  - Claude：断りが続く主な原因は、きっかけの発言を送り続けていることだと考えられる（公式の記述に合う。inocode での実測はまだない）。元のモデルに送る履歴からそのターンを外せば、公式の言う「なかったこと」にできる。
  - GPT：同じく外すことはできるが、アカウント側の止めは消せない。断られた要求を送り直し続けると、警告や利用停止に近づく恐れがある（公式の段階的な処置の記述から）。
- **案（研究の裏付けなし。1〜3 は承認済み、4 は未承認）：**
  1. 元のモデルに戻るとき、断られたターン（きっかけの発言、代わりのモデルの答え、そのターンの道具の呼び出しと出力）を元のモデルに送る履歴から外し、「このターンは別のモデルが扱った」と、変えたファイルの名前だけを書いた短い覚え書きに置き換える。画面と保存には残す。代わりのモデルには今まで通り全部送る。外した位置より前はそのままなので、元のモデルのキャッシュはそこまで当たる。代償：元のモデルはそのターンの中身（やり取りや道具の結果）を知らない。
  2. 1 に加え、外したあとも元のモデルがまた断ったら、きっかけがもっと前（たとえば前に読んだファイルの中身）にあるとみなして、そのスレッドは代わりのモデルに留める（今の「続けて断られたら留まる」をこの場合に使う）。
  3. GPT の `cyber_policy` / `bio_policy` で断られたスレッドは、その後 GPT に戻さない（送り直しによるアカウントへの警告を避ける）。
  4. 断りの記録（モデル、種類、スレッド）を数えて画面に出す（公式は、断りがエラー率に入らないので別に数えるよう勧めている）。
- **検証方法：** 模擬サーバーで、戻ったあとの元のモデルへの要求に、きっかけの発言と代わりのモデルの答えが入らず覚え書きだけが入ることを確かめる。実際の断りの再現は、提供元の判定をわざと起こすことになり規約上の問題があるため行わず、普段の利用で断りが続く回数が減るかを記録で見る。
