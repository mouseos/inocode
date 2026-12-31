# シェルの命令を OS のサンドボックスに閉じ込める

- **対象と範囲：** `shell` の道具で実行する命令が書き込める場所を、プロジェクトのフォルダーとスレッド専用の一時フォルダー（ログのフォルダーの `tmp`）に限る。Linux・macOS・Windows。読み取りは、inocode 自身のフォルダー（`~/.inocode`、認証情報とサーバーの合言葉がある）だけを、OS が許す範囲で禁じる（`server-auth.md`。Windows は AppContainer と DACL、Linux は bwrap のときだけ、macOS はプロファイル）。Windows では仕組みの都合で、許した場所（下記）以外の読み取りもできない。範囲外：ネットワーク・ほかのプロセスの制限、inocode 自身の edit・write（サーバーの中で動く）、写しと巻き戻し、命令の文字列による判定。
- **関連コード：** `core/src/sandbox/`（`mod.rs` が共通の入口、OS ごとに `linux.rs`・`macos.rs`・`windows.rs`）、`core/src/shell.rs`（命令を `sandbox::confine` に通す）、`server/src/main.rs`（`sandbox-run` で自分を実行役として起動、`INOCODE_SANDBOX=off`）。
- **根拠の状態：** UNSUPPORTED_APPROVED
- **ユーザーの承認：**
  - 2026-11-19、DSH のサンドボックスを MIT の表示つきで移植する案に「承認。違うOSの機能はできれば並列に作って早く仕上げて」。
  - 2026-12-11、Windows の閉じ込めを AppContainer で作り直す案に「安全装置を作り直す (推奨)」。理由：旧方式がプロジェクトに付けた Low のラベルがプロジェクト内の実行ファイルにも引き継がれ、ユーザーが普通に起動した `target\gui\inocode-desktop.exe` も Low 整合性で動き、`~/.inocode/server-token` を読めず、サーバーが `~/.inocode` に書けなかった（このマシンで、リポジトリ内に写した whoami.exe が S-1-16-4096 を報告することで確認）。

## 方式

- 移植元：DeepSeek Harness（[deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness)、コミット 39163dd30f703a79079e2d2446545cff3c453738、MIT）の `packages/sandbox/`。表示は `THIRD_PARTY_NOTICES.md`。
- OS ごと（DSH と同じ）：
  - Linux：bwrap が使えればそれで、なければ Landlock（実行役が自分に Landlock をかけてから命令を起動する）。
  - macOS：Seatbelt（`sandbox-exec` とプロファイル）。
  - Windows：AppContainer（DSH の方式ではない。下記）。実行役が命令を AppContainer の中で起動する。
- 閉じ込めるかどうかは、設定の `server.sandbox` を `settings/set` で変えると、それ以後に始める命令から効く（`--sandbox` で起動したときはコマンドラインが勝つ）。
- 閉じ込められないときは命令を実行しない（DSH と同じ）。`INOCODE_SANDBOX=off` で閉じ込めをやめられる。
- 実行役の失敗は `inocode-sandbox:` で始まる文を出し、終了コード 127 で終わる。

## 学術的な主張・不足点

- OS のサンドボックスがエージェントの事故を減らすことを、直接比べた研究は確認できていない。
- 関係する資料（査読前を含む）：
  - Fault-Tolerant Sandboxing for AI Coding Agents（arXiv 2512.12806、査読前）：危険な命令の遮断と、ファイルの写しからの巻き戻し。10 場面だけの小さな評価。
  - AgentSpec（ICSE 2026）：実行時に機械的に強制すると、危険な実行の 90% 超を防いだ（文字列の規則による強制で、OS のサンドボックスではない）。

## その他の根拠（研究ではない）

- 公開されている実装の先例：DSH（Linux・macOS・Windows）。DSH の `SAFETY.md` は「隔離は保証しない」と書いている。
- DSH が認める限界（移植後も同じ）：読み取り・ネットワーク・プロセスの見え方は制限しない。Windows の制限付きトークンは書き込みしか絞れない。

## OS ごとの実装上の決定（このプロジェクトの判断）

