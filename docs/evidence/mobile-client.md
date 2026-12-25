# スマホ用のクライアント（Android）

- **対象と範囲：** 同じ Slint の画面を使う、リモート操作専用の Android アプリ（APK）。`inocode-server` は入れない。範囲外：iPhone 版、閉じている間の通知、ストアでの公開。
- **関連コード：** 未実装。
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
- **同じファイルの `MotionAction::Scroll` は `todo!()`**。マウスのホイールの出来事が来ると、アプリが落ちる。エミュレーターの確認ではホイールを使わない。マウスをつないだ端末では、実際に落ちるおそれがある。
- `android:allowBackup` の既定は `true`。パスワードを含むので `false` にし、`dataExtractionRules` でも外す。<https://developer.android.com/identity/data/autobackup>

## 実装・検証の状況

- 未実装・未検証。この PC に Android SDK と NDK はあるが、Rust の Android 用部品とエミュレーターの OS イメージは無い。
- 確認の方法：APK のビルド、エミュレーターでの起動・日本語の入力・戻る・回転・復帰後の再接続。実機とスマホの Tailscale は、別に確かめる。
