# Claude Code 形式のスキル・コマンド・担当者のフォルダ

- **対象と範囲：** プロジェクトと利用者のフォルダに置いた、プラグインに入っていないスキル（`skills/<名前>/SKILL.md`）、自作スラッシュコマンド（`commands/<名前>.md`）、自作の担当者（`agents/<名前>.md`）を読むこと。`.inocode/` に加えて、Claude Code の `.claude/` も読む。範囲外：プラグインの `agents/`・`hooks/` の読み込み（`plugin-mechanism.md` のとおり使わない）、担当者を専用の道具で呼ぶ形（会社の担当者として呼ぶ）。
- **関連コード：** `core/src/plugins.rs`（スキルのフォルダを読む `skills_in`、モデルに見せる一覧 `render_skills`）、`core/src/commands.rs`（`Registry::load`、定義元 `Origin`）、`core/src/company.rs`（担当者ファイルを読む `agent_files`、`Core::company`）、`core/src/turn.rs`（担当者が使える道具の制限）、`core/src/agent_tools/access.rs`（利用者のスキルのフォルダを読めること）。
- **根拠の状態：** UNSUPPORTED_APPROVED。学術的な裏付けは調べていない（ほかのハーネスの形式に合わせる機能）。
- **学術的な主張・不足点：** 適用可能な学術研究を確認できていない。
- **その他の根拠：** Claude Code の形式（`.claude/skills/<名前>/SKILL.md`、`.claude/commands/<名前>.md`、`.claude/agents/<名前>.md` の front matter `name`・`description`・`tools`・`model` と本文）。
- **ユーザーの承認（2026-11-29）：**
  - 足りない機能の候補の問いで「プロジェクト内のスキル」「自作スラッシュコマンド」「自作サブエージェント」を選んだ（研究の裏付けなしで作ってよいという承認として記録すると問いに書いた）。
  - 読む場所：「プロジェクトと利用者の両方」（プロジェクトの `.claude/`・`.inocode/`、利用者の `~/.claude/`・`~/.inocode/`）。
  - 担当者の呼び方：「会社の担当者」（今の `delegate`・`review` の社員として並べる）。
  - 担当者のモデル：「provider 欄を足す」（inocode 独自の `provider` 欄も読み、無ければ主と同じプロバイダ）。
  - リポジトリの担当者ファイルの承認：「承認なし」（置いてあればすぐ使う）。

## 決まり

### フォルダ

| 種類 | 利用者 | プロジェクト |
|---|---|---|
| スキル | `~/.inocode/skills/<名前>/SKILL.md`、`~/.claude/skills/<名前>/SKILL.md` | `.inocode/skills/…`、`.claude/skills/…` |
| コマンド | `~/.inocode/commands/<名前>.md`、`~/.claude/commands/<名前>.md` | `.inocode/commands/…`、`.claude/commands/…` |
| 担当者 | `~/.inocode/agents/<名前>.md`、`~/.claude/agents/<名前>.md` | `.inocode/agents/…`、`.claude/agents/…` |

- `~/.inocode` はデータベースのあるフォルダ（`settings.json` の隣）。`~` は `USERPROFILE`、無ければ `HOME`（ほかの場所と同じ探し方）。
- 同じ定義元（利用者・プロジェクト）で同じ名前が `.inocode/` と `.claude/` の両方にあれば `.inocode/` を使う（工学上の選択。inocode 専用の書き方を優先する）。

### スキル

- モデルに毎回送る状態の文に、プラグインのスキルと並べて「名前: 説明（SKILL.md のパス）」を出す。名前は `user:<名前>`・`project:<名前>`。
- コマンドとしても呼べる：`/user:<名前>`・`/project:<名前>`（短い名前はほかと重ならないとき）。中身はプラグインのスキルと同じく「SKILL.md を読んで従え」という指示。
- 利用者のスキルのフォルダ（`~/.inocode/skills`・`~/.claude/skills`）は、承認なしで読める場所に入れる（`~/.claude` は秘密の場所の一覧にあるが、`skills` の下だけ開ける）。プロジェクトのスキルはプロジェクトの中なのでもともと読める。

### コマンド

- 今の `/user:<名前>`・`/project:<名前>` に、`.claude/commands` の分を足す。形式は同じ（`description`・`argument-hint`、本文の `$ARGUMENTS`）。

### 担当者

- front matter：`name`（無ければファイル名）、`description`、`tools`（`,` 区切りの文字か一覧）、`model`、`provider`（inocode 独自）、`effort`（inocode 独自）。本文は担当者への指示。
- 会社の社員として、設定の `members` の後に並べる。名前の決まりは社員と同じ（1〜64 文字の英数字と `-`・`_`・`.`）。設定の社員と同じ名前、先に読んだ担当者と同じ名前のものは外し、ターンの `warnings` に書く。読む順：プロジェクトの `.inocode`、プロジェクトの `.claude`、利用者の `.inocode`、利用者の `.claude`（Claude Code と同じくプロジェクトが先）。
- プロバイダとモデル：`provider` があればそれ、無ければ主（ターンのモデル）のプロバイダ。`model` が無いか `inherit` なら主のモデル。それ以外は書かれたまま使う（`sonnet` のような短い名前は、そのプロバイダが受け付けなければ要求が誤りになる）。
- 許可リスト：承認なしの判断により、担当者ファイルの社員は許可リストに書かなくても呼べる（設定の社員は今までどおり許可リストに従う）。
- 道具：`tools` を書けば、その担当者のターンはその道具だけを持つ（送る道具の一覧から外し、呼ばれても実行しない）。Claude Code の名前は inocode の道具に読み替える：`Read`→`read`、`Write`→`write`、`Edit`→`edit`、`MultiEdit`→`edits`、`Bash`→`shell`・`job`、`Grep`・`Glob`→`find`、`WebFetch`→`fetch`、`WebSearch`→`search`。inocode の道具の名前と MCP の道具の名前（`mcp__…`）はそのまま。知らない名前は無視してターンの `warnings` に書く。書かなければ社員と同じ道具。
- 役割：`description` を一覧の役割に、本文を最初のメッセージの役割の指示に使う。

## 実装・検証の状況

- 実装済み。
- 単体（`core/src/commands.rs`）：`own_commands_and_skills_are_read_from_inocode_then_claude_folders`（`.inocode` と `.claude` の両方、同じ名前は `.inocode`、スキルがコマンドになり状態の文に出る）。
- 単体（`core/src/company.rs`）：`an_agent_file_gives_its_fields_and_tools_as_inocode_names_them`（front matter、`inherit`、`,` 区切りと `- ` の一覧、Claude Code の名前の読み替え、知らない名前）、`agent_files_of_the_project_come_first_and_a_name_is_kept_once`。
- 結合（`server/tests/company_tcp.rs` の `an_agent_file_of_the_project_is_a_member_with_only_its_tools`）：プロジェクトの `.claude/agents/scout.md`（`provider`・`model`・`tools: Read`）が、許可リストが空でも社員として `delegate` の説明に載り、社員の要求は `read` の道具だけを持ち、本文の指示が最初のメッセージに入り、`write` の呼び出しは実行されない。
- 試験では、試験を走らせる人の `~/.claude` が入らないよう、home を空のフォルダにする（`server/tests/support/mod.rs` の `isolate_home`。模擬の提供元で試験のサーバーを開くとき。本物の提供元の試験は人の認証情報を使うので除く）。
- 未検証：本物のモデルでの動き。`sonnet` などの短いモデル名の読み替えはしていない（そのプロバイダが受け付けなければ要求が誤りになる）。
