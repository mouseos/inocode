# inocode のプラグイン（本体側の実装）

- **対象と範囲：** `docs/plugin-spec.md` の仕様のうち、サーバー（`core`・`server`）側で作る部分。GUI の部分は含まない。
- **関連ソース：** `core/src/plugins.rs`。
- **根拠の状態：** UNSUPPORTED_APPROVED。仕様の各候補の根拠と承認は `docs/plugin-spec.md`（効果を測った研究はどの候補にもない）。
- **ユーザーの承認：** 2026-12-01「バックエンドは作成許可。フロントエンドはUI UXモックで詰めてからじゃないとだめだ」。GUI は画面案（claude.ai の artifact `EWoahxzovTDFCjZE9R9phH`）を詰めるまで作らない。

## 作ったもの

- **説明書の読み込み（候補 6、Q12）：** `.inocode-plugin/plugin.json` があれば、それだけを読む。JSON として読めなくても、Claude・Codex の説明書に切り替えない。
- **導入の前の確かめ（7 節、候補 12・17）：** 次のどれかに当たる inocode の説明書は、中身の事前表示でも導入でも断り、理由を返す。
  - `apiVersion` が無い、または 1 でない。
  - `name` に ASCII の英数字・`-`・`_`・`.` 以外がある。
  - `engines.inocode` が semver の範囲として読めない、または今の inocode の版を含まない。
  - MCP サーバーの設定に `${settings.<KEY>}` がある。
  - `sensitive` の設定項目に `default`（値）が書いてある。
- **`${PLUGIN_DATA}`（候補 1）：** inocode の説明書を持つプラグインだけ、`~/.inocode/plugins/data/<カタログ>/<名前>` に置き換える。導入のときにこのフォルダを作る。更新や再導入では消さない。

`engines.inocode` の範囲を読むために `semver` を `core` の直接の依存に足した。Cargo.lock には前から入っていた（ほかの依存が使う）。

## テスト

- `plugins::tests::inocode_manifests_are_checked`：上の断る場合すべてと、通る説明書。壊れた inocode の説明書のときに Claude の説明書を読まないこと。
- `plugins::tests::the_inocode_manifest_is_read_alone_and_names_the_data_folder`：両方の説明書があるとき inocode のものだけを読むこと、`${PLUGIN_DATA}` の置き換え、Claude の説明書だけのプラグインにはデータのフォルダが無いこと。
- 既存の `plugins_are_found_installed_and_used` も通る（Claude・Codex のプラグインの読み込みは変わらない）。

## まだ作っていないもの（承認済み、本体側）

- 承認の記録 `consent.json` と、更新や説明文の変化での承認の取り直し（候補 1・18）。
- 使うときだけの起動と道具の一覧の写し（候補 7、Q5）、落ちたときに間をあけて 3 回までの再起動（Q18）。
- プラグインに渡す環境変数を絞ること（候補 8）。
- 設定項目と秘密の値の保管と受け渡し（候補 12）、削除のときにデータと秘密の値を消すか聞くこと（Q11）。
- 人が画面から頼んだ導入でも中身の事前表示と承認を出すこと（Q10）。
- 割り込み（候補 13、止める・知らせるだけ、10 秒）、作業場所の信頼（候補 16）、命令・キー・メニューをプロトコルで出すこと（候補 11）、常駐の処理。
- OS ごとのアーカイブの取得と sha256 の確かめ（`binaries`、Q4）、inocode のプラグインのカタログ（別のリポジトリ。まだ無い）。

## 仕様で未決のため作らないもの

- モデル提供元を足す取り決めの形（候補 14）。
- `frames` の受け渡しの細部（仕様 5 節）。
- ページから取った文章の印の形と、ブラウザーの承認制の細部。
