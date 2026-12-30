# プロジェクト内の .env と鍵ファイルの保護

- **対象と範囲：** プロジェクトの中にある秘密のファイルを、モデルに読ませる前に人に聞く。
- **関連コード：** `core/src/agent_tools/access.rs`（`secret_name`、`secrets_read`、`secrets_in_command`）、`core/src/turn.rs`（`needs`）、`core/src/find.rs`、`core/src/explore.rs`（`permitted`）。
- **根拠の状態：** `UNSUPPORTED_APPROVED`
  - ユーザーの言葉：「プロジェクト内の .env や鍵ファイルの保護は帆kのハーネスの実装見て」「こんなもんの実装に研究調べる必要ないだろ」

## 他のハーネスの実装（コードと公式文書で確認、2026-12-30）

- OpenCode：`*.env` と `*.env.*` を読む前に聞き、`*.env.example` は聞かない。検索の結果と `cat .env` には出てしまう。
- Claude Code：既定では守らない。人が `Read(./.env)` を拒否に書くと、ファイルの道具と `cat` などの分かるコマンドで効く。
- Gemini CLI・Cursor：無視ファイルで除く。Cursor は `.env*` を既定で除く。どちらもターミナルは止めない。
- どれも、既定で `*.pem` や `*.key` を守ってはいない。

OpenCode の「聞く」を採り、抜けていた検索とシェルにも広げた。

## 動作

- 秘密のファイルは名前で決める：`.env`、`.env.*`、`id_rsa`・`id_ed25519`・`id_ecdsa`・`id_dsa`、`*.pem`・`*.key`・`*.p12`・`*.pfx`・`*.kdbx`、`credentials`・`credentials.json`、`.netrc`・`_netrc`・`.git-credentials`。`.env.example`・`.sample`・`.template`・`.dist` は除く。リンクは、リンクの名前と実体の名前の両方で決める。
- `read` と、シェルのコマンドに名前が出るものは、`full` 以外のどのモードでも人に聞く。自動の判定役には任せない。`ls`・`git add`・`echo` など、中身を出さないコマンドは聞かない。
- `find` は、名前は一覧に出すが中身は検索しない。
- 探索・ゴールの確認などの手伝いのモデルは人に聞けないので、読めない。
- 人が `@` や添付で自分から渡したファイルは、そのまま送る。

## 限界

- シェルのコマンドは文字で見る。プログラムが自分で `.env` を開いて表示する場合、`grep -r` のようにフォルダー全体を読む場合、名前を変数で組み立てる場合は分からない。
- MCP サーバーが読むファイルは分からない。

## 検証

- `access.rs` と `find.rs` の単体テスト、`server/tests/turn_tcp.rs` の `files_of_secrets_in_the_project_wait_for_the_person`。
