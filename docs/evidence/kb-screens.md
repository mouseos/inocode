# 知識ベースの画面（概要・ページ・タグ・チェックリスト・禁止事項・緩和）

- **対象と範囲：**
  - GUI（`gui/`）の知識タブ・根拠タブ・右パネルのチェックリスト・ガードのカードが呼ぶ `inocode/kb/*` を、inocode-server の `kb/*` として受ける。どの要求も、プロジェクトのフォルダを `cwd` で受ける。プロジェクトは、スレッドと同じく `projects` 表のキー（フォルダのパスの文字列）で決める。
  - 新しく保存するもの（版 21 の表）：概要（`kb_overviews`）、ページとその全部の版（`kb_pages`・`kb_page_revs`）、担当ごとのチェックリスト（`kb_checklist`）、禁止事項の緩和（`kb_relaxations`）。
  - 既にあるものを使うもの：
    - 失敗の記録 ＝ プロジェクト（と共有）の教訓（`lesson` のノート）。
    - 承認待ちの候補 ＝ モデルが出した `lesson`・`procedure`・`rule` の候補（`notes/candidates` と同じもの）。承認・却下は `notes/approve`・`notes/reject` と同じく状態を `active`・`retired` にする。
    - 禁止事項 ＝ プロジェクト（と共有）のルール（`rules`）。`must` を `block`、`should` を `warn` として見せる。条件（`match`）はルールの強制の条件（`trigger_tool`・`patterns`）。
    - 記録の却下（`kb/reject`）＝ 教訓を `retired` にし、理由を `note_events` に残す。
  - 要求と結果（結果の形は `gui/tests/fixtures/contract/kb-*.json` と GUI の読み取り側に合わせた）：

