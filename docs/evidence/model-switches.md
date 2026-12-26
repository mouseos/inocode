# Fast・Daybreak のスイッチと Claude の CVP のバッジ

- **対象と範囲：** スレッドごとの Fast（プロバイダの速い区分）と Daybreak（ChatGPT のサイバーのアクセスプログラム）のスイッチを、CUI（`/fast`、`/daybreak`）と GUI（モデル選択の右の列）に置き、本当にリクエストに乗せる。Claude のモデルに CVP（Cyber Verification Program）の状態のバッジを出す。
- **関連コード：**
  - `core/src/lib.rs`：`ThreadChoice` と `Choice` の `fast`・`daybreak`、`thread/settings` の真偽の項目、`Core::client` の `with_modes`。
  - `core/src/llm.rs`：`Modes`、`apply_modes`、`anthropic_betas`（`FAST_MODE_BETA`）、`cyber_program`、`claude_selector`・`claude_fast_of`・`claude_badges`、`CYBER_VERIFICATION`・`cvp_badge`。
  - `core/src/commands.rs`：`/fast`、`/daybreak`。
  - `server/src/lib.rs`：`models/list` の `speed_tiers`・`access_programs`。
  - `gui/src/client/ino.rs`（`Told` と `thread/settings` の `fast`・`daybreak`）、`gui/src/client/ino_rpc.rs`（`serviceTiers`・`availableAccessPrograms`・カタログの `badge`）、`gui/src/view.rs`・`gui/src/callbacks.rs`・`gui/src/state.rs`、`gui/ui/pickers.slint`（スイッチ、注記、バッジ）。
- **根拠の状態：** UNSUPPORTED_APPROVED。機能の有効性を示す研究は調べていない。ユーザーの指示（2026-12-18）：「寝るので機能不足であるclaudeのcvpかどうかのバッジ　codexのdaybreakスイッチ それぞれのfast modeスイッチも追加して」「私に問うことなく進めなさい」。
- **ユーザーの判断ではなく作業者が選んだこと（推測を含む）：**
  - スイッチはモデル選択の右の列の、推論の強さの下に置いた。これまでの「〇〇 Fast」「〇〇 Daybreak」の行は、スイッチと重なるので外した。
  - Fast をオンにしている間は、注記を出す。Claude は「サブスクの枠ではなく、利用クレジットから請求されます」（公式文書の記載による）、GPT は「利用枠の消費が増えます」。
  - モデルを替えたとき、そのモデルが Fast・Daybreak を持たなければスイッチを切る。
  - Daybreak のスイッチは、標準（`standard`）と Daybreak の両方を持つモデルにだけ出す。Daybreak だけのモデルは常に Daybreak で送る（Codex と同じ）。

## 公式の送り方（作業者の調査、2026-12-18）

- **Claude の Fast：** 本文に `speed: "fast"`。Claude Code 2.1.284 は、そのときベータ `fast-mode-2026-02-01` も付ける（文書では必須なのは Opus 5 だけ）。対象のモデルは、文書では Fable 5.2・Mythos 5.2・Opus 5.5（Opus 5 は研究プレビュー）。サブスクでは利用クレジットから請求され、プランの枠は使わない。出典：https://platform.claude.com/docs/en/build-with-claude/fast-mode 、https://code.claude.com/docs/en/fast-mode 、Claude Code の同梱 JS の文字列（`FUt=O("speed","fast-mode-2026-02-01")`）。
  - inocode は、Claude の `GET /api/model_selector/cc` の各モデルの `fast_mode`（`null`・`false` 以外）か、`capabilities` の `fast_mode` で、そのモデルに Fast があると判断する。値の形は確かめていない（実測 2026-11-21 では項目名だけを見た）。
  - Claude Code はアカウントで使えるかを `GET /api/claude_code_penguin_mode`（`enabled`、`disabled_reason`）で確かめているが、inocode はこれを使っていない。使えないアカウントでは API の断りがそのまま出る。
