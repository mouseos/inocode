# OpenAI 互換の接続先を自分で足す

- **対象と範囲：** OpenAI の Chat Completions 形式で答える接続先（OpenAI の API、ほかの会社の互換サービス、このコンピューターで動く opencodex など）を、名前・ベース URL・API キーで登録して使う。
- **関連コード：** `core/src/settings.rs`（`Provider::key_optional`）、`core/src/lib.rs`（`client`）、`core/src/llm.rs`（`with_bearer`）、`core/src/commands.rs`（`/providers add`）、`gui/src/accounts_page.rs`・`gui/ui/accounts_page.slint`（登録・編集・削除）、`gui/src/client/ino_rpc.rs`。
- **根拠の状態：** UNSUPPORTED_APPROVED。接続先を自分で選べることの有効性を示す研究は調べていない。形式は公式の仕様に従う。
- **ユーザーの承認：** 2026-12-22。「通常のopenaiエンドポイント自分でセットできるようにして。そうすればいろんなサービス使えるしopencodex連携もできる。」

## 仕様の出典

- Chat Completions と `GET /models`、`Authorization: Bearer`：https://platform.openai.com/docs/api-reference/chat 、 https://platform.openai.com/docs/api-reference/models
- opencodex の接続先は `http://localhost:10100/v1`：`refs/opencodex/README.md`（「Any other tool」）。既定ではこのコンピューターだけで待ち受ける。

## 実装の選択

- 画面から足す接続先の種類は `openai`（Chat Completions）。互換サービスに広く共通するため。Responses 形式だけの接続先は `/providers add 〈id〉 responses 〈URL〉` で足す。
- キーを省けるのは、接続先がこのコンピューター（`localhost`・`127.0.0.1`・`[::1]`）のときだけ。そのとき `Authorization` は送らない。キーを保存すると次の要求から使う。外の接続先はキーが必須。
- `http://` もこのコンピューターだけ（キーと会話を平文で外に出さないため）。家庭内の別の機械は `https` が要る。
- 画面の `openai`・`claude` などはログインするプロバイダーの名前なので、同じ名前で足すと id に `-api` を付ける。
- 保存のあと、モデルの一覧を読む。読めなければ、その理由を出す。

## 検証

- `server/tests/settings_tcp.rs` の `an_endpoint_on_this_machine_works_without_a_key_until_one_is_stored`：`/providers add` で足し、キー無しで一覧とターンが通り、`Authorization` を送らない。キーを保存すると送る。`a_thread_keeps_the_default_it_started_with`：外の接続先はキーが無いと選べない。
- `gui/src/accounts_page.rs` の `endpoint_tests`：id の付け方、URL とキーの確かめ方。
- 本物の `inocode-server` と、このコンピューターで動く opencodex で確かめた（2026-12-22）：GUI のフォームからキー無しで登録し、107 モデルが一覧に出て、チャットで選べた。CUI の `/providers add`・`remove` も通った。
- 同じ日に、ユーザーの許可を得て opencodex へ実際のターンを送った。`anthropic/claude-haiku-5-5` と `gpt-6-luna` のどちらも opencodex に届いたが、opencodex 側のサインイン切れで HTTP 401（`Not logged in to anthropic`、`Codex main account needs sign-in`）になり、その理由が inocode に出た。
- 同じ日に、許可を得て `logfare/logfare/shut-down`（opencodex の一覧にある唯一の Logfare のモデル）へも 1 回送った。HTTP 405（`The provider rejected the request.`）で断られ、答えは返らなかった。名前からサービスの終了が疑われるが、確かめていない。
- opencodex 側でログインし直したあと、`anthropic/claude-haiku-5-5` と `gpt-6-luna` へ CUI から 1 回ずつ送り、どちらも頼んだとおり「OK」と答えた。短い返事だけで、ツールの呼び出しは試していない。
- 未検証：実際のモデルでのツールの呼び出し、GUI からの実際のターン、GUI の画面での編集・削除、本物の API キーの保存。
