# パネル用プラグイン（画面を足すプラグイン）

- **対象と範囲：** （プラグインの仕組み全体は、仕様を書いてから決める。下の「ユーザーの決定」）GUI の補助パネルなどに、プラグインが自分の画面を足せるようにする。ブラウザのエンジン（CEF、WebKit の WPE、WebView2 など）や、独自の道具の画面をあとから入れるためのもの。中身の操作は、ほかのプラグインと同じく MCP の道具としてエージェントに見せる。
- **関連ソース：** `frames` の横の通り道のサーバー側：`core/src/views.rs`（待ち受け・合言葉・中継）、`core/src/mcp/mod.rs` の `spawn`（環境変数）と `start_plugin_server`、`core/src/plugin_host.rs` の `frames_server`・`Link::frames`、`core/src/lib.rs` の `open_plugin_view`・`send_to_view`・`close_view`、`server/src/lib.rs` の `plugins/view/open`・`plugins/view/send`。GUI のブラウザタブ：`gui/src/tabs/browser.rs`、`gui/ui/tabs/browser.slint`。画面案は claude.ai の artifact `EWoahxzovTDFCjZE9R9phH`。画面の骨組みは `docs/gui-screens.md`。
- **根拠の状態：** UNSUPPORTED_APPROVED。画面を足すプラグインが作業を良くするという研究は調べていない。下の技術的な事実は、各ソースと仕様で確かめたもので、機能の効果を示すものではない。
- **ユーザーの承認：** 2026-12-01「パネル用プラグイン機能は欲しい。なぜならCEF以外にもwebkit埋め込んだり独自ツール入れたりでいるからだ」。同じ日の前の指示「あとでブラウザや独自ビューなどプラグインで入れること前提でui　ux組んでほしい。プラグインはmcpとして露出する。デフォルトはウェブビュー操作でいい。」

## なぜ 2 種類の画面が要るか（確かめた事実）

- MCP Apps（MCP の拡張仕様、2026-01-26 版、`modelcontextprotocol/ext-apps`）は、プラグインが `ui://` の HTML を渡し、ホストが囲いのある iframe で描く。HTML を描くエンジンがホストに要る。
- CEF・WPE・Servo などのエンジンは、ページを自分で描いて絵として出す。HTML を渡す形では受けられない。
- wry の `build_as_child`（ネイティブの子ウィンドウとして埋め込む）は Windows と X11 だけで動く。Wayland では、別の接続が作った wl_surface を親にできない（`wl_subcompositor.get_subsurface` は同じ接続のオブジェクトしか受けない。GDK は必ず自分で接続を開く。xdg-foreign は toplevel の親子付けだけ）。wry の開発者も issue #1314 で、Wayland のウィンドウには GTK の部品を差し込めないとしている。
- ネイティブの子ウィンドウは Slint のポップアップより手前に描かれる（Slint issue #3930・#4640）。絵として受け取ってテクスチャで貼れば、この問題は起きない。
- Slint は外部の絵を表示できる：`SharedPixelBuffer`（CPU の画素）、`BorrowedOpenGLTextureBuilder`（GL のテクスチャ）、`unstable-wgpu-*` 機能（wgpu のテクスチャ）。Slint の開発者は、WPE の dma バッファを GL 描画に取り込むことは今でも技術的に可能としている（issue #3930 のコメント）。

## 形（案。まだ決めていない）

1. **プラグインは別のプロセス。** inocode が起動する。中身の操作は MCP の道具として出す（今の MCP サーバーと同じ）。落ちても inocode 本体は落ちない。
2. **画面は宣言する。** プラグインの説明ファイルに、足す画面の名前・種類・置ける場所（会話の中・横のパネル・広げる・小窓・別ウィンドウ）を書く。
3. **画面の種類は 2 つ。**
   - `html`：MCP Apps の `ui://` 資源。ホストのウェブビューが描く。
   - `frames`（絵を渡す画面）：プラグインが描いた絵を共有メモリで渡し、ホストが Slint のテクスチャとして貼る。
4. **絵を渡す画面の受け渡し。** MCP の流れはファイル記述子を運べないので、別の通り道（ホストが起動時に渡すローカルのソケットかパイプ）を使う。
   - ホストからプラグインへ：大きさと拡大率、テーマ、フォーカス、キー・マウス・スクロール、日本語入力（変換中の文字と確定の文字）。
   - プラグインからホストへ：描けた絵と変わった範囲、カーソルの形、日本語入力の候補の窓を出す位置、読み上げ用の情報。
   - 絵の置き場：まず CPU の共有メモリ（Slint の `SharedPixelBuffer` で確実に貼れる）。GPU のまま渡す形（Linux の dmabuf、Windows の D3D11 共有テクスチャ、macOS の IOSurface）はあとから足す。
5. **外枠はホストが描く。** 題・閉じる・誰が操作しているかの帯・置き場所の切り替えは inocode が描き、プラグインは中身だけを描く。