- Linux（`linux.rs`）：
  - bwrap が PATH にあり、試しの起動（5 秒まで、プロセスごとに 1 回）が通れば bwrap。`/` を読み取り専用、`/tmp` は使い捨て、2 つのフォルダーだけ書き込み可。
  - なければ実行役が no-new-privs と Landlock を自分にかけてから命令を exec する。DSH の `landlock-run`（C）を `libc` で移植した。
  - DSH との違い：Landlock では実の `/tmp` への書き込みを許さない（約束の 2 つのフォルダーに合わせた）。古い Landlock の ABI では一部だけの強制になり、そのことを `inocode-sandbox:` の 1 行で出す（DSH と同じく実行はする）。
- macOS（`macos.rs`）：`/usr/bin/sandbox-exec -p <プロファイル>`。`(allow default)(deny file-write*)` に、`/dev/null` と 2 つのフォルダー（実体のパス）の書き込みを足す。DSH が許す `/tmp` は許さない。
- Windows（`windows.rs`）：
  - 実行役が、固定の名前 `inocode.sandbox` の AppContainerで命令を起動する。`STARTUPINFOEX` に `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` を付けて `CreateProcessW`。kill-on-close の Job、Ctrl+C の扱い、終了コード、`inocode-sandbox:` の文は前と同じ。
  - AppContainer のプロセスは、ファイルの DACL がそのパッケージ SID・持っているケーパビリティの SID・ALL APPLICATION PACKAGES のどれかを許すときだけ、そのファイルに触れる（Microsoft の [AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)）。必須ラベルはユーザーのフォルダーに一切付けない。Windows のパッケージの LocalState フォルダーと同じく、S-1-15-… の SID への ACE だけで許す。
  - 書き込み：プロジェクトのフォルダーと一時フォルダーに、それぞれのパスから求めた独自のケーパビリティ SID（`DeriveCapabilitySidsFromName("inocode.sandbox.write.<SHA-256 の先頭 16 バイト>")`、一時フォルダーは名前に `temp` を混ぜる）への、下に引き継ぐ許可（`WRITE_DAC`・`WRITE_OWNER` 以外のすべて）を付ける。命令には自分の 2 つのフォルダーのケーパビリティだけを渡す。旧方式もフォルダーごとの SID だったので、ある命令が前に使われた別のプロジェクトに書けることはない（すべてをパッケージ SID 1 つに許すと、それができてしまう）。
  - 読み取り：システムのフォルダーは、もともと ALL APPLICATION PACKAGES に許されている。それ以外に、次の場所のうちパッケージ SID も ALL APPLICATION PACKAGES も読めないものに、パッケージ SID への読み取り・実行の許可（下に引き継ぐ）を付ける：`PATH` の各フォルダー、`CARGO_HOME`（なければ `~/.cargo`）、`RUSTUP_HOME`（なければ `~/.rustup`）、`GIT_CONFIG_GLOBAL`、`XDG_CONFIG_HOME/git`（なければ `~/.config/git`）、`~/.gitconfig`、`PSModulePath` の各フォルダーとその下の各モジュールのフォルダー、Windows PowerShell のモジュール解析キャッシュのフォルダー（`PSModuleAnalysisCachePath` のファイルのフォルダー、なければ `%LOCALAPPDATA%\Microsoft\Windows\PowerShell`）。ドライブのルートと、ユーザーのプロファイルを含むフォルダー（プロファイル自身も）は、下のすべてに届くので除く。DACL を変えられない場所（ほかの所有者のもの）は黙って飛ばし、命令はそこを読めない。
    - キャッシュを読めないと、PowerShell 5.1 はコマンドを探すたびに入っているモジュールをすべて調べ直す。GitHub の Windows ランナー（AWS・Az・Microsoft Graph などのモジュール入り、キャッシュは `C:\PSModuleAnalysisCachePath`）では、AppContainer の中で約 20 秒調べたあと、自分のモジュールに着く前に `Get-ChildItem` などを「not recognized」とした（2026-12-14、`Trace-Command -Name CommandDiscovery,Modules` の記録で「Exception checking module analysis cache … Access is denied」を確認）。モジュール自体は名前でも場所でも読み込めた。キャッシュを読めるようにしても、ランナーの `C:\Program Files\WindowsPowerShell\Modules\ImageHelpers`（親から引き継がない独自の DACL で、ALL APPLICATION PACKAGES を許していない）が読めないと同じく見つからず、そのフォルダーに ALL APPLICATION PACKAGES の読み取りを足すと `Get-ChildItem` が動いた（同日、CI で確認）。独自の DACL のモジュールには親への許可が届かないので、モジュールのフォルダーごとに許可を付ける。
  - プロジェクトの上のフォルダー（`D:\`、`D:\work` など）に、パッケージ SID がそのフォルダー自身を一覧できる許可（`FILE_LIST_DIRECTORY`・`FILE_READ_ATTRIBUTES`・`SYNCHRONIZE`、引き継がない）を付ける。PowerShell は作業フォルダーまでの各フォルダーを確かめ、1 つでも読めないと `C:\` で始まる（このマシンで確認）。引き継がない ACE なので、下を書き換えない `SetFileSecurityW` で書く（`SetNamedSecurityInfoW` だとドライブ全体をたどる）。
  - `CARGO_HOME`（なければ `~/.cargo`）に `git` フォルダーがあるときは、その上のフォルダー（このマシンでは `D:\rust` と `D:\`）にも、同じ「一覧だけ」の許可を付ける。命令は、そこにある項目の名前を見られるが、中のファイルは読めず、書けない。cargo は、取り出し済みの git の依存までの途中のフォルダーを 1 つでも一覧できないと、依存を壊れたものとみなし、消して取り直そうとする。`CARGO_HOME` には書けないので、アクセス拒否で失敗する（`--offline` では「can't checkout … offline mode」）。属性を読む許可だけでは直らず、一覧の許可で直った（2026-12-31、このマシンで確認）。
    - `CARGO_HOME` への書き込みは許していない。まだ取り出していない git の依存やクレートは、サンドボックスの中では取得できない。先に外で `cargo fetch` する必要がある。
  - worktree の本体：プロジェクトが git の worktree のとき、本体の `.git` フォルダーに、このプロジェクトのケーパビリティ SID への読み取り・実行の許可（下に引き継ぐ）を付ける。書き込みは許さない。
    - 読める範囲は、本体の `.git` のすべて：全ブランチの履歴とオブジェクト、`config`（リモートの URL に書かれた認証情報があればそれも）、hooks、ほかの worktree の情報。ほかのプロジェクトの命令には許さない。
    - プロジェクトの `.git` ファイルは命令が書き換えられるので、それだけでは信じない。指す先がプロジェクトの外の `<本体>/worktrees/<名前>` で、そこの `gitdir` がこのプロジェクトの `.git` を指し返すときだけ許可する。
    - `git add`・`git commit` など、本体の `.git` に書く操作は、サンドボックスの中では失敗する。hooks や config を書ければ、外で動く git にプログラムを実行させられるため。
  - リンカー（`link.exe`）：rustc は Visual Studio の場所を `C:\ProgramData\Microsoft\VisualStudio` の導入の記録から探すが、コンテナーの中からは読めない。この場所の ACL は変えず、実行役がコンテナーの外で `vswhere.exe` に場所を聞き、`VCINSTALLDIR`・`VSINSTALLDIR`・`VSCMD_ARG_TGT_ARCH=none` で中に渡す（`VCINSTALLDIR` がすでにあれば何もしない）。`none` は、rustc（`find-msvc-tools`）に、PATH からではなく `VSINSTALLDIR` から対象に合うリンカーを選ばせるための値。これらの変数を見るほかのツール（CMake・Meson など）への影響は未確認。
  - 文字コード：中の実行役が、コンソールの出力のコードページを UTF-8（65001）にしてから命令を起動する。PowerShell はプログラムの出力をこのコードページで読むので、932 のままだと、UTF-8 で書く cargo・rustfmt・git の日本語が化ける。Python はパイプにシステムのコードページで書くので、`PYTHONIOENCODING` がなければ `utf-8` を渡す。
    - 65001 では、`cmd` や `icacls` などの Windows のメッセージが英語になる（このマシンで確認）。
    - PowerShell からプログラムの標準入力へ渡す日本語は、`$OutputEncoding` の既定（ASCII）のため `???` になる。サンドボックスの外で動かす命令の文字コードも変えていない。
  - ネットワーク：internetClient・internetClientServer・privateNetworkClientServer のケーパビリティを渡す。
  - 一時フォルダー：Windows は AppContainer に起動するプロセスの TMP・TEMP を、渡した環境に関係なくコンテナーのプロファイルの `AC\Temp` に書き換える（このマシンで確認）。そのプロセスがさらに起動するプロセスは、渡された環境のまま。そこで実行役は、AppContainer の中に自分自身を `sandbox-run --inside --temp <一時フォルダー> -- <命令>` として起動し、中の実行役が TMP・TEMP を一時フォルダーに直してから命令を起動する。実行役の実行ファイルにはパッケージ SID への読み取り・実行の許可（そのファイルだけ）を付ける。
  - 実行役は、AppContainer のプロファイル（`%LOCALAPPDATA%\Packages\inocode.sandbox` とレジストリのキー）がなければ `CreateAppContainerProfile` で作る。プロファイルのないコンテナーでは `CreateProcessW` が「ファイルが見つかりません」で失敗した（このマシンで確認）。プロファイルは消さずに残す。`hide` は SID を名前から求めるだけで、プロファイルは作らない。
  - **旧方式からの移行：** 実行役は、プロジェクトのフォルダーと一時フォルダーを書き換えるときに、旧方式がそこに付けたもの（`S-1-4-…` への書き込みの許可、Everyone の `FILE_DELETE_CHILD` の拒否、本人の `WRITE_OWNER`、Low の no-write-up のラベル）を外す。外すのは引き継がれていない ACE だけで、Windows がそれを下のファイルにも伝える（Low のラベルが下のすべてから消えることを試験で確認）。`hide` は `~/.inocode` とその中のすべてから、旧方式の Medium のラベルと Low のラベル・許可を外す（`server-auth.md`）。
  - **ユーザーのデータへの影響：** 付けた許可は、フォルダーに残り続ける。`CARGO_HOME` の上のフォルダーの「一覧だけ」の許可と、worktree の本体の `.git` の読み取りの許可も、命令の終了後も worktree を消した後も残る（inocode に取り消す処理はない）。最初の 1 回は、引き継ぎのためにフォルダーの木全体の ACL が書き換わる（このリポジトリ、`target` を含めて約 24 秒）。
  - **残る危険と制約（確認したもの）：**
    - AppContainer のプロセスは 127.0.0.1 などのループバックにつなげない（Windows のネットワーク分離。例外の登録 `CheckNetIsolation LoopbackExempt` は管理者権限が要る）。このマシンでは `HTTPS_PROXY` が 127.0.0.1 の中継を指しているので、curl は中継につなげず失敗し、`--noproxy *` で直接つなぐと HTTPS で 200 が返った。
    - コンソールの画面の内容を読むことは拒否される。PowerShell 5.1 の `Invoke-WebRequest` は進み具合の表示でコンソールを読み、`ReadConsoleOutput` の Access is denied で失敗した（`$ProgressPreference = 'SilentlyContinue'` で避けられるかは未確認）。
    - ユーザーのプロファイルの中で、上の一覧にない場所（`~/.ssh`、`AppData` の各アプリの設定、npm・pip のキャッシュなど）は読めない。読み取りの範囲は旧方式（`~/.inocode` 以外はすべて読めた）より狭い。命令がそこを読もうとすると失敗する。
    - `PATH` のフォルダーの許可は、そのフォルダーの下にだけ届く。ツールが `PATH` の外の兄弟フォルダー（例：`…\Python312\Scripts` に対する `…\Python312\Lib`）を読む場合は、そちらが `PATH` に入っていなければ読めない。
    - プロジェクトの上のフォルダーの所有者が SYSTEM などで、ユーザーが DACL を変えられないとき（このマシンの `D:\` は SYSTEM の所有で、通常の権限の利用者には変えられない）、一覧の許可を付けられず、PowerShell は `C:\` で始まって相対パスが外れる。今回の確認は管理者として昇格したプロセスで行ったので、`D:\` に付けられた。通常の権限では未確認。
    - **閉じ込めた命令が作ったファイルの Low のラベル：** AppContainer のプロセスは Low 整合性で動き、Low のプロセスが作るものには Windows が Low のラベル（no-write-up、引き継がない）を付ける（このマシンで、サンドボックスの中で写した whoami.exe に `Mandatory Label\Low Mandatory Level:(NW)` が付き、ユーザーが起動すると S-1-16-4096 で動いた）。そのままでは、サンドボックスの中の `cargo build` が作った実行ファイルをユーザーが起動すると Low で動く。親のフォルダーに引き継ぐ Medium（方針なし）のラベルを付けて避ける案は、Low のプロセスがファイルを作れなくなった（「必要な特権を保有していません」、このマシンで確認）。
      - 対応：実行役（コンテナーの外、ユーザーの整合性）は、命令が動いている間プロジェクトを `ReadDirectoryChangesW`（下のフォルダーも含む、作成と名前の変更）で見て、命令の終了後、作られた名前からその項目自身に付いた Low のラベルを外す。終了後 200 ms 変更が来なくなるまで待ってから見るのをやめる。変更が 1 MiB の受け取り領域を超えた場合と、見始められなかった場合は、命令の開始 2 秒前より後に作られたか変わった項目をプロジェクト全体から探す（リンクとジャンクションはたどらない）。
      - ラベルを変えるには `WRITE_OWNER` が要る（`SetSecurityInfo` の仕様）。所有者に暗黙に与えられるのは `READ_CONTROL` と `WRITE_DAC` だけなので、実行役はプロジェクトと一時フォルダーに、ユーザー本人への `WRITE_OWNER` を下に引き継ぐ形で付ける。命令はコンテナーの許可（`WRITE_OWNER` を含まない）でも判定されるため、命令自身はラベルも所有者も変えられない。
      - 外せなかったときは、命令の終了コードは変えず、件数と最初の理由を `inocode-sandbox:` で始まる 1 行で標準エラーに書く。
      - 残る制約：実行役が命令の終了前に強制終了された場合（時間切れで止められた場合など）は外されない。命令が終了した後も残って動く子プロセスは、ジョブの終了とともに止められるが、その間に作ったものは見落とすことがある。一時フォルダーに作られたものは外さない。
      - 実測（このマシン、昇格したシェル）：約 33 万項目のこのリポジトリで、初回はユーザーの `WRITE_OWNER` を全体に伝えるのに約 31 秒、2 回目以降は命令 1 回が約 0.7 秒。サンドボックスの中で `target\debug` に写した whoami.exe にはラベルが残らず、作業のプロセスと同じ S-1-16-12288 で動いた。
    - 付けた許可は、別の AppContainer のアプリには効かない（パッケージ SID と独自のケーパビリティ SID はこのコンテナー専用）。
    - コンテナーのプロファイルのフォルダー（`%LOCALAPPDATA%\Packages\inocode.sandbox`、特に `AC\Temp`）には、Windows がパッケージ SID に書き込みを許しているので、命令はそこにも書ける。すべてのスレッド・プロジェクトの命令が共有する。プロファイルの上に拒否を付ける案は、`AC` などに Windows が付けた明示の許可が先に効き、防げなかった（このマシンで確認）ので入れていない。
    - DACL で ALL APPLICATION PACKAGES に書き込みを許している場所があれば、命令はそこにも書ける（このマシンで探してはいない）。
    - レジストリ・名前付きパイプ・COM・資格情報マネージャーなどへの到達は、AppContainer の既定どおりほぼ拒否される。これらに頼る命令（例：Git の資格情報マネージャー）は失敗しうる。未検証。
  - DSH から移さなかったもの：一時フォルダーの許可の取り消し（inocode の一時フォルダーはスレッドの複数の命令で共有するため）、許可の付与のロックファイル、読み取り専用モードなど。

## 実装・検証の状況

- Windows（AppContainer、2026-12-11、このマシン。Windows 11 Home 10.0.26300、作業のプロセスは管理者として昇格した High 整合性）：
  - `cargo test -p inocode-server --test integration sandbox_windows`：5 件通過。閉じ込めた命令が新しいフォルダーに置いたプログラムがユーザーと同じ整合性で動く（ラベルを外す処理を止めると S-1-16-4096 で失敗することも確認）。プロジェクトと `$env:TEMP`（一時フォルダー）に書けて外には書けない・終了コード 7 がそのまま返る、隠したフォルダーは読めず中の一時フォルダーには書けて読める、サンドボックスを通した後のプロジェクトにユーザーが置いたプログラムはユーザーと同じ整合性で動く、旧方式のラベルと許可（icacls と .NET で付けたもの）が外れて下のプログラムが Low から元の整合性に戻る。
  - `cargo test -p inocode-core --lib sandbox`：1 件通過（引数の引用）。
  - このリポジトリをプロジェクトとして、サンドボックスの中で：`cmd /c echo`、`powershell -Command`（作業フォルダーが `D:\work\software\OSS\inocode` になり、相対パスで `Cargo.toml` を読めた。整合性は S-1-16-4096、`$env:TEMP` は一時フォルダー）、`git status`、`cargo --version` が終了コード 0。プロジェクトの外（`D:\work\software\OSS`）への書き込みは Access denied、`~/.inocode/server-token` の読み取りは Access is denied。`curl --noproxy * -I https://example.com` は 200、127.0.0.1 の中継を通すと接続できなかった。
  - 移行：旧方式のラベルが付いていたこのリポジトリで、ラベルの付いていない場所に写した実行役を 1 回動かすと、約 24 秒でルートの Low のラベルと `S-1-4-…` の許可などが外れ、`target\gui\inocode-desktop.exe` と `target\debug\inocode-server.exe` からも Low のラベルが消えた（icacls で確認）。リポジトリ内に写した whoami.exe は作業のプロセスと同じ整合性（S-1-16-12288）で動いた。
  - 移行の制約：旧方式のラベルが付いたプロジェクトの中にある実行役自身は Low で動くため、自分では移行できない（`CreateAppContainerProfile` が拒否され、DACL も書けない）。このリポジトリは、外に写した実行役で移行した。ほかに旧方式で使ったプロジェクトは、次にそこで命令を動かしたときに移行される（実行役がラベルのない場所にあれば）。
  - 通常の権限（Medium、昇格なし）での動作は未確認。
