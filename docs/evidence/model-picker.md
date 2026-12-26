# モデルのピッカー（T3 Code の形）と「モデルを比較」の表

- **対象と範囲：** GUI の入力欄の下のモデル選択（`IntelligenceMenu`）を、T3 Code のモデル選択（入力欄に付く形）の配置に作り直す。左にプロバイダの縦の列（★ お気に入りが先頭、区切り線、プロバイダごとに 1 つの印、選んだものに縦の棒）、中央に検索欄（「モデルを検索」）とモデルの一覧、右に選んだモデルの推論の強さの段階。一覧の各行の右端に価格と順位。検索欄の横の「並び」で並べ替える。下の「モデルを比較」から、旧版（Codex ベースの GUI）の比較の表を開く。
  - 範囲外：サーバー側（`models/catalog`）の変更、プロバイダのロゴ（GUI にロゴの画像がないので、名前の頭文字の印で代える）。
- **関連コード：** `gui/ui/pickers.slint`（`IntelligenceMenu`、`ModelListRow`、`ProviderMark`）、`gui/ui/compare.slint`（比較の表）、`gui/src/state.rs`（`shown_models`、`current_rail`、`rail_providers`）、`gui/src/view.rs`（`refresh_pickers`）、`gui/src/models_enrich.rs`（`SORTS`、`order_key`、`price_label`、`rank_label`）、`gui/src/compare.rs`、`gui/src/callbacks.rs`（`pick-sort`・`pick-rail`・`toggle-favorite`・`picker-opened`）、`gui/src/gui_prefs.rs`（`modelSort`・`favoriteModels` の保存）、`gui/src/snapshot.rs`（`INOCODE_GUI_OPEN=picker|sort|compare`、`INOCODE_GUI_USE`）。
- **根拠の状態：** UNSUPPORTED_APPROVED（画面の配置と並べ替え・比較の表は、ユーザーの判断。機能の有効性を示す研究は確かめていない）。
- **ユーザーの判断（2026-12-14、依頼の文から）：**
  1. 配置は T3 Code の入力欄に付くピッカー：左のプロバイダの列（★ お気に入り、区切り、プロバイダの印、選択の棒）、中央に検索欄とモデルの一覧、右に推論の強さ。古い・追加のモデルは「もっと見る」の後ろ。検索中は左の列を隠し、全プロバイダを探す。キーは上下・Enter・Escape、左で左の列、右で推論の強さへ（Slint でできる範囲）。
  2. 各行の右端に価格（「$5/$25」「無料」「N Theos/回」「サブスク内」）と順位（「総合 4位」、または並びに選んだ用途での順位）。わからない値は「—」で、0 にしない。
  3. 並び：おすすめ（一覧の元の順）／安い順／総合順位／コーディング／エージェント／推論／速さ。わからない値は末尾。選んだ並びは GUI の他の選択と同じく `gui.json` に保存する。
  4. 旧版の「モデルを比較」の表（列の並べ替えと絞り込み）を戻し、ピッカーの下のリンクから開く。行を選ぶとモデルを選ぶ。

## 参照したもの

- T3 Code のソース（`ProviderModelPicker.tsx`、`ModelPickerContent.tsx`、`ModelListRow.tsx`、`ModelPickerSidebar.tsx`、`ComposerModelEffort.tsx`）。寸法はこれに合わせた：左の列 44px（`w-11`）、左の列と一覧を合わせて 360px（`max-w-90`）、推論の列 192px（`w-48`）、本体の高さ 346px（`h-86.5`）、行の高さ 28px（`min-h-7`）、検索欄の行は左右 12px・上 10px（`px-3 pt-2.5`）で下に線、選んだ行に印、お気に入りの星は指を乗せたときに出る。推論の列の見出しは検索欄の線と同じ高さに線を引き、右にモデル名、選んだ段階に印、既定の段階に「既定」。
- 旧版 GUI（`ino-code/gui/inocode-desktop-codex`）の `src/compare.rs` と `ui/compare.slint`：ほぼそのまま移した（列：プロバイダ、モデル、料金、総合順位、一般、コーディング、エージェント、推論、文脈長、速度。見出しのクリックで並べ替え、測定のない行は向きにかかわらず末尾。絞り込み：検索、プロバイダ、無料のみ、料金・総合順位・コーディング順位。行のダブルクリックか「このモデルを使う」で選ぶ）。設計の元は `ino-code/ref/docs/63-model-picker-redesign.md`。

