# GNU Parallel 20261222 との互換状況

この表は `python3 scripts/compatibility.py` で生成します。内部専用オプションは省略し、別名を一行にまとめています。
「対応」はサポート範囲で主要動作が一致する項目、「制限付き対応」は構文や併用条件を限定した項目です。全組み合わせの一致は保証しません。
「意図的差異」は設計上維持する挙動、「OS 制約」は OS や外部環境による違いが主な項目です。「要改善」は解消予定の差異、「対象外」はサポートしない機能です。
「試験内表記」は Rust 結合テストまたは差分・端末・移植性試験で指定名を検出した場合に記載します。GNU との一致の証明にはなりません。
仕様として確定した範囲は [外部仕様](../SPEC.md#互換性の境界)、自動差分試験の対象と判定方法は [検証記録](validation.md) を参照してください。

対応 86 件、制限付き対応 17 件、意図的差異 20 件、OS 制約 12 件、要改善 0 件、対象外 19 件。

| 状態 | オプション・別名 | 試験内表記 | 備考 |
|---|---|---|---|
| 対応 | `-E` | あり |  |
| 対応 | `-I` | あり |  |
| 対応 | `-L` | あり |  |
| 対応 | `-X` | あり |  |
| 対応 | `--arg-file-sep` `--argfilesep` |  |  |
| 対応 | `--arg-file` `--argfile` `-a` | あり |  |
| 対応 | `--arg-sep` `--argsep` | あり |  |
| 意図的差異 | `--bar` | あり | 標準エラーに機械可読な進捗率、完了・残件数と入力値を表示。秒数の精度・幅・描画間隔は独自 |
| 対象外 | `--basefile` `--bf` |  |  |
| 対応 | `--basenameextensionreplace` `--bner` |  |  |
| 対応 | `--basenamereplace` `--bnr` |  |  |
| 対応 | `--bg` | あり | セマフォの背景実行は Unix のみ |
| 制限付き対応 | `--bin` | あり | --pipe の固定ワーカーに数値キーで振り分け。列名・列番号のみ。動的並列数・再試行は不可 |
| 対応 | `--block-size` `--blocksize` `--block` | あり | 負の整数はスロット当たりの目標分割数。通常の --pipe では全長を求めるため入力を最後まで一時保存 |
| 制限付き対応 | `--block-timeout` `--blocktimeout` `--bt` | あり | 通常の --pipe で 1 秒以上の時間を指定。小数秒は切り捨て。計算式は不可。負の --block、--tee、--bin、--shard、--pipe-part では値の検査のみ |
| 対応 | `--cat` | あり |  |
| 意図的差異 | `--cleanup` | あり | --template なしは警告して続行。新規作成した同一の通常ファイルだけを削除。既存ファイルへの上書きを拒否 |
| 制限付き対応 | `--col-sep` `--colsep` `-C` | あり | バイト単位で捕捉列と一部の先読み・後読み・後方参照に対応。Perl 固有の分岐リセット等は対象外 |
| 対応 | `--color-failed` `--colour-failed` `--colorfailed` `--colourfailed` `--color-fail` `--colour-fail` `--colorfail` `--colourfail` `--cf` | あり |  |
| 対応 | `--color` `--colour` | あり |  |
| OS 制約 | `--combineexec` `--combine-exec` `--combineexecutable` `--combine-executable` | あり | POSIX 用。実行ファイルを同梱し、新規ファイルを生成。展開に base64 が必要 |
| 意図的差異 | `--compress` | あり | 外部プログラムを自動選択。なければ非圧縮。--results の JSON にも出力を保持し、展開失敗はエラー |
| 対象外 | `--controlmaster` `-M` |  |  |
| 意図的差異 | `--csv` | あり | 引数は CRLF を受理し不正引用は 255。--pipe では CSV 境界が -N/-n に優先。-L 単独では物理行。Perl の Unicode 警告は出さない |
| 対応 | `--ctag` | あり |  |
| 対応 | `--ctag-string` `--ctagstring` | あり |  |
| 意図的差異 | `--debug` `-D` |  | init, run, autojobs, limit, all。内部診断の内容は異なる |
| 対応 | `--delay` |  |  |
| 対応 | `--delimiter` `-d` | あり |  |
| 対応 | `--dirnamereplace` `--dnr` |  |  |
| 対応 | `--dry-run` `--dryrun` `--dr` | あり |  |
| OS 制約 | `--embed` | あり | POSIX 用の自己展開する parallel 関数。env_parallel と parset は含まない |
| 制限付き対応 | `--env` | あり | ローカル環境は OS 標準の継承に従う。--env _ は ignored_vars を確認。シェル関数を他のシェル向けに再構築しない |
| 対応 | `--eof` `-e` |  |  |
| 意図的差異 | `--eta` | あり | 標準エラーに残件数・残り時間・平均時間を表示。推定方法と丸めは独自 |
| 対応 | `--extensionreplace` `--er` |  |  |
| 制限付き対応 | `--fast` | あり | 全 OS で pwsh、Unix では POSIX 系シェルにも対応。タグ・TSV ログ・対話確認の併用時は個別実行。--exec、--timeout、--results、プール等との併用不可 |
| 対応 | `--fg` | あり |  |
| 対応 | `--fifo` | あり | Unix のみ |
| 対象外 | `--filter-hosts` `--filterhosts` `--filter-host` |  |  |
| 制限付き対応 | `--filter` | あり | 符号・指数表記を含む数値、剰余、文字列、正規表現による比較。複数指定で論理積。汎用式は対象外 |
| 対応 | `--group` | あり |  |
| 制限付き対応 | `--group-by` `--groupby` | あり | 列番号・列名で連続する同値を保持。--pipe-part では暗黙のヘッダーはファイル先頭のみ、明示すると各ブロック。分割数は異なる場合あり。CSV キー探索は先頭 8 MiB |
| 対応 | `--halt-on-error` `--haltonerror` `--halt` | あり |  |
| 対応 | `--header` | あり |  |
| 対応 | `--help` `-h` |  |  |
| 対象外 | `--hgrp` `--hostgrp` `--hostgroup` `--hostgroups` |  |  |
| 意図的差異 | `--interactive` `-p` | あり | 制御端末で確認。端末がなければエラー、回答なしの EOF は拒否。見送ったジョブの個別結果は保存しない。背景セマフォと併用不可 |
| 対応 | `--joblog` `--jl` | あり | TSV 末尾の完全な行に改行がなければ、追記時に改行を補う |
| 対応 | `--keep-order` `--keeporder` `-k` | あり |  |
| 意図的差異 | `--latest-line` `--latestline` `--ll` | あり | 非端末では各ジョブの最終表示を 1 回だけ出力。表示幅、更新時刻、両ストリームの読取順に差がある |
| OS 制約 | `--limit` | あり | コマンドの終了値 0・1・2 で起動・保留・直近ジョブ停止。mem と load は macOS / Linux、io は Linux の diskstats または対応する iostat が必要 |
| 対応 | `--line-buffer` `--line-buffered` `--linebuffer` `--linebuffered` `--lb` | あり |  |
| 対応 | `--linkinputsource` `--xapplyinputsource` | あり |  |
| 意図的差異 | `--link` `--xapply` | あり | 長さの異なる入力を循環。空と非空の混在は 255。--milestone 併用時も暗黙の入力破棄を避ける |
| 対応 | `--load` | あり | macOS / Linux。数値、割合、相対値、上限ファイルの再読込 |
| 対応 | `-m` | あり |  |
| 制限付き対応 | `--match` | あり | 後戻りは最大 100 万回。不一致は警告し、捕捉値は空文字。GNU が返すことのある 1 は補わない |
| 対応 | `--max-args` `--maxargs` `-n` | あり |  |
| 制限付き対応 | `--max-chars` `--maxchars` `-s` | あり | 展開後の長さを OS 別に見積もる。スロット番号や総件数は安全側に桁を確保するため上限付近で分割・拒否位置が異なる |
| OS 制約 | `--max-line-length-allowed` `--maxlinelengthallowed` | あり | Unix は外部 echo で実測。Windows は 32767 UTF-16 単位 |
| 対応 | `--max-lines` `--maxlines` `-l` |  |  |
| 制限付き対応 | `--max-procs` `--maxprocs` `-P` `--jobs` `-j` | あり | -j0 は Unix で記述子予算に応じ最大 4096、Windows で最大 512。上限ファイルの再読込と auto の調整は独自 |
| 対応 | `--max-replace-args` `--maxreplaceargs` `-N` | あり |  |
| OS 制約 | `--memfree` | あり | 低メモリ時に新しいジョブを停止して再投入。再送できないストリームは対象外 |
| OS 制約 | `--memsuspend` | あり | Unix のプロセス停止・再開。測定とタイミングは OS 依存 |
| 意図的差異 | `--milestone` `--ms` | あり | 引数入力で明示マーカーのみ待ち合わせ。-n などでまとめた端数も実行。--shuf はマーカーも混ぜる |
| 対応 | `--min-version` `--minversion` | あり | 互換対象の 20261222 を返す。実装の充足度はこの表を参照 |
| 対応 | `--nice` |  | Unix のみ |
| 対応 | `--no-keep-order` `--nokeeporder` `--nok` `--no-k` |  |  |
| 対応 | `--no-run-if-empty` `--norunifempty` `-r` | あり |  |
| 対象外 | `--nonall` |  |  |
| 対応 | `--noswap` |  | macOS / Linux の起動制御 |
| 対応 | `--null` `-0` | あり |  |
| 対応 | `--number-of-cores` `--numberofcores` |  |  |
| 対応 | `--number-of-cpus` `--numberofcpus` |  |  |
| 対応 | `--number-of-sockets` `--numberofsockets` |  |  |
| 対応 | `--number-of-threads` `--numberofthreads` |  |  |
| 対象外 | `--onall` |  |  |
| OS 制約 | `--open-tty` `-o` | あり | 子の標準入力を制御端末に接続。端末が開けなければ空の入力とし、呼び出し元のパイプを消費しない |
| 対応 | `--output-as-files0` `--outputasfiles0` `--files0` |  |  |
| 対応 | `--output-as-files` `--outputasfiles` `--files` | あり |  |
| 対象外 | `--parens` |  |  |
| 対応 | `--pipe-part` `--pipepart` | あり |  |
| 対応 | `--pipe` `--spreadstdin` | あり |  |
| 対応 | `--plain` | あり |  |
| 制限付き対応 | `--plus` | あり | 組み込み文字列操作、総件数、seq・slot と整数の単一演算。正規表現の置換文字列はリテラル。複合式と任意の Perl は対象外 |
| 対応 | `--process-slot-var` `--processslotvar` |  |  |
| 対応 | `--profile` `-J` | あり |  |
| 意図的差異 | `--progress` | あり | 実行中・完了件数などを標準エラーに表示。CPU 情報、出力間隔、端末診断の完全一致は保証しない |
| 対応 | `--quote` `-q` | あり |  |
| 対応 | `--recend` | あり |  |
| 意図的差異 | `--recordenv` `--record-env` | あり | ignored_vars には受け取った環境変数名だけをソートして保存。GNU 内部変数は追加しない |
| 対応 | `--recstart` | あり |  |
| 制限付き対応 | `--regexp` `--regex` | あり | レコード境界には Rust regex を使用。先読み・後読み・後方参照は不可。探索バッファは約 8 MiB |
| 対応 | `--remove-rec-sep` `--removerecsep` `--rrs` | あり | 通常の --pipe では空になったブロックも連番と引数を消費。--round-robin の配分に差異あり |
| 対応 | `--replace` `-i` |  |  |
| 意図的差異 | `--results` `--result` `--res` | あり | 表形式は 0 件でも初期化。ドライランでは非表形式の既存結果を保持。ディレクトリ形式で引数のないパイプ入力は連番別に保存。JSON 再開時の内部エラーは再現しない。Windows の自動生成名は予約名をエスケープ |
| 対応 | `--resume` | あり |  |
| 対応 | `--resume-failed` `--resumefailed` | あり |  |
| 制限付き対応 | `--retries` | あり | 固定回数・置換式。前後の ASCII 空白を許容。0 は無制限、非数値は実行前に拒否 |
| 対応 | `--retry-failed` `--retryfailed` | あり | 複数のログを併用する場合、失敗コマンドや照合値が食い違えば追記前に停止 |
| 対象外 | `--return` |  |  |
| 対応 | `--round-robin` `--roundrobin` `--round` | あり |  |
| 対象外 | `--rpl` |  |  |
| 対象外 | `--rsync-opts` `--rsyncopts` |  |  |
| OS 制約 | `--semaphore` | あり | 全 OS で従来の rarallel 専用ファイルロック。Windows と対話確認は前景実行のみ。GNU とのロック共有は対象外 |
| 対応 | `--semaphore-name` `--semaphorename` `--id` | あり |  |
| 対応 | `--semaphore-timeout` `--semaphoretimeout` `--st` | あり |  |
| 対応 | `--seqreplace` | あり |  |
| 制限付き対応 | `--shard` | あり | --pipe の固定ワーカー。列名・列番号のみ。同一実行中は同じキーを同じワーカーへ送る。割当番号は不定のため、連番による再開は 255。再試行も不可 |
| 意図的差異 | `--shebang` `--hashbang` | あり | 先頭でのみ解釈。ひとまとまりの引数を分割するが環境変数やコマンドは再展開しない。--shebang-wrap は対象外 |
| 対応 | `--shell-completion` `--shellcompletion` | あり | bash、zsh、pwsh（補完の別名は powershell）。auto は選択したシェル名から判定。候補は rarallel 用 |
| 対応 | `--shell-quote` `--shellquote` `--shell_quote` | あり |  |
| OS 制約 | `--show-limits` `--showlimits` | あり | OS と環境に依存。Windows はシェルと起動引数を考慮した概算 |
| 対応 | `--shuf` | あり | 実行ごとに入力順が変わるため、--resume・--resume-failed・--resume-verified との併用は 255 |
| 対応 | `--silent` | あり | 指定順にかかわらず -v のコマンド表示を抑制。-t / --verbose と --dry-run の出力は維持 |
| 対応 | `--skip-first-line` `--skipfirstline` | あり |  |
| 対応 | `--slotreplace` |  |  |
| 対象外 | `--sql-and-worker` `--sqlandworker` |  |  |
| 対象外 | `--sql-master` `--sqlmaster` |  |  |
| 対象外 | `--sql-worker` `--sqlworker` |  |  |
| 対象外 | `--ssh-delay` `--sshdelay` |  |  |
| 対象外 | `--ssh` |  |  |
| 対象外 | `--sshloginfile` `--slf` |  |  |
| 意図的差異 | `--sshlogin` `-S` | あり | ローカル指定の -S : のみ |
| 対応 | `--tag` | あり |  |
| 対応 | `--tag-string` `--tagstring` | あり | 空文字または 0 の直接指定は独自タグを無効化。--tag 等があればそちらを使用。置換結果の 0 は出力。8 進エスケープは 1 桁か 3 桁 |
| 制限付き対応 | `--tee` | あり | --pipe で全読者を同時起動できる引数リストは逐次配信。枠不足・引数ファイル・負荷制御などでは有限入力を EOF まで一時保存。--pipe-part では配信ファイル以外に引数元がなければ標準入力から引数を読む |
| 意図的差異 | `--template` `--tmpl` | あり | 出力名と本文を置換。--dry-run でも書き込みあり。入力・ログ等と衝突する出力を拒否 |
| 対応 | `--term-seq` `--termseq` | あり |  |
| 制限付き対応 | `--timeout` | あり | 固定時間または完了時間の推定中央値に対する割合。実行中も更新。起動負荷、タイマー精度、中央値の推定で停止判定が変わり得る |
| 対応 | `--tmpdir` `--tempdir` | あり |  |
| OS 制約 | `--tmux` | あり | Unix、専用セッション、引数入力。全ジョブ終了時に閉じる |
| OS 制約 | `--tmux-pane` `--tmuxpane` | あり | Unix、専用ペイン、引数入力。全ジョブ終了時に閉じる |
| 対応 | `--total-jobs` `--totaljobs` `--total` | あり |  |
| 対象外 | `--transfer` |  |  |
| 対象外 | `--transfer-file` `--transferfile` `--transfer-files` `--transferfiles` `--tf` |  |  |
| 対象外 | `--trc` |  |  |
| 対応 | `--trim` | あり |  |
| OS 制約 | `--tty` | あり | 既定は 1 並列・非グループ化。端末の取得方法は OS 依存。出力オプション併用時の GNU 内部例外は再現しない |
| 対応 | `--ungroup` `-u` | あり |  |
| 意図的差異 | `--unsafe` | あり | 一部の環境変数の文字種警告だけを抑制。値の末尾にある制御文字も自動で書き換えない |
| 意図的差異 | `--use-compress-program` `--compress-program` `--usecompressprogram` `--compressprogram` | あり | Unix は /bin/sh、Windows は PATH 上の pwsh.exe で指定コマンドを実行。空の指定は起動前に拒否し、圧縮失敗はジョブ失敗 |
| 対応 | `--use-cores-instead-of-threads` `--usecoresinsteadofthreads` |  |  |
| 対応 | `--use-cpus-instead-of-cores` `--usecpusinsteadofcores` |  |  |
| 意図的差異 | `--use-decompress-program` `--decompress-program` `--usedecompressprogram` `--decompressprogram` | あり | Unix は /bin/sh、Windows は PATH 上の pwsh.exe で指定コマンドを実行。空の指定は起動前に拒否。展開器の失敗による出力欠落を成功扱いしない |
| 対応 | `--use-sockets-instead-of-threads` `--usesocketsinsteadofthreads` |  |  |
| 対応 | `-v` | あり |  |
| 対応 | `--verbose` `-t` | あり |  |
| 意図的差異 | `--version` `-V` | あり | rarallel 自身のバージョンを表示 |
| 対応 | `--wait` | あり | 同じキャッシュ内の rarallel のセマフォに空きができるまで待機 |
| 制限付き対応 | `--work-dir` `--workdir` `--wd` | あり | 展開後に親も含め自動作成。--dry-run も対象。... は --tmpdir 配下に一時作成し、背景セマフォでは不可 |
| 対応 | `--xargs` | あり |  |
