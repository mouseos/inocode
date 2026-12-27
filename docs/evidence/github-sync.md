# GitHub での設定の共有・チャット履歴のバックアップ・別の PC の操作

- **対象と範囲：** GitHub へのサインイン、非公開リポジトリでの設定の共有、チャット履歴の暗号化バックアップと復元、PC の登録、LLM が別の PC に命令するツール。範囲外：独自の中継サーバー（通信は Tailscale に任せる）、公開リポジトリ、サインイン情報（`auth.json`）・受け口のパスワード・ポート・遠隔のオンオフの共有。
- **根拠の状態：** `UNSUPPORTED_APPROVED`

## 依頼と承認（ユーザーの判断）

- 依頼：「次だが設定共有機能が欲しい。githubログイン機能をつけてレポジトリで管理はどうだろうか？また自分自身のリモートコントロールネットワークを作っておいてPCからも別のinocode PC操作可能にしてほしいし、llmから命令もできるようにして windows機からlinux機でマルチプラットフォームビルドできるのか検証したりする。チャット履歴もgithubバックアップが欲しい。レポジトリは非公開で」
- `gh` を使う案への指摘：「ｇｈなしでoauthじゃできないのか？スマホでgh動かすの？」。`gh` は使わない。
- 承認（2026-12-27）：下の設計案を示し、「この案で作る」（履歴は合言葉で暗号化）と「暗号化なしで作る」から「この案で作る」が選ばれた。
- 適用できる学術研究は確認できていない。研究で裏付けられた機能ではない。

## 設計

1. **サインイン：** GitHub App のデバイスフロー。`gh` も秘密の鍵も要らない。App の権限は Contents の読み書きだけで、利用者が選んだリポジトリにだけ入れる。
2. **設定の共有：** 非公開リポジトリ `inocode-sync` に、プロバイダー、既定のモデル、役割、コンボ、プラグインの一覧を置く。リポジトリが公開なら送らない。両方で変わったときは、どちらを使うか本人が選ぶ。
3. **履歴のバックアップ：** 会話 1 つを 1 ファイルにし、変わった分だけを送る。合言葉から作った鍵で暗号化し、別の PC で復元できる。合言葉を忘れると復元できない。
4. **PC の登録：** 名前、住所、OS を同じリポジトリに置く。通信は Tailscale の上の既存の受け口（[remote-access.md](remote-access.md)）。受け口は PC ごとに本人がオンにするまで閉じたまま。
5. **LLM のツール：** PC の一覧、別の PC でのコマンドの実行、別の PC の inocode への作業の依頼。初めて使う PC では承認を求める。作業中のコードは一時的な git のブランチで渡す。GUI と CUI の両方で使える。

## 仕様（機能の有効性の根拠ではない）

確認日：2026-12-27。

- デバイスフロー：`client_id` だけで使え、`client_secret` は要らない。App の設定で有効にする必要がある。<https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app>
- 利用者のトークンは 8 時間で切れる。デバイスフローで得たトークンの更新にも `client_secret` は要らない。2027-01-05 以降に登録する App は、期限付きのトークンだけになる。<https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/refreshing-user-access-tokens>
- トークンが届くのは、App と利用者の両方が使えるリポジトリだけ（同上）。
- OAuth App で非公開リポジトリを作るには `repo` の範囲が要り、全リポジトリに及ぶ。このため GitHub App を選ぶ。<https://docs.github.com/en/rest/repos/repos>
- App の登録画面は URL の引数で項目を埋められる。デバイスフローの有効化は引数の一覧に無いので、手で印を付ける。<https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-using-url-parameters>

## 実装・検証の状況

未実装。
