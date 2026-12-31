# 次のターンとして送る文の列

- **対象と範囲：**
  - ターンが走っている間に、人は文を列に並べられる。列はエンジンが持ち、データベースに保存する（版 17 の `queue` 表）。サーバーを起動し直しても残る。
  - 要求（どれも `thread_id` が要る）：
    - `thread/queue/add {thread_id, prompt, attachments?, mentions?}`：列の最後に足す。`attachments` と `mentions` は `turn/start` と同じ形で、形の誤りはこの時に断る。中身を読むのは、その文のターンを始めるとき。列の一覧には入れない。`{queue_id, queue}` を返す。ターンが走っていなければ、すぐに列の先頭を送る。
    - `thread/queue/list {thread_id}`：`{queue: [{queue_id, prompt, created}]}`。送る順。`created` はミリ秒の時刻。
    - `thread/queue/update {thread_id, queue_id, prompt}`：文を書き直す。`{queue}` を返す。
    - `thread/queue/delete {thread_id, queue_id}`：列から外す。`{queue}` を返す。
    - `thread/queue/reorder {thread_id, queue_ids: [...]}`：並べ替える。`queue_ids` は、今の列の id をちょうど 1 回ずつ並べたものでなければならない。`{queue}` を返す。
    - `thread/queue/start {thread_id}`：ターンが走っていなければ、列の先頭を今送る。`{started}`（送らなかったら `false`）。
    - 空の文、無い `queue_id`、id の足りない・重なる並べ替えは `invalid_params`。無いスレッドは `unknown_thread`。
  - 自動で送る：ターンが `completed` か `length` で終わると、列の先頭を列から外し、新しいターンとして送る。スレッドに保存した承認の方式（無ければ既定）で走る。
    - どのターンの後でも同じ：`turn/start`、`command/run` が始めたターン、列から送ったターン。
    - 列から送ったターンには、頼んだ接続が無い。エンジンの中の別のタスクで走り、そのイベントは `thread/subscribe` で画面に届く。止めるには `turn/interrupt` を使う。
    - 「走っていないか確かめる → ターンを始める（`begin_turn`）→ 先頭を外す」を 1 つのロックの中で行う。列を変える要求も同じロックを取る。ターンを始められなかったときは、文は列に残る。同時に足したりターンが終わったりしても、文が消えることも、ターンが 2 つ始まることもない。
  - 画面への知らせ：`thread/subscribe` に `queue` のイベント（`thread/queue/list` と同じ形の `queue`）を送る。足す・書き直す・外す・並べ替える・送るために先頭を外す、のたびに、列の全体を送る。購読を始めたとき、列が空でなければ、始めの `status` のすぐ後に送る。
  - 自動の送信の失敗：ターンの後や `thread/queue/add` の直後に自動で送れなかったとき（プロバイダの設定が無い、添付したファイルが読めない、モデルが画像を読めないなど）、文は列に残し、`queue_failed` のイベント（理由の `error`）を送る。
    - `thread/subscribe` の購読者に送る。GUI は、開いているスレッドのチャットに理由の行を出す。
    - 終わったターンを `turn/start`・`command/run` で頼んだ接続にも、そのターンの `completed` の前に送る。`inocode-server run` は理由を標準エラーに書く（`--json` ではイベントも標準出力に書く）。このため `completed` は、次の文を送り始めるか、送れないと分かるまで待つ。
    - `thread/queue/start` の失敗は、その要求の誤りとして返すだけで、`queue_failed` は送らない。
  - GUI のチャットには、列の文を、サーバーが送るために列から外した後に出す。送れなかった文は列にだけ残る。
    - 見分け方：サーバーが先頭を外すのは、ターンの確保（`status` が `idle` から変わる）と `turn_started` の間だけ。GUI は、自分が `turn/start` を頼んでいないときに、この間の `queue` で先頭が消えたら、送られたとみなす。人が列から外した文は出さない。
    - もう一方のプロトコルのサーバー（`INOCODE_WS_URL`・`INOCODE_STDIO=1`）につないだときは、`thread/queue/start` が成功したら出す。
  - スレッドを消すと列も消える。フォークでは列を写さない。巻き戻し（`thread/rewind`）では列を残す（列の文は、これから送るために書いたもので、消した発言のためのものではないため）。
  - 範囲外：
    - `turn/steer`（走っているターンに文を差し込む）は今のまま。
    - 画面の操作（どのキーで列を開くかなど）。
    - スラッシュコマンドからの操作。
  - 限界：
    - `queue_failed` は保存しない。失敗の後に購読を始めた画面には、残った列だけが届く。`thread/queue/start` を送ると理由が誤りとして返る。
    - `inocode-server run` は頼んだターンの終わりで終わるので、知らせるのはその直後の送信の失敗だけ。
    - `thread/queue/add` は、すぐに送れなくても成功を返す（理由は `queue_failed` で届く）。
    - 圧縮（`/compact`）の後には列を送らない。圧縮の間に足した文は、次の `thread/queue/start` か `thread/queue/add` を待つ。
    - ターンが終わってすぐに列の先頭が送られるので、その直後の `turn/start` は `turn_running` で断られることがある。
