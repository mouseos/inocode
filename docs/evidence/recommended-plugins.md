# おすすめのプラグイン

- **対象と範囲：** inocode の公式カタログが印を付けたプラグインを、ストア（[plugin-store.md](plugin-store.md)）の先頭と、CUI の `/plugins recommended` に出す。公開されている MCP の登録所を検索する機能は含まない。
- **関連ソース：**
  - `core/src/plugins.rs`：`Entry::recommended`、`recommended`、`plugin/list` の `recommended`。
  - `core/src/lib.rs`・`core/src/commands.rs`・`server/src/lib.rs`：要求 `plugins/recommended` と `/plugins recommended`。
  - `gui/src/plugin_store.rs`：`in_category`。
  - 載せる中身：`mouseos/inocode-plugins` の `docs/evidence/printing-press.md`。
- **根拠の状態：** `UNSUPPORTED_APPROVED`。おすすめを出すことの効果を示す研究は確認していない。
- **ユーザーの承認（2026-12-28）：** 「おすすめmcpとして入れられるようにしておくのもありかも」。裏付けのないまま作る承認として扱うと書いたうえで、おすすめ欄とストア検索のどちらを先に作るかを聞いた問いに「おすすめ欄から」。

## 作り

- カタログの項目の `"recommended": true` が印。認めるのは公式の inocode カタログの印だけで、ほかのカタログ（人が追加したものを含む）の印は無視する。追加したカタログが自分をおすすめに出せないようにするため。
- インストールの手順は変えない。中身を見せて承認を取り、SHA-256 で固定したファイルを入れる。最初から入るプラグインは別に扱う（[default-plugins.md](default-plugins.md)）。
- 出すのは `cli-printing-press`・`cef-browser`・`computer-use`・`arxiv`・`hackernews`・`open-meteo`。ストアの見本（2026-12-28 に承認）の 6 件と同じ。
- モデルの `plugin_search` の結果には、おすすめの印を付けない。

「おすすめ」は安全の保証ではない。`arxiv`・`hackernews`・`open-meteo` は、作業者がソースの通信先を読み、道具を実際に呼んだ。`docs/plugin-spec.md` の候補 17 のとおり、「検査済み」とは書かない。

## 確かめたこと（2026-12-28、Windows 11）

- 単体テスト：公式のカタログの印だけが通ること、GUI で先頭に 1 回だけ出ること。
- 本物の inocode-server（別のホームフォルダー）で、公開したカタログから、`arxiv` を CUI で、`hackernews` と `open-meteo` を GUI で、中身の確認と承認を経て入れた。
- 同じサーバーで、決まった呼び出しだけを返す代わりのモデルから 3 つの道具を呼び、それぞれの API の結果が返った。信頼していないフォルダーでは、道具は出なかった。
- CI（protocol-test 52230375973、コミット `2b19fb0`）：Ubuntu・Windows・macOS で成功。

## 確かめていないこと

- 本物のモデルが、これらの道具を選んで使えるか。
- macOS、Linux、Android での導入。Android 用のプログラムは配っていない。