## 確かめていないこと

- GPU のテクスチャをプロセスをまたいで Slint に取り込めるか（Linux は EGL の dmabuf 取り込みでできる見込みだが、試していない。Windows で Slint の描画方式と D3D11 の共有テクスチャをつなぐ方法は調べていない）。
- 読み上げ：プラグインから来た情報を、Slint が使う AccessKit の木に足す公開 API があるか。
- 日本語入力：Slint からの変換中の文字の受け取りと、候補の窓の位置の指定が、外部の絵の上で正しく動くか。
- Linux の Wayland で `html` の画面を誰が描くか（システムのウェブビューを子ウィンドウで埋め込めないため）。`frames` を出すエンジンのプラグインに描かせる案があるが決めていない。

## ユーザーの決定（2026-12-01）

- 「足して。規定は全OSCEFでプラグインはレポジトリ別にする。」
  - 既定のブラウザのエンジンは、すべての OS で CEF にする。前の指示「デフォルトはウェブビュー操作でいい」（システムのウェブビュー）はこれで置き換わる。WPE と WebView2 は、入れたい人が入れるプラグインになりうる。
  - プラグインは inocode 本体とは別のリポジトリに置く。リポジトリはまだ作っていない。
  - 「足して」は、CEF のプラグインの MCP の道具に DevTools（F12）でできることを一式入れる案を、設計に足すことへの答え。
- 「プラグインシステムとしてどういったほかの機能が考えられるか？仕様策定してから決めるべき。」プラグインの仕組み全体は、仕様を書いてから決める。

## CEF の DevTools をエージェントに渡す（案）

- 中身：Chrome と同じ DevTools のプロトコル（CDP）を、CEF のプラグインのプロセスの中から使い、MCP の道具として出す。Console（ログ・エラー・JS の実行）、Network（要求と応答・ヘッダー・本文・時間・止める・書き換える）、DOM と CSS（要素の木・計算後のスタイル・レイアウト）、Debugger（ブレークポイント・一歩ずつ・変数・ソースマップ）、Performance と Profiler（重さの記録・メモリ・画面の大きさや端末の真似）。
- 道具の名前と形は Google の chrome-devtools-mcp に揃える案。CEF にそのままつなげるかは確かめていない。
- CEF の API（`CefBrowserHost::SendDevToolsMessage`・`ExecuteDevToolsMethod`・`AddDevToolsMessageObserver`、人が開く `ShowDevTools`）は記憶による。今の CEF の版で確かめていない。
- `--remote-debugging-port` でポートを開かない。同じ PC のほかのプログラムからも操作できてしまうため。
- DevTools ではクッキー・保存データ・トークンまで読める。開いてよいサイトの制限と、読む前に聞く設定を付ける（形は未定）。
- 根拠の状態：UNSUPPORTED_APPROVED（上の「足して」）。DevTools を渡すことがエージェントのデバッグを良くするという研究は調べていない。

## `frames` の横の通り道（サーバー側）

- **ユーザーの決定（2026-12-15）：** 仕様 5 節の細部（未決だったもの）について「マルチプラットフォーム共通仕様で出いること。この条件で最善で」。別のセッション（CEF のプラグインの作業）が人に聞いた答えで、inocode-plugins の `docs/evidence/cef-browser.md` に記録がある。その条件で選んだ取り決めは同じ文書の「`frames` の受け渡し」。
- **選んだ形（作業者の選択）：** 名前付きパイプと Unix ドメインソケットの二本立てをやめ、全 OS で 127.0.0.1 の TCP にした。Rust の標準と tokio だけで同じに書けるため。ほかのプログラムもポートにはつなげるので、128 ビットの乱数の合言葉（`INOCODE_VIEW_TOKEN`）を最初の `hello` で確かめ、比べる時間は合言葉の中身で変わらないようにした。共有メモリは名前で開く（Windows は名前付きのファイル対応付け、macOS・Linux は `shm_open`）。Linux の `memfd` は TCP では渡せないので使わない。
- **作ったもの：**
  - `frames` の画面を描くサーバー（説明書の `views` の `server`、権限で許されたもの）を起動する前に、127.0.0.1 の空きポートで待ち、`INOCODE_VIEW_ENDPOINT`（`127.0.0.1:<ポート>`）と `INOCODE_VIEW_TOKEN` を環境変数で渡す（絞り込んだ環境変数に足す）。起動し直すと通り道も新しくなり、古いほうの画面は終わる。
  - つないだ相手が 30 秒以内に正しい合言葉の `hello` を言わなければ切る。言えば `hello_ok`（`api` 1 と inocode の版）を返し、待ち受けをやめる。
  - メッセージは 4 バイトの長さ（リトルエンディアン）と UTF-8 の JSON。名前は `type`。読むのは 16 MiB まで。
  - `plugins/view/open {plugin, view, width, height, scale?, args?}`：使うまで起動しないプラグインなら起動し、`hello` を 30 秒まで待って `view.open` を送る。流れの `started` に `instance`、プラグインからの `buffer.add`・`buffer.remove`・`frame.ready`・`cursor`・`ime.state`・`a11y.update`・`status` を `view` の出来事として流す。ほかの名前と、この通り道で開いていない `instance` のものは捨てる。取り消すと `view.close` を送る。プラグインが止まると `failed`。
  - `plugins/view/send {instance, message}`：画面からの `view.resize`・`view.visible`・`theme`・`focus`・`key`・`pointer`・`wheel`・`ime.preedit`・`ime.commit`・`frame.release`・`a11y.action`・`paused` だけを、`instance` を付け直して送る。`view.open`・`view.close` は送れない。
