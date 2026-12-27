# スマホだけで動かす（Android）

- **対象と範囲：** PC につながずに、スマホの中の inocode がモデルを直接呼び、スマホの中のファイルを読み書きする。範囲外：iPhone、ほかのアプリの画面の操作。
- **関連コード：** `gui/src/lib.rs`（`android_main`）、`gui/android/`、`server/src/lib.rs`、`core/src/secrets.rs`、`core/src/sandbox/mod.rs`。今のアプリは [mobile-client.md](mobile-client.md)。
- **根拠の状態：** `UNSUPPORTED_PENDING`

## 依頼（2026-12-27、原文のまま）

> できればでいいのだがスマホでも直接動かせないか？モデルを直接よんで動かす。スマホないファイルを見たり操作したりできる。もしこの実装が大変であればPC側に露出するスマホ操作MCP露出あってもよい

承認はまだ無い。適用できる学術研究は調べておらず、裏付けは未確認。

## 実測（2026-12-27、エミュレーター：Android 15、x86_64）

- `inocode-server` は、コードを変えずに `x86_64-linux-android` でビルドでき、起動した。待機中のメモリは約 49 MB（デバッグビルド）。`aarch64-linux-android` は `cargo check` だけ通した。
- 試験用のモデルで 1 ターンを動かし、`/sdcard/Documents` のファイルの作成、読み取り、`sh` でのコマンドの実行ができた。GitHub への HTTPS の通信もできた。
- 動かしたのは adb の利用者（`shell`）で、アプリの中ではない。アプリの権限での動作と、実機は未確認。

## Android の制約（公式資料）

- 共有の保存領域の全ファイルを扱うには、本人が設定の画面で「すべてのファイルへのアクセス」を許可する必要がある。許可しても、ほかのアプリの専用フォルダ（`Android/data`）には入れない。<https://developer.android.com/training/data-storage/manage-all-files>
- API 29 以上を対象にしたアプリは、自分の書き込めるフォルダに置いたプログラムを実行できない。サーバーは、別のプログラムではなくアプリの中で動かす。開発用の道具を後から入れて使うこともできない。<https://developer.android.com/about/versions/10/behavior-changes-10>
- 画面を閉じても動かし続けるには、通知を出し続けるサービスが要る。種類が `dataSync` のものは 24 時間に合計 6 時間まで。<https://developer.android.com/develop/background-work/services/fgs/timeout>

## 今のコードで足りないもの

- サンドボックスが無い。`platform_confine` は Android ではエラーを返す。
- サインイン情報の保存場所が無い。`OsKeyring` は Android ではエラーを返す。