## 実装での判断（推測やこちらの選択を含む）

- 左の列の初めの選択は T3 Code と同じ：お気に入りのモデルが一覧にあれば ★、なければ選んでいるモデルのプロバイダ、それもなければ最初のプロバイダ。ピッカーを開くたびにここへ戻り、検索欄は空になる。
- 「もっと見る」の後ろに置くのは、新しいクライアントの版を試して見つけたモデル（`min_version` のあるもの）。inocode のモデルの一覧には「古い」という印がないため。
- 安い順：無料、出力のドル価格（サブスクのモデルも一覧の価格で並べる）、Theos のモデル（ドルと比べられないのでドルの後ろ、Theos の数の順）、わからないもの。
- 順位：並びが「おすすめ」「安い順」のときは総合（`general`）の順位、ほかは選んだ用途の順位。同じ用途に指標が複数あれば最もよい順位。
- Fast・Daybreak の行（モデルの使い方の違い）には価格と順位を出さない（上のモデルの行に出ている）。
- プロバイダの印：ロゴのあるプロバイダは T3 Code のロゴ（`claude` は Claude のロゴ、`anthropic` は Anthropic のロゴ、`openai` と `gpt` で始まるものは OpenAI のロゴ）。ほか（DeepAI など）は名前の頭文字で、色は左の列の並び順で 6 色を回す。一覧の行の印は T3 Code と同じくモデルの作り手ではなくプロバイダのもの（DeepAI 経由の Claude Haiku の行は DeepAI の印）。Claude のロゴはファイルの色（`#d97757`、T3 Code と同じ）、単色の OpenAI・Anthropic のロゴは Slint の `colorize` でテーマの文字色（T3 Code の `fill-current` に当たる）。
- 推論の強さは、旧版の横のつまみではなく、T3 Code と同じ縦の段階の並びにした。
- 順位を常に出すので、出典の表示（CC BY 4.0）はピッカーの下にも出す。
- 比較の表の速度は、inocode で使ったときの実測（`measured.tokens_per_second`、実行の中央値）があればそれ、なければ LLMBenchmark の `or_output_tokens_per_second`（OpenRouter で測った値）。どちらかを数字の横の札「実測」「公開」で示し、表の下に意味を書く（ユーザーの判断 2026-12-14「区別しやすくしたほうがいい」。色の濃さだけでは区別しにくかったため）。CUI の `/models` は JSON の `measured` と `scores`（出典の URL つき）で元から分かれている。

## プロバイダのロゴの出所とライセンス

- 出所：T3 Code（https://github.com/pingdotgg/t3code 、`main` の 8d445f54200d4349feb9f4a2d6edf417edcebef9 で確認）の `apps/web/src/components/Icons.tsx` の `ClaudeAI`・`OpenAI`・`AnthropicIcon`。どのプロバイダにどのロゴを出すかは `apps/web/src/components/chat/ProviderInstanceIcon.tsx`（`PROVIDER_ICON_BY_PROVIDER`）。SVG の path と viewBox をそのまま `gui/assets/providers/claude.svg`・`openai.svg`・`anthropic.svg` に移した。DeepAI のロゴは T3 Code にない。
- T3 Code のライセンス：MIT（`LICENSE`、Copyright (c) 2026 T3 Tools Inc.）。MIT は著作権表示と許諾文の同梱を求める。
- `AnthropicIcon` は `Icons.tsx` のコメントで Simple Icons（CC0）の印とされている。`ClaudeAI` と `OpenAI` の出所は T3 Code のソースに書かれていない（追加したコミット 2c110e8ce「Show provider logos in composer model trigger」にも記載なし）。不明。
- 商標：3 つとも OpenAI・Anthropic の商標のロゴ。MIT や CC0 は著作権の許諾で、商標の使用許諾ではない。ここでの使い方はプロバイダを指し示すための表示。各社のブランドガイドラインに合うかは確認していない（不明）。
- 必要な対応（未実施）：配布物に T3 Code の MIT の著作権表示と許諾文を含めること。

