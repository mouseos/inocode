# スマホ用のクライアント（Android）

- **対象と範囲：** 同じ Slint の画面を使う、ほかの機械の inocode をリモート操作する Android アプリ（APK）。スマホの中のサーバーは [phone-standalone.md](phone-standalone.md)。範囲外：iPhone 版、閉じている間の通知、ストアでの公開。
- **関連コード：** `gui/src/lib.rs`（`android_main`、`run`。PC 版の `gui/src/main.rs` は `run` を呼ぶだけ）、`gui/src/platform.rs`（URL を開く、クリップボード、ファイルの窓、保存の場所、戻るボタン、時差）、`gui/android/`（`AndroidManifest.xml`、`res/`、`build.ps1`）、`gui/vendor/i-slint-backend-android-activity/`、`gui/Cargo.toml`。接続は [remote-client.md](remote-client.md)、幅は [responsive-layout.md](responsive-layout.md)。
- **根拠の状態：** UNSUPPORTED_APPROVED
- **ユーザーの承認：** 2026-12-26、依頼と計画（幅の区分、接続先の切り替え、Android のクライアント）を示した後の返答：「寝るって言ったよな。勝手に判断して全部実装しろ。根拠などいらないって書いているだろ」。

## 依頼（2026-12-26、原文のまま）

> ３．スマホ向けクライアント専用ビルドを作る。（リモート操作用）
>
> これを実現して。スマホアプリは新たに組まずにslintを１番でレスポンシブにして対応。UI UX注意しろよ。

全文は [responsive-layout.md](responsive-layout.md)。

## 学術的な主張・不足点

- スマホからコーディングエージェントを操作することの効果を測った、適用可能な学術研究は確認できていない。押す場所の大きさの研究は `responsive-layout.md`。

## その他の根拠（公式資料と、Slint 1.18.1 のソース）

- Slint の Android の手引き：<https://github.com/slint-ui/slint/blob/v1.18.1/docs/astro/src/content/docs/guide/platforms/mobile/android.mdx>。`cdylib` のライブラリ、`android_main`、`backend-android-activity-06` が要る。最小の API は 26。`ANDROID_HOME` と `ANDROID_NDK_ROOT` も要る。
- 描画は Skia だけ（`i-slint-backend-android-activity` の依存）。PC 版のソフトウェア描画と、`gui/vendor/i-slint-backend-winit` の修正は使われない。見た目は Android で別に確かめる。
- Android の部分（`androidwindowadapter.rs`）が、切り欠きの範囲、画面キーボードの範囲、日本語の変換中の文字、戻るキー（`Key.Back`）を画面へ伝える。戻るキーは、画面が受け取らなければ Android に返る。
- 長押しは、選択中の文字入力にだけ効く。画面の右クリックのメニューは出ないので、別に作る必要がある。
- **同じファイルの `MotionAction::Scroll` は `todo!()`**。マウスのホイールの出来事が来ると、アプリが落ちる。エミュレーターの確認ではホイールを使わない。マウスをつないだ端末では、実際に落ちるおそれがある。`gui/vendor/i-slint-backend-android-activity` で直した（下記）。
- `android:allowBackup` の既定は `true`。パスワードを含むので `false` にし、`dataExtractionRules` でも外す。<https://developer.android.com/identity/data/autobackup>

## 作り

- 画面は PC 版と同じ `inocode_gui` ライブラリ。Android では `cargo rustc --crate-type cdylib` で `libinocode_gui.so` にする。PC 版のビルドで余分な DLL を作らないように、`Cargo.toml` の `crate-type` には書かない。
- Activity は Android の `NativeActivity`。Slint が自分の Java を実行時に読み込む。
- 戻るボタン：開いている選択の窓、メニュー、設定などを上から 1 つずつ閉じ、閉じる物が無ければアプリを終える（`AppWindow` の `step-back`）。
- Activity が終わると、プロセスも `_exit` で終える。Slint のイベントループは 1 つのプロセスで 1 回しか始められない。`std::process::exit` では、終了処理が Android の描画スレッドの使うものを先に片付け、終わるたびに異常終了の記録が残った（実測）。
- 回転・暗い画面・文字の大きさ・言語が変わっても、Activity を作り直さない（`configChanges`）。
- 保存の場所はアプリ専用の領域（`internal_data_path`）。クラウドへのバックアップは `allowBackup=false` で止める。端末の引っ越しは `allowBackup` を見ないので、`dataExtractionRules` で保存の領域を 1 つずつ外す（`root` だけでは `files` が外れない）。引っ越しの動作は実際には試していない。
- 通信は `ws://` の生のソケット。Android の平文通信の制限（`usesCleartextTraffic`）は HTTP のライブラリが自分で守る決まりで、生のソケットは止めない。<https://developer.android.com/guide/topics/manifest/application-element#usesCleartextTraffic>
- 書体：普通の文字はシステムの既定（日本語は Noto Sans CJK）、等幅は Droid Sans Mono。中国語・韓国語は、漢字がその言語の形になるように Noto Sans CJK の SC・TC・KR を名指しする。