- **ChatGPT の Fast：** 本文に `service_tier: "priority"`。モデル一覧の `service_tiers` に `priority` があるか、`additional_speed_tiers` に `fast` があるモデルだけ。出典：openai/codex（commit 137c8858bf、2026-12-18）`protocol/src/config_types.rs:541-565`、`protocol/src/openai_models.rs:1250-1276`。Codex はさらに `x-codex-routing-hint` ヘッダを送るが、inocode は送っていない。
- **Daybreak：** Responses の本文に `access_programs: {"cyber": "standard" | "daybreak_blue" | "daybreak_red"}`。オンなら一覧にある `daybreak_blue`、次に `daybreak_red`。オフなら `standard` があればそれ、なければ送らない。一覧に何もなければ送らない。出典：openai/codex `codex-api/src/common.rs:113-131,438`、`protocol/src/openai_models/access_programs.rs:53-85`、`core/src/cyber_access_program.rs`。
  - inocode のモデル一覧の解析は、`daybreakBlue` と `daybreak_blue` の両方の書き方を受け付けて、送るときは `daybreak_blue` の形にする。
- **CVP：** 公式の Claude Code 2.1.284 に、CVP の登録状態を読む API や項目は見つからなかった。`/api/oauth/profile` と `/api/oauth/claude_cli/roles` で読んでいる項目にもない。
  - 分かっている情報源は 2 つ。
    - Claude Desktop のモデル選択のバッジ。サーバーが返すモデル一覧の `badge` に入っている（`docs/evidence/model-catalog.md` の「CVP の取り方」）。
    - Claude が断った応答の `stop_details.cyber_verification`（`{"type":"active","tier":"a"|"b"|"c"}` か `{"type":"inactive","reason":…}`）。
  - inocode は、一覧の `badge` があればそれを出す。なければ、この起動中に受けた断りの `cyber_verification` から「CVP: Defense Access」（c）、「CVP: Red Team Access」（b）、「CVP: Specialized Access」（a）を出す。inactive は理由ごとに「CVP: 組織は承認済み・役割なし」（`not_assigned_but_organization_approved`）、「CVP: 無効（保持がオフ）」（`retention_off`）、「CVP: 未登録」（`organization_not_approved` など）。tier と状態の対応は、Claude Desktop 19.39161.1.0 の `ion-dist.asar` のコードの読み取りによる（a→`held_specialized`、b→`held_red_team`、c→`held_defense`）。Desktop の表示の文言はサーバー側の設定から来るため、写せない。表示の文言は作業者が決めた。
  - Desktop も常設のバッジではなく、サイバーの断りのカードに状態を出している。Claude Code 2.1.284 は `cyber_verification` を読んでいない。
  - 一覧の `badge`：2026-11-21 の実測では、このアカウントの一覧に `badge` はなかった。2026-12-19 の実測では、起動したばかりのサーバー（断りを受けていない）の `/models` で、Claude の 10 個のモデル（Mythos 5.2・5.1、Opus 5.5・5・4.8・4.7・4.6、Sonnet 5.5・5 など）に `{"message": "CVP: Defense Access", "variant": "neutral"}` が付いた。`source` がないので、一覧から来たもの。Fable と Haiku には付かなかった。
  - 限界：一覧にバッジがないアカウントでは、断りを一度受けるまでバッジは出ない。断りの状態は起動中だけ覚えていて、保存しない。

## 検証

- 単体テスト（`core/src/llm.rs`）：
  - `the_modes_go_into_the_request_of_each_format`（Claude の `speed`、Responses の `service_tier` と `access_programs`、オフでは何も足さない）。
  - `claudes_model_list_tells_the_models_with_fast_mode`。
  - `a_refusals_cyber_verification_names_the_cvp_badge`。
  - `core/src/commands.rs`：`/fast`・`/daybreak` の効く時点。
- 本物のサーバーでの確認（2026-12-19、プロキシなし）：
  - CUI：スレッド 74（gpt-oauth/gpt-6-sol）で `/fast on`・`/daybreak on` のあと `/fast`・`/daybreak` が `true` を返した。確認のあと両方 `off` に戻した。スレッド 75（claude-oauth/claude-opus-5-5）でも `/fast on` のあと `off` に戻した。
  - `/models`：ChatGPT の 12 個のモデルすべてに `speed_tiers: ["fast"]`（gpt-daybreak-blue-latest だけ空）。`access_programs` は 6.x が `["standard"]`、gpt-6-sol・gpt-6-luna・gpt-5.6 の 3 つが `["standard", "daybreak_blue"]`、gpt-daybreak-blue-latest が `["daybreak_blue"]`。Claude は Mythos 5.2・Fable 5.2・Opus 5.5・Opus 5 に `speed_tiers: ["fast"]`。
  - GUI（画面写しの仕組みでスレッドを開き、モデルの選択を開いた）：gpt-6-sol のスレッドで推論の強さの下に Fast（オン、注記「利用枠の消費が増えます」）と Daybreak（オン）のスイッチが出た。claude-opus-5-5 のスレッドでは「CVP: Defense Access」のバッジと Fast（オン、注記「サブスクの枠ではなく、利用クレジットから請求されます」）が出て、Daybreak は出なかった。画像は `.tmp/model-switches/`（Git の対象外）。