- Windows の cargo・git・文字コード（2026-12-31、このマシン、昇格した High 整合性）：
  - `cargo test -p inocode-server --test integration sandbox_windows`：9 件通過。足した 4 件のうち、修正前に失敗したのは次の 3 件：取り出し済みの git の依存を使うビルドと、できたプログラムの実行（`CARGO_HOME` とその上には書けない）、PowerShell が UTF-8 の出力を読めること、worktree での `git status` と `git diff --check`（本体の config・hooks・`commondir` には書けない）。残る 1 件は、命令が書き換えた `.git` ファイルでほかのフォルダーが読めるようにならないことの確認で、修正前から通る。
  - このリポジトリの使い捨ての複製から作った worktree で、`git status`、`git diff --check`、`cargo build --offline -p inocode-core --lib`（zero-search を含む）が終了コード 0。複製の本体の `config` と `hooks\pre-commit` への書き込みは拒否された。
  - GitHub Actions の Windows Server 2025（[実行 52935499982](https://github.com/mouseos/inocode/actions/runs/52935499982)）では、コンテナーの中から `NUL` を開けず、git と rustc が起動直後にアクセス拒否で失敗する。サンドボックスありでは、この環境で git と cargo は使えない。`NUL` のデバイスの権限はマシン全体のものなので、変えない。テストは、CI で `NUL` を開けないときだけ git と cargo の実行を省き、書き込みの拒否だけを確かめる。
  - 未確認：通常の権限（昇格なし）で、`D:\` や `C:\Users` など DACL を変えられないフォルダーが `CARGO_HOME` の上にあるとき。ARM64 と、Visual Studio が複数あるとき。
- 以前の方式（書き込み制限トークンと Low のラベル）での検証の記録は、Git の履歴を参照。
- Linux（WSL2、カーネル 6.6、bwrap なし）：Landlock の経路で、2 つのフォルダーには書ける、`$HOME` と `/tmp` には書けない、終了コードがそのまま返る、実行役の失敗は 127。`turn_tcp` 14 件が通過。bwrap の経路と、Landlock のないカーネルでの拒否は未検証。
- macOS：GitHub Actions の macos-latest（[実行 44499742250](https://github.com/mouseos/inocode/actions/runs/44499742250)）で `macos.rs` の 3 件が通過。2 つのフォルダーには書ける、別のフォルダーには書けない、`/dev/null` には書ける、終了コード 7 がそのまま返る。
- 同じ CI の実行で、ubuntu-latest の Linux の 3 件（Landlock の経路を含む）が通過（windows-latest の結果は以前の方式のもの）。