### Slint の Android 部分の修正（1.18.1、`gui/vendor/i-slint-backend-android-activity`）

1. マウスのホイールで画面を動かす。元は `todo!()` で、アプリが落ちる。
2. `set_back_handler`：戻るボタンを、文字を入力していないときも画面に伝える。元は、フォーカスのある部品にだけ `Key.Back` を送り、無ければ Activity を終える。
3. キーボードが新しい文字を送った後に、Slint から古い文字への返事が届くと、変換中の文字が確定され、続きがもう一度書き込まれて二重になっていた。送った文字に番号を付け、最後の番号への返事だけを使う。
4. 変換中の文字も入力欄の文字として扱う（Android の標準の入力欄と同じ）。元は、確定する前に「保存」を押すと欄が空とみなされ、変換中は送信ボタンも出なかった。
5. 入力の途中でキーボードをつなぎ直したときに、終わっていない編集の数を戻す。戻さないと、以後の入力が画面に届かなくなる。
6. 約 1 MB を超える文字のコピーをシステムが断っても、アプリを落とさずに理由を表示する。
7. 使用中に明るい画面と暗い画面が切り替わったとき、ステータスバーのアイコンの色も変える（Android 11 以上）。

### スレッドごとの変数（`gui/src/one_key.rs`）

Android 用の Rust の標準ライブラリは、`thread_local!` の変数 1 つごとに pthread のキーを 1 つ使う。キーは 1 プロセスに 128 個しかなく、GUI だけで 113 個の変数がある。実際に「out of TLS keys」でアプリが落ちた（再接続中に発生）。Android では、GUI の `thread_local!` を同じ書き方の自前のマクロに置き換え、全部の変数で 1 つのキーを使う。

## 実装・検証の状況

実測（2026-12-26、エミュレーター：Android 15（API 35）x86_64、1080x2400・幅 411dp、日本語、Gboard）：

- APK（x86_64）は 13.7 MB、ライブラリは 37.4 MB。APK（arm64-v8a）は 13.0 MB、ライブラリは 34.7 MB。arm64 版は、エミュレーターの変換機能で起動と最初の画面だけを確かめた。冷えた状態からの起動は 0.4〜1.9 秒。
- 最初の起動で「接続先を追加」が開く。この PC のテスト用サーバー（`ws://10.0.2.2`）に接続し、フォルダーの選択とターミナルまで使えた。平文の `ws://` は止められない。
- ホームへ戻って 40 秒後に復帰すると、同じプロセスのまま、7 秒以内に自動で接続し直す。ネットワークを 45 秒切っても、戻れば自動でつながる。
- 日本語の入力（変換、続けて入力、途中でのカーソルの移動、改行、送信）。縦でも横でも、入力欄と送信ボタンはキーボードの上に見える。横では、入力欄は 1 行になる。
- 会話：`claude-haiku-5-5` に、変換の途中の日本語を送信ボタンで送り、返答が届く。送信の後に続けて打った文字も届く。
- 決まった動きをする試験用のモデルで、フォルダーの外への書き込みの承認（答えるまで書かれない。許可で書かれ、拒否では書かれない）と、返答の途中の停止。横向きでも、カードを動かしてボタンを押せる。間違ったパスワードは「パスワードが違います」と表示され、編集の窓が開く。
- サーバーを止めると「サーバーに接続できません」を表示し、起動し直すと同じ会話に戻る。
- 回転しても入力中の文字が残る。戻るボタンは、キーボード、メニュー、設定の詳細、設定、サイドパネル、セッション一覧を 1 つずつ閉じ、最後にアプリを正常に終える。
- マウスのホイール、コピー、リンクを開く操作、明暗の切り替え、日本語・中国語・韓国語・タイ語・ベトナム語・等幅の書体。
- 設定の 17 ページを続けて開いても落ちない。APK を上書きしても接続先は残る。

残る制約：

- 実機と、スマホの Tailscale では確かめていない。エミュレーターからテスト用サーバーへは `10.0.2.2` でつないだ。
- 物理キーボードで、キーボードアプリを通らずに届いたキーは、Shift が効かず小文字になる（Slint の Android 部分の制約）。画面のキーボードでは起きない。
- 写真・ファイルの添付、クリップボードの画像、`/export` は無い。Android のファイル選択が Slint から使えないため、メニューに出さない。
- 署名用のキーがまだ無いので、`.github/workflows/release.yml` には入れていない。ビルドのたびに作るデバッグ用のキーでは、上書きのアップデートができない。