- **関連ソースコード：**
  - `core/src/queue.rs`：`Core::queue`・`add_to_queue`・`update_queued`・`delete_queued`・`reorder_queue`・`start_queue`・`after_turn`、送る処理 `send_queued`・`run_queued`、自動の送信と失敗の知らせ `send_unasked`。
  - `core/src/lib.rs`：`Activity::Queue`・`Activity::QueueFailed`、`EventPayload::queue`・`EventPayload::queue_failed`、`Core` の `queue_lock`。
  - `core/src/store.rs`：`SCHEMA_V17`（`queue` 表）、`SCHEMA_V30`（`queue.files`）。
  - `core/src/store_threads.rs`：`Queued`、`Store::queue`・`add_to_queue`・`update_queued`・`delete_queued`・`reorder_queue`、`delete_session`（列も消す）。
  - `server/src/lib.rs`：`queue_request`、`run_turn`（`end_turn` の後に `after_turn`）、`relay_threads`（`queue`・`queue_failed` のイベント、購読の始めの列）。
  - `server/src/run.rs`：`turn`（`queue_failed` を標準エラーに書く）。
  - `gui/src/client/ino.rs`：`thread_event`（`queue_failed` をチャットの行にする。送られた文を `thread/queue/sent` で画面に知らせる）。
  - `gui/src/prompts.rs`：`on_turn_done`、`on_notify`（送られた文をチャットに出す）。
  - テスト：`server/tests/turn_tcp.rs` の `messages_queued_while_a_turn_runs_are_sent_as_the_next_turns_in_their_order`、`the_queue_starts_when_idle_waits_after_an_interrupt_and_is_kept_in_the_store`、`a_queued_message_is_sent_with_its_files`、`a_queued_message_that_cannot_be_sent_tells_why_and_stays_queued`。`server/tests/run_command.rs` の `a_queued_message_that_cannot_be_sent_after_the_turn_is_told`。`gui/src/client/ino.rs` の `a_queued_message_that_cannot_be_sent_is_told_in_the_chat`。`gui/src/ui_tests.rs` の `a_queued_message_is_not_in_the_chat_before_it_is_sent`。`core/src/store.rs` の `a_queue_is_kept_on_rewind_not_forked_and_deleted_with_its_thread`。
- **根拠の状態：** UNSUPPORTED_APPROVED。画面の操作で、効き目を測る学術研究は当てはまらない。調べたのは、ほかのハーネスの実装だけ。
- **ユーザーの承認：** 2026-11-27。
  - 足りない機能の洗い出しで「急ぐ群から順に」と答えた。
  - 「⑥ 動いている間に列に並べた文は、今のターンが終わったらどうしますか？」に「自動で順に送る（ターンが終わるたびに、列の先頭を次のターンとして送る。列はエンジンに保存し、一覧・書き直し・削除・並べ替えができる。Codex・Claude Code・opencode と同じ）」と答えた。
  - 次のことは、作業者（Claude）が決めた：
    - 中断（`cancelled`）や失敗（`failed`）で終わったターンの後は、列を送らず、`thread/queue/start` か次の `thread/queue/add` を待つ。
    - ターンが走っていないときに足すと、すぐに送る。
    - 要求の名前と引数、`thread/queue/start` の結果 `{started}`、書き直し・削除・並べ替えの結果に列を返すこと、イベントの名前 `queue`。
    - 巻き戻しでは列を残すこと。