- **作っていないこと：** GUI が別の PC にいるときの扱い（Q7）。CUI には画面が無いので、対になる表示は無い。

## GUI のブラウザタブ

- **ユーザーの決定（2026-12-15）：** 「今のブラウザタブの中身を、CEF プラグインの絵（frames）に差し替える」を選んだ（見た目はタブの形のまま、新しい部品は足さない、という問いへの答え）。プラグインの GUI は UI/UX の案が決まってから、という 2026-12-01 の決まりに対する、このタブだけの承認。
- **作ったもの：** タブを開くと、GUI が自分で inocode-server に別の接続を張り、`plugins/list` から「有効で、`frames` の画面を持ち、`browser` の権限があるプラグイン」を選んで `plugins/view/open` を開く。URL 欄が空なら `args.url` を渡さない（プラグインは AI が開いているページを見せる）。`buffer.add` の共有メモリを読み取りで開き（Windows は `OpenFileMappingW`、macOS・Linux は `shm_open` と大きさの確認）、`frame.ready` ごとに写して `frame.release` を返し、いちばん新しい絵だけを Slint の画像として貼る。マウス・ホイール・キー・フォーカス・大きさ・タブの見え隠れを `plugins/view/send` で送る。日本語入力は見えない Slint の文字入力欄で受け、変換中の文字を `ime.preedit`、確定を `ime.commit` で送る。その入力欄をプラグインの `ime.state` の位置に置くので、変換の候補の窓はページの入力欄のそばに出る。マウスの形は `cursor` に合わせる。前の作り（別プログラム inocode-browser を子ウィンドウで重ねる）は外した。
- **作っていないこと：** `status`（リンクの行き先）と `a11y.update` の表示（タブに出す部品が無い）。URL 欄の「開く」は、開いている画面を閉じて新しく開き直す（ページの中の移動を伝える通知が仕様に無い）。

## 実装とテストの状況

- 単体テスト：`views::tests::a_view_relays_both_ways_once_the_plugin_says_hello`（違う合言葉は切られる、`hello_ok`、`view.open`、知らない `instance` と送れない名前は捨てる、`frame.ready` が届く、`frame.release` に `instance` が付く、`view.close`、切れると閉じる）。
- 本物で動かした確かめ（2026-12-15、Windows 11）：デバッグ版の inocode-server を、試験用のホーム（モデルのアカウントなし）で起動し、inocode-plugins の CEF のプラグイン（コミット 7a6083e のビルド）を入れて、サーバーの手順だけで `plugins/view/open`（800×600）を開いた。3 枚の `buffer.add`（`Local\inocode-view-…`、`rgba8_premultiplied`、stride 3200）が来て、最初の絵は開いてから 1〜2 秒で届き、共有メモリを `OpenFileMappingW` で開くとページの色が読めた。`plugins/view/send` で送ったポインタの移動でリンクの `status`、クリックとキー「a」「b」で入力欄の中身が変わったことを色で、`ime.preedit`・`ime.commit`「日本語」でも同じく確かめた。`cursor`・`ime.state` も届いた。使うまで起動しない状態（道具の一覧を覚えた後）から開いても、プラグインが起動して同じく通った。取り消すと流れは `cancelled` で終わった。GUI で貼ることは下の行で確かめた。
- GUI で動かした確かめ（2026-12-15、Windows 11、拡大率 200%）：gui プロファイルの inocode-desktop と、デバッグ版の inocode-server を、試験用のホーム（モデルのアカウントなし）で起動し、CEF のプラグイン（inocode-plugins の target/release のビルド）を入れた。ブラウザタブを開くと画面がつながり、URL 欄に ja.wikipedia.org を入れて開くとページが貼られた。ホイールでスクロールし、検索欄をクリックして「tokyo」と打つと候補が出た。Windows の日本語 IME で「とうきょう」と打つと、変換中の文字に下線が付き、候補の窓が検索欄のすぐ下に出た。スペースで「東京」に変わり、Enter で確定した。単体テスト：`tabs::browser::tests`（URL 欄の読み方、ブラウザーのプラグインの選び方、キーの名前）。