## 検証

- 単体テスト（`gui/src/models_enrich.rs`）：`the_price_labels_of_the_rows`（「$5/$25」「無料」「3 Theos/回」「サブスク内」「—」）、`a_chosen_order_puts_the_unknown_last`（安い順と総合順位で、わからないものが末尾、順位の文字）。`cargo test -p inocode-desktop`：138 件成功、2 件無視。
- 本物のサーバーでの画面の確認（2026-12-14、`inocode-server` を GUI が自分で起動、`INOCODE_GUI_SNAPSHOT`。モデルには何も送っていない。`/model` で選んだだけ）：`.tmp/picker/picker.png`（DeepAI の GLM 5.3 Flash を選んだ状態：左の列、一覧の「無料」「総合 41位」、推論の段階）、`.tmp/picker/sort-cheap.png`（「並び」のメニューを開き安い順）、`.tmp/picker/sort-cheap-claude.png`（Claude の一覧を安い順に：Haiku が先頭、「サブスク内」「総合 9位」）、`.tmp/picker/compare.png`（比較の表）。
- 未検証：キー操作（上下・Enter・Escape・左右）を実際のキーで押した確認（画面写しの仕組みにキーを送る手段がない）、お気に入りの星のクリック、「もっと見る」が出るプロバイダ（今回の環境には `min_version` のモデルがなかった）。
- プロバイダのロゴ（本物のサーバー、2026-12-14、モデルには何も送っていない）：`.tmp/picker2/picker-claude.png`（Claude の列と行に Claude のロゴ、DeepAI の列は頭文字）、`.tmp/picker2/picker-deepai.png`（`/model glm-5.3-flash` で DeepAI を選んだ状態：DeepAI の行はすべて D、DeepAI 経由の Claude Haiku も D）。OpenAI・Anthropic のロゴは、この環境にそのプロバイダがないため画面では確かめていない。

- 配布時の表示：T3 Code の MIT の著作権表示と許諾文を `gui/assets/providers/LICENSE-t3code.txt` に置いた。

## 会話のほかでモデルを選ぶところ

- ユーザーの依頼（2026-12-22）：「翻訳モデルこれじゃ選び悪すぎる。通常ピッカー出せないか」、「役割」と「履歴のインポート」、続けてチームの「メンバーを追加」についても「同じにして」。
- 設定の「言語」（翻訳に使用するモデル）、「役割」、インポートした会話の抽出の確認、チームの「メンバーを追加」で、同じピッカーを使う（`gui/ui/model_field.slint`、`gui/src/model_field.rs`）。検索・プロバイダー・並べ替え・お気に入りは同じで、推論の強さ・比較・フォールバックは出さない。モデルを選ぶと閉じる。
- 「役割」では一覧の上に「会話のモデルと同じ」（フォールバックモデルでは「使わない」）を固定して出す。
- ボタンの上に入りきらず、下のほうが広いときは下に開く。「メンバーを追加」とインポートの確認では、サイドバーに重ならないよう、ボタンの左端に合わせて開き、ウィンドウに入りきらない分だけ左に寄せる。
- 別のフォルダーで動かした本物のサーバーと GUI で確認した（2026-12-22、モデルの一覧は opencodex）：役割で検索して選ぶと `settings.json` に保存され、「会話のモデルと同じ」で消える。インポートの確認で選んだモデルがボタンに出る。抽出の実行は試していない。「メンバーを追加」では、検索して選んだモデルでメンバーが `settings.json` に保存され、フォームを開き直すとモデルは未選択に戻る。追加したメンバーへの依頼は試していない。