| 要求 | 受け取るもの | 返すもの |
|---|---|---|
| `kb/project/get` | `cwd` | `{name, ready: true}`（`name` はフォルダの名前） |
| `kb/overview/read` | `cwd` | `{text, rev, updatedAt}`。無ければ `text: ""`、`rev: "r0"` |
| `kb/overview/write` | `cwd, text, baseRev` | `{rev}`。`baseRev` が今の版と違えば `conflict` |
| `kb/index/get` | `cwd` | `{tags[{tag,count}], unresolvedLinks[{title,fromPages}], activeProhibitions[{id,title,strength,relaxed}], openChecklist[{role,open,total}], pageCount}` |
| `kb/failure/list` | `cwd, query?, status?` | `{failures[{id,title,conditions,body,summary,status,tags}]}`。既定は使っている教訓（`status: "verified"`）、`status: "retired"` で取り下げたもの |
| `kb/candidate/list` | `cwd` | `{candidates[{id,kind,op:"add",title,status,requiresApproval,by,at,target,payload{title,body,text,conditions,summary}}]}`。`kind` は教訓が `failureCase`、ほかは `rule`・`procedure` |
| `kb/candidate/approve`・`reject` | `cwd, id` | `{status:"registered", id, target}`・`{status:"denied"}` |
| `kb/reject` | `cwd, kind:"failureCase", id, by, reason?` | `{}` |
| `kb/prohibition/list` | `cwd, status?` | `{prohibitions[{id,title,reason,strength,match,role:null,status,expires:null,irreversible:false,origin{kind},relaxations[...]}]}`。`status: "active"` で使っているものだけ |
| `kb/prohibition/write` | `cwd, id?, title, reason, strength, match?` | `{id}`。`id` があればそのルールを書き換え、前の本文を `note_events`（`edited`）に残す |
| `kb/prohibition/retract` | `cwd, id` | `{}`（`retired` にする。消さない） |
| `kb/relaxation/add` | `cwd, prohibitionId, effect, allow?, scope, by?, threadId`/`thread_id` | `{id}` |
| `kb/relaxation/revoke` | `cwd, relaxationId`（または `id`） | `{}`（`revokedAt` を付ける。消さない） |
| `kb/page/list` | `cwd, query?, tag?, limit?` | `{pages[{title,tags,by,confirmed,updatedAt,snippet}], nextCursor:null}` |
| `kb/page/read` | `cwd, title` | `{title,body,tags,links[{title,exists}],backlinks,quotes[{sourceRef,sourceTitle,text}],revs[{rev,by,at}],rev,confirmed}` |
| `kb/page/write` | `cwd, title, body, baseRev?, by?, confirm?` | `{title, rev, tags, links, quoteErrors: []}`。`baseRev` なしは新規（同じ題があれば `conflict`）。版が違えば `conflict` |
| `kb/page/delete` | `cwd, title` | `{movedTo:"trash"}`（消した印を付ける。同じ題で作り直せる） |
| `kb/tag/list` | `cwd, prefix?` | `{tags[{tag,count}]}` |
| `kb/checklist/list` | `cwd, role?` | `{roles, items[{id,role,text,when,check,origin,done,doneBy,doneAt}]}`。`role` なしは `roles` の先頭 |
| `kb/checklist/setDone` | `cwd, itemId, done` | `{}` |
| `kb/checklist/write` | `cwd, role, items[{id?,text,when,check,origin}]` | `{items[{id}]}`。担当の項目を全部置き換える（`id` のある項目は済みの状態を残す） |

  - 本文の読み方：タグは本文の `#語`、リンクは `[題]`（`[文](URL)` は除く）、引用は `> quote:〈出典〉: 〈原文〉` の行。タグは大文字小文字と全角半角の英数字を区別しない。
  - ID は画面が文字列で読むので、すべて数字の文字列で返す。受け取るときは文字列でも数でもよい。
  - 知らせ：書き換える要求（概要・ページ・禁止・緩和・チェックリスト・候補・却下）の後に、`thread/status/subscribe` の流れへ `kb_changed` を送る。中身は `params: {cwd, area}`（`area` は `overview`・`page`・`prohibition`・`relaxation`・`checklist`・`candidate`・`failure`）。スレッドの購読（`thread/subscribe`）には送らない。
  - 緩和の効き目：道具の呼び出しをルールで調べるとき（`Store::check_in`）、効いている緩和があれば、そのルールでは止めない（`note_events` に `relaxed` を残す）。
    - `allowOnly`：呼び出しの引数に `allow.commands` のどれかが含まれるときだけ通す（ルールの条件と同じ照合）。`disable`：そのルールを止めない。
    - `request`：そのスレッドで、作ったときの人の最後の発言の後に、人が新しく書くまで。`session`：そのスレッドの間。`always`：取り消すまで、どのスレッドでも。
    - ターンの道具の呼び出しはスレッドを渡すので、3 つとも効く。手伝い役（`explore`）と委任の確認はスレッドを渡さないので、`always` だけが効く。
  - チェックリストの担当（`roles`）：「リード」（スレッドのエージェント自身）、設定のメンバーの名前、項目のある担当の順。
  - スラッシュコマンド（CUI の対）：`/kb`（概要と索引、`/kb overview 〈文〉` で概要を書き換え）、`/kb pages [語]`、`/kb page 〈題〉`、`/kb write 〈題〉\n〈本文〉`、`/kb delete 〈題〉`、`/kb tags`、`/kb checklist [担当]`、`/kb add 〈担当〉 〈文〉`、`/kb remove|done|undo 〈番号〉`、`/kb prohibit block|warn 〈題〉\n〈理由〉`、`/kb relax 〈ルール〉 request|session|always 〈コマンド〉`、`/kb revoke 〈番号〉`、`/kb candidates`、`/kb approve|reject 〈番号〉`。失敗の記録と禁止事項の一覧・取り下げは、既にある `/notes`・`/rules` で行う。
  - 範囲外（作っていない。GUI の契約の文書にはあるが、この版では受けない）：
    - `inocode/knowledge/list`：GUI に呼び出し元が無い（模擬の試験だけ）。
    - 引用の照合（`matches`、`quoteErrors`）：出典の本文を保存する仕組みが無い。`matches` は返さず、`quoteErrors` は常に空。
    - モデルによるページ・チェックリストの提案（`by: "model"` の書き込み、`checklistItem`・`overviewAppend`・`page`・`fact` の候補）。ページは人の書き込み（`by: "user"`）だけを受ける。
    - チェックリストの `check: "machine"`（ハーネスが見て自動で済みにする項目）と、チェックリストのモデルへの注入。
    - 禁止事項の `role`・`expires`・`irreversible: true`、正規表現の条件（`re:`）、`origin.kind: "ledger"` の原文の照合。渡されると `invalid_params`。
    - 緩和の `warnOnly`・`until`、`by: "user-text"`（原文参照つきの緩和）。渡されると `invalid_params`。
    - `kb/reject` の `failureCase` 以外の種類（ページの最後のモデルの版を取り消すことなど）。
    - ページ一覧の続き（`cursor`）。`limit`（1〜500、既定 50）までを返し、`nextCursor` は常に `null`。