## ほかのハーネス（2026-11-27、作業を頼んだ側から伝えられた内容。inocode の作業者は直接読んでいない）

| ハーネス | 列 |
|---|---|
| Codex（上流） | `thread/queue/add`・`list`・`update`・`delete`・`reorder`・`start` と、通知 `thread/queue/changed`（実験的） |
| Claude Code | 作業中に打った文を列に並べ、今の道具の呼び出しの後に送る。上矢印で取り戻して書き直せる |
| opencode | 保存される受け箱（inbox）があり、差し込み（steer）か列（queue）で届ける。`GET`・`DELETE`・`PATCH /api/session/:id/inbox` |

## 検証

- 上のテストで確かめたこと：
  - ターンの間に 3 つ足し、並べ替え、1 つを書き直し、1 つを外すと、それぞれの結果と、購読の `queue` のイベントが、その時の列になる。
  - 走っていたターンが終わると、残った 2 つが、並べ替えた順に、1 つずつ別のターンとして送られる。購読には `turn_ended`、`queue`（先頭を外した列）、`turn_started`、`turn_ended` の順に届く。模擬プロバイダは 3 つの要求を受け、2 つ目には 2 つ目の文だけ、3 つ目には書き直した文が入り、外した文はどれにも入らない。
  - 空の文、無いスレッド、`thread_id` が無い、無い `queue_id`、`queue_id` が無い、id の足りない・重なる・違う並べ替え、配列でない `queue_ids` は断られる。
  - ターンが走っていないときに足すと、すぐに送られる。
  - 列から送ったターンを `turn/interrupt` で止めると、残った文は送られず、データベースを開き直しても列に残っている。後から購読した画面には、`status` の後に列が届く。`thread/queue/start` で送られ、列が空なら `{started: false}`。
  - データベースで、巻き戻しでは列が残り、フォークには写らず、スレッドを消すと列も消える。
  - 添付したファイルが無い文は、ターンの後も、ターンが走っていないときに足した後も、送られずに列に残り、理由が `queue_failed` で購読者に届く。ターンを頼んだ接続には `completed` の前に届き、`inocode-server run` は理由を標準エラーに書いて成功で終わる。
  - GUI の接続の処理は、`queue_failed` を、理由の入ったチャットの行のイベントにする。
  - GUI は、列の先頭の送信に失敗しても、その文をチャットに出さず、列に残す。送られた文は 1 回だけ知らせ、ターンの間に人が外した文は知らせない（画面と接続の処理を別々に、作ったイベントで確認）。
  - 本物の `inocode-server` につないだ GUI で、無い画像を付けた文を列に足すと、チャットに理由の行が出て、文は列に残る（2026-12-31）。
  - 同じ GUI で、列から送られた文はチャットに 1 回だけ出て、まだ送られていない文は列にだけ出る（2026-12-31）。
- 確かめていないこと：
  - 本物のサーバーにつないだ GUI の画面で、ターンが完了した直後の自動送信が失敗したときに、その文がチャットに出ないこと。別のサーバーにつないだときの表示。
  - プロバイダの設定が無い、モデルが画像を読めない、という理由での `queue_failed`（同じ道を通るが、試験は読めないファイルだけ）。
  - `length` で終わったターンの後に送ること（`completed` と同じ道を通るが、試験は `completed` だけ）。
  - 失敗したターンの後に送らないこと（中断と同じ道を通るが、試験は中断だけ）。
  - `command/run` が始めたターンの後に送ること。
  - スレッドに保存した承認の方式で走ること。
  - 足すのとターンの終わりが本当に同時に起きる場面（ロックで守るが、その順を作る試験はない）。
  - サーバーを起動し直した後に、残った列を送ること（起動し直しただけでは送らない。次の `thread/queue/start` か `thread/queue/add` を待つ）。
  - 画面からの使いやすさ。
