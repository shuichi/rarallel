# rarallel

Rust で実装したローカル並列実行コマンドです。GNU Parallel 20261222 のローカル実行と互換性を持つことを目標にしています。**現在は実験版です。** 既存スクリプトを置き換える前に [互換表](docs/compatibility.md) と `--check` で利用する構文を確認してください。オプション名を認識しても、全組み合わせの動作が一致するとは限りません。

macOS（Apple Silicon）で実行試験を行い、**Windows ARM64 ネイティブ版**も実機で動作を確認しました。Windows x64、Linux x64、WSL の実機検証は未実施です。

互換性の判断では、実装の単純さと堅牢性、3 OS での一貫性、GNU 版を単独実行した場合との一致の順に優先します。[外部仕様](SPEC.md#互換性の境界) には対応範囲や意図的な差異を、[検証記録](docs/validation.md) には実機で比較した条件をまとめています。

## 正式サポート対象外のオプション

rarallel は次の指定とその別名を **未定義オプション** として扱います。指定すると標準エラーに `unknown option` を表示し、ジョブを起動せずに終了コード `255` を返します。

- GNU Parallel 20261222 で廃止されたオプション
- `--exit`（`-x`）、`--session`、`--gnu`
- `--citation`（`--bibtex`）
- `--will-cite`（`--willcite`、`--nn`、`--nonotice`、`--no-notice`）

移行時は、スクリプトだけでなく設定ファイルや環境変数 `PARALLEL` からも上記の指定を外してください。rarallel では互換動作を有効にするための `--gnu` は不要で、通常のジョブ実行時に引用案内も表示しません。`--plain` を指定すると、設定ファイルと `PARALLEL` の指定をすべて無視します。

## ビルド

```sh
cargo build --locked --release
./target/release/rarallel --version
./target/release/rarallel -j2 -k echo '{#}' '{}' ::: alpha beta gamma
```

`rust-toolchain.toml` で Rust 1.101.0 と Edition 2024 を使うプロジェクトです。ビルドには SQLite 用の C コンパイラも必要です。実行時は OS ごとにビルドした単一バイナリと、使用するシェル・ジョブの実行ファイルがあれば動作します。GNU Parallel や Perl は比較試験専用です。Windows の実行ファイルは `target\release\rarallel.exe` です。

## 引数なしで起動する

端末で `rarallel` だけを実行すると、アイコンとバージョン、ヘルプの案内を表示し、入力を待たずに終了します。

```text
$ rarallel

  ///  rarallel 0.2.0

  Local parallel command runner written in Rust.
  GNU Parallel 20261222 compatible (experimental)

  Run 'rarallel --help' for usage.
```

案内を表示するのは、**標準入力と標準出力がともに端末の場合だけ**です。どちらかがパイプやファイルなら、従来どおり入力行をシェルコマンドとして実行します。端末からコマンドを手入力するには `rarallel -j2` のようにオプションを指定してください。バージョンを 1 行で取得するには `rarallel --version` を使います。

## 使用例

下記は POSIX 系シェル向けです。オプションはコマンド名よりも前に指定します。コマンドを省略した場合は入力行そのものがシェルで実行されるため、信頼できる入力に限ってください。

```sh
# ファイル名を NUL 区切りで渡し、入力順に出力
find . -name '*.rs' -print0 | rarallel -0 -k -j4 wc -l

# 直積と列の指定
rarallel -k echo '{1}:{2}' ::: train test ::: en ja

# シェルを介さず、入力値を個別の引数として渡す
rarallel --exec -k printf '%s\n' '{}' ::: 'a b' '$HOME'

# ファイルを行の境界で分割して並列処理
rarallel -k --pipe-part -a input.tsv --block 8MiB wc -l

# TSV の列名を使って実行前に展開結果を確認
printf 'name\tid\nAlice\t1\n' | rarallel --dry-run --header : echo '{id}' '{name}'
```

GNU 版の長いオプション名は、一つの指定に絞れる範囲で省略できます。例えば `--dry` は `--dry-run` として動作します。`--jo` は `--jobs` と `--joblog` の両方に該当するためエラーになります。スクリプトでは正式名を推奨します。

### 入力と結果ファイル

- `--csv` は空行も 1 ジョブとして数えます。`-r` で空行を除外できます。引数入力では引用符内の改行と CRLF を保持し、不正な引用を検出した時点で終了コード 255 を返します。先に実行済みの行は取り消しません。
- 通常の `--pipe --csv` は `-N`・`-n` 指定時も CSV の境界でブロックを作ります。物理行数を指定する `-L` だけを併用すると引用内で分割する場合があります。
- `--pipe-part -a data.tsv --group-by key` は連続する同じキーを一緒に処理します。列名を含むヘッダーはファイルの最初にだけ渡します。各ブロックに必要なら `--header :` を付けます。
- `--colsep '(,)'` は区切り文字も列に含めます。`a,b` の第 2 列は `,`、第 3 列は `b` です。区切りを捨てるには `--colsep ','` を使います。
- **`--results` の出力先が .csv、.tsv、.json の場合、入力 0 件、全件スキップ、`--dry-run` でも表を作成・上書きします。** 構文の確認には `--check` を使ってください。
- `--plus` の `{##}` は総ジョブ数です。`--tagstring '{#}/{##}'` のようにコマンド以外で使う場合も必要に応じて入力を事前集計します。ストリーム処理では `--total-jobs N` を明示してください。連番・スロットに対する整数との演算を一つ指定できます。例えば `{seq*2}` は連番の 2 倍、`{slot-1}` は 0 始まりのスロットです。
- `--tagstring ''` と `--tagstring 0` は独自タグを無効にします。`--tag` があれば通常のタグに戻ります。`--tagstring '{}'` の入力値が `0` ならそのまま表示します。

### 失敗したジョブの再実行

```sh
rarallel -j4 --joblog jobs.tsv --joblog-jsonl events.jsonl \
  --joblog-sqlite jobs.db --summary ./process '{}' :::: input.txt

rarallel -j4 --joblog jobs.tsv --resume-failed ./process '{}' :::: input.txt

rarallel -j4 --joblog-sqlite jobs.db --resume-verified ./process '{}' :::: input.txt
```

上記の再開例は用途に合わせてどちらかを選びます。複数のログを更新し続けるには再開時も同じ出力先をすべて指定してください。

- `--resume` は記録済みの連番をスキップします。`--resume-failed` は成功済みの連番をスキップします。入力順序が同じことが前提です。
- `--retry-failed` はログ内の失敗コマンドを実行します。信頼できるログだけを指定してください。`--exec` やプールの再取得には元のテンプレートと `--resume-failed` を使います。
- `--resume-verified` は連番ごとにテンプレート・引数・列名・置換設定等を照合し、変更を検出した時点で停止します。照合は逐次的です。既に開始したジョブの副作用、参照ファイルの中身、環境変数の変化、入力末尾の削除は検証できません。`--pipe` 系は対象外です。
- TSV は最終結果、JSONL と SQLite の `rarallel_jobs` は各試行を記録します。再開指定なしの実行ではログを初期化します。認証情報などをコマンド引数に含めるとログにも残ります。

### リソースと進捗

```sh
rarallel --pool gpu=0,1,2,3 --pool port=8000..8003 -j4 --tui \
  'CUDA_VISIBLE_DEVICES={@gpu} python train.py --port {@port} --seed {}' \
  ::: 1 2 3 4 5 6
```

各試行でプールごとに値を一つ取得し、終了後に返却します。`RARALLEL_POOL_GPU` のような環境変数からも参照できます。排他の範囲は同じ rarallel プロセス内です。GPU の実際の占有状態や他のプロセスが使用中のポートまでは確認しません。

`--tui` は stdout と stderr がともに端末で、グループ出力時に描画します。ジョブ用の stdin を読み取らず、実行中のジョブ・経過時間・割り当て・失敗件数・直近のエラーを表示します。総数が分かる入力では進捗バーも表示します。リダイレクト時の統計には `--summary` が使えます。

### キーごとの振り分けと待ち合わせ

```sh
# 同じ顧客の行を同じワーカーへ送る。先頭のヘッダー行は消費される
rarallel --pipe -j4 --shard customer --colsep ',' ./aggregate < orders.csv

# 先頭列の整数で振り分ける。1 と 5 はともにスロット 1 に入る
printf '1,a\n2,b\n5,c\n' | rarallel -kj4 --pipe --bin 1 -C, 'echo worker-{%}; cat'

# build と test の両方が終わってから report を開始する
rarallel -j2 --milestone // ./step ::: build test // report

# 完全な行があれば 2 秒でブロックを確定する
rarallel --pipe --block 1MiB --block-timeout 2 ./consume
```

`--bin` と `--shard` は固定数のワーカーを起動します。`--shard` の割り当て番号は実行ごとに変わり得ます。`--milestone` は待ち合わせで、失敗時に後続を止めるには `--halt soon,fail=1` を併用します。

`--shuf` を併用すると待ち合わせマーカー自体もシャッフルされます。`--block-timeout` は 1 秒以上で、通常の `--pipe` で有効です。`1M` は 1 分で、秒未満は切り捨てます。`--block`、`--max-chars` など GNU 由来のサイズ指定では `1K` は 1024 バイト、`1k` は 1000 バイトです。`--tee`、`--bin`、`--shard`、`--pipe-part` では値の検査だけを行います。

### 作業ディレクトリ、テンプレートとフィルター

`rarallel --workdir 'runs/{#}' 'echo {} > input' ::: a b` は `runs/1/input` と `runs/2/input` を作ります。**`--dry-run` でも親を含むディレクトリを作成します。** `--workdir ...` は試行ごとの一時ディレクトリを使い、中身ごと削除します。残す結果には名前付きのディレクトリを使ってください。パスに `{}` を含めると入力値の `..` や区切り文字もパスとして解釈します。入力を信頼できない場合は `{#}` のように連番を使ってください。

```sh
printf 'seed = {}\nworker = {%}\n' > params.in
rarallel -j2 --filter '{} % 2 == 0' --template 'params.in=run-{#}.ini' \
  --cleanup ./train 'run-{#}.ini' ::: 1 2 3 4
```

`--template` はファイル名と本文の両方を展開します。**GNU 互換のため `--dry-run` でも出力ファイルを作成・上書きします。** 静的検査だけなら `--check` を使ってください。

`--template` を伴わない `--cleanup` は警告して続行します。併用時は新規作成だけを許可し、各試行の終了時に同じ通常ファイルが残っていれば削除します。子プロセスが別のファイルに差し替えた場合は残します。入力・ログとの衝突や同一プロセス内の実行中の出力先の重複を検査します。外部からの同時変更までは防げないため、ジョブごとに異なる出力名を使ってください。

`--filter` は数値・文字列比較、剰余、正規表現などに対応し、複数指定はすべて真の場合に実行します。`--filter '{} >= 1.5e-2'` のように指数表記も使えます。符号付き 128 ビットに収まる整数同士では浮動小数点への丸めを避けます。入力が `010` の場合、`{} == 8` は真、`'{}' == 8` は偽です。任意の Perl コードは実行しません。

### 負荷制御・出力・端末

- `-v` は実行するコマンドを標準出力に、`-t`（`--verbose`）は標準エラーに表示します。`--silent` は指定順にかかわらず `-v` の表示だけを抑えます。ジョブの出力、警告、`--dry-run` の表示はそのままです。
- `--jobs 8auto` は失敗が続いたときに並列数を減らし、成功すると緩やかに戻します。`-j-25%` は CPU 数の 75% を切り上げた並列数です。`--jobs` と `--load` にファイルを指定すると、実行中も上限を読み直します。`--jobs` のファイルを更新する途中で空になった場合は直前の上限を使います。自動調整の有無は起動時に決まります。
- `--timeout 200%` は完了時間の中央値の推定値を使い、実行中のジョブにも反映します。固定時間は秒数か `1m30s` のように指定します。GNU 版に合わせて `20ms` や `.5` はエラーになります。`0.02` や `0.5` を使ってください。`--retries '{1}'` は第 1 列で試行回数を指定できます。固定値と置換結果の前後にある ASCII 空白は取り除きます。
- `--limit 'コマンド'` は終了値 0 で起動、1 で保留、2 で直近のジョブの停止を要求します。`mem`、`load`、`io` も選べます。`--memfree` は空きメモリが指定量の半分を下回ると新しいジョブを停止し、入力を再送可能な場合に再投入します。副作用のある処理は再実行に備えてください。`--memsuspend` は Unix の停止・再開シグナルを使います。
- `--color`、`--color-failed`、`--ctag`、`--ctag-string` はパイプでも ANSI 色指定を出力します。`--bar` は進捗率と入力値を表示します。`--latest-line` は CRLF を含む直近の行を更新します。非端末では各ジョブの最終行を 1 回表示します。
- `--compress` は利用可能な外部圧縮プログラムを探し、見つからなければ非圧縮で動作します。`--use-compress-program` と `--use-decompress-program` で指定するシェルコマンドは信頼できるものに限ってください。展開失敗時のデータ欠損を検出するとエラーで終了します。
- `--tty` は既定で 1 並列、非グループ化です。`-o` は端末からの入力、`-p` は実行前の確認です。`--tmux` と `--tmux-pane` はインストール済みの tmux で専用サーバーを起動し、全ジョブ終了時に閉じます。
- `--record-env` は設定ディレクトリの `ignored_vars` に環境変数名を保存します。`--min-version` が比較するのは互換対象の 20261222 です。rarallel のバージョンは `--version` で確認してください。
- `--shebang` はスクリプト先頭を読み飛ばし、残りを引数として読みます。`--embed` は現在の OS・CPU 用の実行ファイルを含む POSIX シェル関数を出力します。`--combineexec 出力名 実行ファイル` はローカルの実行ファイルも同梱します。展開には `base64` と実行可能な一時領域が必要です。

## 制約

- SSH 分散、任意の Perl 式、リモート SQL ワーカーは対象外です。`-S :` はローカル指定として受け付けます。
- `--check` は引数と対応構文の静的検査です。入力の内容や実行環境まで保証しません。
- 引数入力の `--colsep` と `--match` は通常の Rust `regex` に加え、先読み・後読み・後方参照などに `fancy-regex` を使います。後者はバイト単位の照合で、バックトラック上限は 100 万回です。Perl の全構文には対応していません。
- 正規表現によるレコード分割とヘッダーには約 8 MiB の制限があります。`--group-by`、`--bin`、`--shard` の単一バイト区切りではキー自体が 8 MiB まで、正規表現区切りではキーが先頭 8 MiB 内に収まる必要があります。8 MiB を超える CSV 行では、先頭 8 MiB でキーの次の列まで読み取れる必要があります。
- `--pipe --tee` は CSV や複数の `:::`、`:::+`、`--link` でも、全ジョブを同時起動できる場合に逐次配信します。引数ファイルや負荷制御など一部の条件では全入力を一時保存するため、有限入力が必要です。
- `--buffer-limit` は出力ストリームごとに既定 1 MiB、`--memory-limit` はグループ出力全体で既定 64 MiB のバッファ予算です。プロセス全体の RSS 上限ではありません。スピル先に十分な空き容量を確保してください。
- `--fast` は POSIX 系シェルで複数コマンドをまとめて実行します。同じバッチ内でシェル状態が共有されます。`--tag`、`--tagstring`、`--joblog` の併用時はジョブごとにシェルを起動するため、速度やシェル状態の共有に差があります。通常は失敗数を返さず、`--halt never` で失敗数を返します。
- Windows では PowerShell・cmd の引用規則に制約があり、複雑な引数には `--exec` を推奨します。`--fifo`、バックグラウンドセマフォ、`--nice` は Unix 専用です。負荷・空きメモリ・物理 CPU の監視は macOS / Linux 向けです。
- `--semaphore` は全 OS で rarallel 専用のファイルロックを使います。別の端末から同じ資源を使う場合は、同じマシンでキャッシュディレクトリ、`--id`、`-j` をそろえてください。例えば `rarallel --semaphore --id gpu0 -j1 --fg python train.py` は同時に 1 件だけ実行します。Windows での実行と `-p` による対話確認には `--fg` が必要です。GNU Parallel とはロックを共有しません。
- `--tmux` 系はパイプ入力と併用できません。時間推定、進捗表示、診断文、リソース上限、特殊な組み合わせには差異が残ります。

[実機検証の結果](docs/validation.md) に、対象環境、通常試験、GNU 版との比較方法、未検証項目を記載しています。

## 別のマシンで検証する

Codex 用の [Windows x64 ネイティブ版の検証プロンプト](docs/prompts/windows-x64.md) と [Linux・WSL 版の検証プロンプト](docs/prompts/linux-wsl.md) を用意しています。各ファイルには、実行コマンド、障害の切り分け、テスト結果の保存先をまとめています。

## GNU Parallel への敬意と感謝

rarallel は、[GNU Parallel](https://www.gnu.org/software/parallel/) の設計と、20261222 版（TRACE）のローカル実行時の挙動を参考に、Rust で独自に実装した並列実行ツールです。

`:::` で入力を並べ、`{}` でその値をコマンドに埋め込む。こうした簡潔な記法で、使い慣れたコマンドを並列実行できる設計から、多くを学びました。原作者の Ole Tange 氏と、GNU Parallel の発展に貢献してきた皆さまに、深い敬意と感謝を表します。

rarallel は GNU Parallel とは独立したプロジェクトです。

Ole Tange. *GNU Parallel*. Zenodo. [10.5281/zenodo.24480926](https://doi.org/10.5281/zenodo.24480926)（全バージョン共通の DOI）

## 開発と検証

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
sh scripts/reference.sh
python3 scripts/compatibility.py --check
cargo build --release --locked
python3 scripts/differential.py
python3 scripts/portable.py
python3 scripts/smoke.py
RARALLEL_BIN=target/release/rarallel python3 scripts/test_terminal.py -v
python3 scripts/bench.py
```

`scripts/portable.py` は 3 OS 共通です。GNU 比較と端末試験は macOS / Linux 用です。`sh scripts/reference.sh` は GNU Parallel 20261222 と Text::CSV のハッシュを検証して `target/` に展開し、Rust の実機比較を実行します。`python3 scripts/differential.py` は 29 系列 12,000 ケースで終了状態と両出力を比較し、900 件では生成ファイルやディレクトリも検査します。`--quick` は 1,202 ケースです。意図的な差異も JSONL に記録し、`--strict` ではその差異も失敗に数えます。[検証記録](docs/validation.md) に再現方法を記載しています。端末試験では `PARALLEL_TMUX` に tmux のパスを設定すると専用ソケットで tmux も検証できます。ベンチマークは `PATH` 上の `parallel` を使います。`GNU_PARALLEL` に比較対象の絶対パスを設定することもできます。

詳しい使い方は [man ページ](man/rarallel.1) と `rarallel --help`、内部設計は [実行モデル](docs/architecture.md) を参照してください。[性能測定の結果と再現手順](docs/benchmarks.md) には GNU Parallel との比較と大容量入力時のメモリ使用量を掲載しています。補完スクリプトは `rarallel --shell-completion bash` で生成できます。`zsh`、`powershell`（`pwsh`）も指定できます。`--shell-completion auto` は `--shell`、`PARALLEL_SHELL`、`SHELL` の優先順でシェル名を判定します。