- **関連ソースコード：**
  - `core/src/kb.rs`：`Core::kb_request`（全要求）、`Kb`（各要求）、本文の読み取り（`tags`・`links`・`quotes`・`snippet`）、`relaxed`（ルールの照合で使う）、`Core::kb_items`。
  - `core/src/rules.rs`：`Store::check_in`（緩和を見るルールの照合。`check` はスレッドなしで呼ぶ）、`fires`、`record_event`。
  - `core/src/turn.rs`：`answer_checked` が `check_in` にスレッドを渡す。
  - `core/src/store.rs`：`SCHEMA_V21`。
  - `core/src/lib.rs`：`Activity::Notice`（`kb_changed`）、`EventPayload::params`・`EventPayload::notice`。
  - `core/src/commands.rs`：`/kb`（`kb_command`）。
  - `server/src/lib.rs`：`kb/` で始まる要求の受け口、`relay_threads` の `kb_changed`。
  - テスト：`server/tests/kb_tcp.rs`（`overview_pages_tags_index_and_checklists_are_kept_by_project`、`prohibitions_relaxations_failures_and_candidates_come_from_rules_and_notes`、`the_kb_command_reads_and_changes_the_threads_project`）、`core/src/kb.rs` の `tags_links_and_quotes_are_read_from_a_page`、`a_match_is_commands_or_a_tool_and_its_patterns`、`relaxations_let_their_commands_past_a_rule_while_in_force`。
- **根拠の状態：** UNSUPPORTED_APPROVED。研究根拠：未確認。画面の要求に合わせて作った機能で、効き目を示す学術研究は調べていない。
- **ユーザーの承認：** 2026-12-11。リードからの質問（AskUserQuestion）で、ユーザーが「KB のページ類」（知識タブの概要・ページ・タグ・チェックリスト・緩和・索引・プロジェクト、ほかの KB 画面の要求）を選んだ。
  - 次のことは、作業者（Claude）が決めた：
    - 失敗の記録・候補・禁止事項を、既にある教訓・ノートの候補・ルールで表すこと。`must`↔`block`、`should`↔`warn` の対応。
    - 禁止事項の理由を、ルールの本文の 2 行目以降とすること。
    - `warn` の禁止事項は強制しない（条件は保存するが、強制の状態は付けない）。`block` で条件があれば強制する。モデルが提案した強制（`candidate`）は、人が条件を変えないかぎり提案のままにする。
    - 緩和の `request` の終わりを「そのスレッドで人が次に書くまで」とすること。
    - チェックリストの担当に「リード」とメンバーの名前を出すこと（担当が 1 つも無いと、画面から項目を足せないため）。
    - 知らせの名前 `kb_changed` と `area` の値、`conflict` の誤りの名前。
- **検証：**
  - 上のテストで確かめること：概要の版と競合、ページの新規・版・競合・確認済み・削除と作り直し、タグ・リンク・逆リンク・引用、一覧の語とタグの絞り込み、タグの数、索引、チェックリストの置き換え・済み・機械の項目の拒否、別のフォルダは別のプロジェクトであること、`kb_changed` の知らせ、教訓の一覧・候補の承認・却下、禁止事項の作成・書き換え・取り下げ・別のプロジェクトからの拒否、緩和の追加・一覧・取り消し、`/kb` の各操作、緩和が効いている間だけ呼び出しを通すこと（`request`・`session`・`always`、取り消し後）。
  - テストは機能の正しさを確かめるもので、使う人にとっての効き目を示すものではない。