- **CVP の表示場所（2026-12-19、ユーザーの指示）：** ユーザーが「CVP私は言っているのに出てこないよ」と言い、出す場所として「モデル一覧の各行」「入力欄下のモデル名の横」「設定のアカウント欄」の 3 つを選んだ（UNSUPPORTED_APPROVED、ユーザーの指示による）。
  - 一覧の各行は幅が足りないため、バッジのコロンの前（「CVP」）だけを出し、選択画面の幅を 552px から 600px に広げた（作業者の判断）。入力欄下のモデル名の横と推論の強さの下には全文を出す。
  - アカウント欄は、使用中の Claude アカウントにだけ出す。モデル一覧は使用中のアカウントで読むため、他のアカウントの CVP は分からない。一覧の行は副題の後ろ、詳細は「サイバー検証」の行。
  - 確認（本物のサーバー、画面写し）：Claude のスレッドで、一覧の Mythos 5.2・5.1、Sonnet 5.5・5、Opus 5.5・5 の行に「CVP」、入力欄下に「Claude Opus 5.5 中」と「CVP: Defense Access」、設定の Claude の画面のアカウント行の副題に「CVP: Defense Access」が出た。アカウントの詳細画面は撮っていない。
- **Daybreak の対応モデルの表示（2026-12-19、ユーザーの指示）：** ユーザーが「Daybreakも同様に対応モデル出すべき」と言った（UNSUPPORTED_APPROVED、ユーザーの指示による）。ChatGPT が Daybreak のプログラムを返すモデルの一覧の行に「Daybreak」を出す。確認（本物のサーバー、画面写し）：GPT-6-Sol、GPT-6-Luna、GPT-5.6-Sol、GPT-5.6-Terra の行に出て、GPT-6.3-Astra などには出なかった。
- **一覧の列のそろえ（2026-12-20、ユーザーの指示）：** ユーザーが「バッジ順位サブすく表示など縦でずれるのはUIを損なう」と言った。選択の印・バッジ・価格・順位の列を、すべての行で同じ幅（印 14px、バッジ 64px（一覧のどれかの行にバッジがあるときだけ）、価格 76px、順位 84px）にし、選択画面の幅を 720px にした（幅の値は作業者の判断）。確認（本物のサーバー、画面写し）：Claude・GPT・DeepAI のスレッドで、各列が縦にそろった。
  - このため GUI は、スレッドを開いたときにサーバーが覚えている Fast・Daybreak を読み込むようにした（`gui/src/events.rs` の `Event::Applied`）。
- **アカウント欄の Daybreak（2026-12-21、ユーザーの指示）：** ユーザーが「GPTのアカウント欄にもDaybreak出して　Claudeも同様に」と言った（UNSUPPORTED_APPROVED、ユーザーの指示による）。使用中のアカウントの副題と詳細の「サイバー検証」の行に、Claude の CVP のバッジがあればそれを、なければその提供元のモデルに Daybreak のプログラムがあるとき「Daybreak」を出す。Claude のモデル一覧は Daybreak のプログラムを返さないため、Claude のアカウントには CVP を出す（「同様に」をこう解釈したのは作業者の判断）。確認（本物のサーバー、画面写し）：OpenAI の画面の使用中のアカウントの副題に「Daybreak」、Claude の画面に「CVP: Defense Access」が出た。Claude はカタログの読み込みに 35 秒では足りず、60 秒待って出た。詳細画面は撮っていない。
- 本物のモデルには Fast・Daybreak のリクエストを送っていない。Claude の Fast は利用クレジットから請求されるため。GPT の Fast と Daybreak を ChatGPT が受け付けるかは未検証。
