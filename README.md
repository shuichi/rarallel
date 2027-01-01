# rarallel

Rust で実装したローカル並列実行コマンドです。GNU Parallel 20261222 のローカル実行と互換性を持つことを目標にしています。**現在は実験版です。** 既存スクリプトを置き換える前に [互換表](docs/compatibility.md) と `--check` で利用する構文を確認してください。オプション名を認識しても、全組み合わせの動作が一致するとは限りません。

macOS（Apple Silicon）と Windows x64 の実機で動作を確認しました。[Windows x64 ネイティブ版](docs/validation.md#windows-x64-ネイティブ版)はデバッグ版・リリース版ともに Rust 試験 144 件すべてに合格し、ZIP 展開後も移植性試験に合格しました。現行版の Windows ARM64、Linux x64、WSL での実機検証は未実施です。

互換性の判断では、実装の単純さと堅牢性、3 OS での一貫性、GNU 版を単独実行した場合との一致の順に優先します。[外部仕様](SPEC.md#互換性の境界) には対応範囲や意図的な差異を、[検証記録](docs/validation.md) には実機で比較した条件をまとめています。

## 正式サポート対象外のオプション

rarallel は次の指定とその別名を **未定義オプション** として扱います。指定すると標準エラーに `unknown option` を表示し、ジョブを起動せずに終了コード `255` を返します。

- GNU Parallel 20261222 で廃止されたオプション
- `--exit`（`-x`）、`--session`、`--gnu`
- `--citation`（`--bibtex`）
- `--will-cite`（`--willcite`、`--nn`、`--nonotice`、`--no-notice`）

移行時は、スクリプトだけでなく設定ファイルや環境変数 `PARALLEL` からも上記の指定を外してください。rarallel では互換動作を有効にするための `--gnu` は不要で、通常のジョブ実行時に引用案内も表示しません。`--plain` を指定すると、設定ファイルと `PARALLEL` の指定をすべて無視します。

## インストール

[GitHub Releases](https://github.com/shuichi/rarallel/releases) から、OS と CPU に合うファイルを選びます。ファイル名は `rarallel-<バージョン>-` で始まります。まだ配布されていない場合は、下の[ビルド手順](#ビルド)を使ってください。

| 環境 | ファイル名の末尾 |
|---|---|
| macOS（Apple Silicon） | `macos-arm64.tar.gz` |
| Linux x64（glibc、Ubuntu 24.04 でビルド） | `linux-x64-gnu.tar.gz` |
| Windows x64（Intel / AMD） | `windows-x64.zip` |
| Windows ARM64 | `windows-arm64.zip` |

ダウンロードしたファイルの SHA-256 を同じリリースの `SHA256SUMS` と照合してから展開します。展開先で `./rarallel --version`（Windows では `.\rarallel.exe --version`）を実行して確認してください。実行ファイルを `PATH` が通ったディレクトリに置くと、どこからでも `rarallel` で起動できます。

**Windows のジョブ用シェルは PowerShell 7（`pwsh.exe`）です。** `pwsh.exe` を `PATH` に追加するか、`--shell` または `PARALLEL_SHELL` でパスを指定してください。`--exec` による実行ファイルの直接起動には `pwsh` は不要です。

## ビルド

```sh
cargo build --locked --release
./target/release/rarallel --version
./target/release/rarallel -j2 -k echo '{#}' '{}' ::: alpha beta gamma
```

`rust-toolchain.toml` で Rust 1.101.0 と Edition 2024 を使うプロジェクトです。ビルドには SQLite 用の C コンパイラも必要です。実行時は OS ごとにビルドした単一バイナリと、使用するシェル・ジョブの実行ファイルがあれば動作します。GNU Parallel や Perl は比較試験専用です。Windows の実行ファイルは `target\release\rarallel.exe` です。

クローンしたリポジトリの直下で `cargo install --path . --locked` を実行すると、Cargo のインストール先に `rarallel` が入ります。

## 引数なしで起動する

端末で `rarallel` だけを実行すると、アイコンとバージョン、ヘルプの案内を表示し、入力を待たずに終了します。

```text
$ rarallel

  ///  rarallel 0.2.1

  Local parallel command runner written in Rust.
  GNU Parallel 20261222 almost compatible

  Run 'rarallel --help' for usage.
```

案内を表示するのは、**標準入力と標準出力がともに端末の場合だけ**です。どちらかがパイプやファイルなら、従来どおり入力行をシェルコマンドとして実行します。端末からコマンドを手入力するには `rarallel -j2` のようにオプションを指定してください。

`rarallel --version`（`-V`）は 1 行目に `rarallel` とバージョン番号を、続く 3 行に著作権表示、ライセンス、公式サイトを表示します。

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

### 短いコマンドをまとめて実行する

`--fast` は複数のジョブをまとめ、シェルの起動回数を減らします。外部プログラムはジョブごとに起動します。次は Windows の `pwsh` で通常実行と一括実行を比べる例です。

```powershell
rarallel -k Write-Output '{}' ::: 'one two' three
rarallel -k --fast Write-Output '{}' ::: 'one two' three
```

同じバッチ内では、変数や作業ディレクトリの変更が後のジョブに影響することがあります。macOS と Linux では POSIX 系シェルと `pwsh` で `--fast` を使えます。

### 入力と結果ファイル

- `--csv` は空行も 1 ジョブとして数えます。`-r` で空行を除外できます。引数入力では引用符内の改行と CRLF を保持し、不正な引用を検出した時点で終了コード 255 を返します。先に実行済みの行は取り消しません。
- 通常の `--pipe --csv` は `-N`・`-n` 指定時も CSV の境界でブロックを作ります。物理行数を指定する `-L` だけを併用すると引用内で分割する場合があります。
- `--pipe-part -a data.tsv --group-by key` は連続する同じキーを一緒に処理します。列名を含むヘッダーはファイルの最初にだけ渡します。各ブロックに必要なら `--header :` を付けます。
- `--colsep '(,)'` は区切り文字も列に含めます。`a,b` の第 2 列は `,`、第 3 列は `b` です。区切りを捨てるには `--colsep ','` を使います。
- `--pipe -N1 --results out cat` は各ブロックを `out/1/stdout`、`out/2/stdout` のように連番別に保存します。旧形式の `out/stdout` は保持しますが、どのブロックの結果か特定できないので、`--resume` の完了判定には使いません。
- 入力、標準入力のリダイレクト元、ログ、結果のパスは分けてください。SQLite は DB 本体に加えて `-wal`、`-shm`、`-journal` が付く名前も使います。
- **`--results` の出力先が .csv、.tsv、.json の場合、入力 0 件、全件スキップ、`--dry-run` でも表を作成・上書きします。** 構文の確認には `--check` を使ってください。
- `--plus` の `{##}` は総ジョブ数です。`--tagstring '{#}/{##}'` のようにコマンド以外で使う場合も必要に応じて入力を事前集計します。ストリーム処理では `--total-jobs N` を明示してください。連番・スロットに対する整数との演算を一つ指定できます。例えば `{seq*2}` は連番の 2 倍、`{slot-1}` は 0 始まりのスロットです。
- `--tagstring ''` と `--tagstring 0` は独自タグを無効にします。`--tag` があれば通常のタグに戻ります。`--tagstring '{}'` の入力値が `0` ならそのまま表示します。

### CSV から画像を並列生成するデモ

リポジトリ直下でビルド後に実行します。デモに必要なのは Python 3 の標準ライブラリだけです。[ジョブ生成スクリプト](scripts/demo-job-generator.py) が描画条件を CSV に書き出し、[ワーカー](scripts/demo-worker.py) が各行のパラメーターでジュリア集合を計算して PNG に保存します。

```sh
python3 scripts/demo-job-generator.py --jobs 12 -o target/demo/jobs.csv &&
./target/release/rarallel --plain -j4 --csv --header : --tui --summary \
  --plus --tagstring '[{#}/{##}]' --joblog target/demo/jobs.tsv \
  --exec python3 scripts/demo-worker.py \
  '{job_id}' '{real}' '{imag}' '{size}' '{iterations}' :::: target/demo/jobs.csv
```

`-j4` で最大 4 件を同時に実行します。端末の TUI では、計算が終わったスロットに次のジョブが入る様子を確認できます。完了したジョブは `[入力順の番号/総数]`、スロット、プロセス ID、所要時間、画像パスを出力します。

実行中のジョブの表示例です。`ARGS` のスクリプト名に続く 5 つの値は CSV の `job_id`、`real`、`imag`、`size`、`iterations` です。

```text
  JOB  SLOT  ELAPSED  COMMAND  ARGS
    8     4       6s  python3  scripts/demo-worker.py 8 0.2746990937 0.0161779580 1600 400
   11     1       2s  python3  scripts/demo-worker.py 11 0.3327820158 0.3264099994 1600 400
```

画像は `target/demo/julia-001.png` から連番で保存し、実行記録は `target/demo/jobs.tsv` に残します。再実行時は同名のファイルを上書きします。短く試すには生成時の `--jobs 12` を `--jobs 4 --size 256 --iterations 50` に変更してください。逐次実行と比較するには同じ CSV を使って `-j1` で実行します。

### 失敗したジョブの再実行

```sh
rarallel -j4 --joblog jobs.tsv --joblog-jsonl events.jsonl \
  --joblog-sqlite jobs.db --summary ./process '{}' :::: input.txt

rarallel -j4 --joblog jobs.tsv --resume-failed ./process '{}' :::: input.txt

rarallel -j4 --joblog-sqlite jobs.db --resume-verified ./process '{}' :::: input.txt
```

上記の再開例は用途に合わせてどちらかを選びます。複数のログを更新し続けるには再開時も同じ出力先をすべて指定してください。

- `--resume` は記録済みの連番をスキップします。`--resume-failed` は成功済みの連番をスキップします。入力順序が同じことが前提です。`--shuf` と `--shard` は実行ごとに割り当てが変わるため、これらの再開指定や `--resume-verified` との併用は終了コード 255 で拒否します。
- `--retry-failed` はログ内の失敗コマンドを実行します。信頼できるログだけを指定してください。TSV と JSONL・SQLite を併用するときは同じ実行のログを揃えます。失敗コマンドや照合値に食い違いがあれば追記前に停止します。`--exec` やプールの再取得には元のテンプレートと `--resume-failed` を使います。
- `--resume-verified` は連番ごとにテンプレート・引数・列名・置換設定等を照合し、変更を検出した時点で停止します。`{##}` や `{0#}` を使う場合は総数も照合するため、入力の追加や `--total-jobs` の変更で総数が変わると停止します。旧版で総数を含めずに記録した該当ログも不一致になります。照合は逐次的です。既に開始したジョブの副作用、参照ファイルの中身、環境変数の変化、照合対象の総数が変わらない場合の入力末尾の削除は検証できません。`--pipe` 系は対象外です。
- TSV は最終結果、JSONL と SQLite の `rarallel_jobs` は各試行を記録します。再開指定なしの実行ではログを初期化します。認証情報などをコマンド引数に含めるとログにも残ります。

### リソースと進捗

```sh
rarallel --pool gpu=0,1,2,3 --pool port=8000..8003 -j4 --tui \
  'CUDA_VISIBLE_DEVICES={@gpu} python train.py --port {@port} --seed {}' \
  ::: 1 2 3 4 5 6
```

各試行でプールごとに値を一つ取得し、終了後に返却します。`RARALLEL_POOL_GPU` のような環境変数からも参照できます。排他の範囲は同じ rarallel プロセス内です。GPU の実際の占有状態や他のプロセスが使用中のポートまでは確認しません。

`--tui` は stdout と stderr がともに端末で、グループ出力時に描画します。ジョブ用の stdin を読み取らず、実行中のジョブ・経過時間・割り当て・失敗件数・直近のエラーを表示します。総数が分かる入力では進捗バーも表示します。リダイレクト時の統計には `--summary` が使えます。

一覧の `JOB` はジョブ連番、`SLOT` は現在の実行スロット、`ELAPSED` は今回の試行の経過時間です。`--pool` 使用時は `RESOURCES` に割り当てを表示します。シェル実行ではパイプやリダイレクトを含むコマンド全体を `COMMAND` に表示します。`--exec` では実行ファイルを `COMMAND`、展開後の引数を `ARGS` に分けます。列に収まらない文字列は表示上だけ `…` で省略します。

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

`--shuf` を併用すると待ち合わせマーカー自体もシャッフルされます。`--block-timeout` は 1 秒以上で、通常の `--pipe` で有効です。`1M` は 1 分で、秒未満は切り捨てます。`--block`、`--max-chars` など GNU 由来のサイズ指定では `1K` は 1024 バイト、`1k` は 1000 バイトです。負の `--block` では全長を求めるため EOF まで待ちます。この場合と `--tee`、`--bin`、`--shard`、`--pipe-part` では `--block-timeout` の値の検査だけを行います。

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
- `--compress` は利用可能な外部圧縮プログラムを探し、見つからなければ非圧縮で動作します。`--use-compress-program` と `--use-decompress-program` で指定したコマンドは Unix では `/bin/sh`、Windows では `PATH` 上の `pwsh.exe` で実行します。圧縮・展開用のシェルは `--shell` や `--exec` で変わりません。信頼できるコマンドだけを指定してください。展開失敗時のデータ欠損を検出するとエラーで終了します。
- `--tty` は既定で 1 並列、非グループ化です。`-o` は端末からの入力、`-p` は実行前の確認です。拒否した場合、個別の結果ファイルは作成・更新しません。`--tmux` と `--tmux-pane` はインストール済みの tmux で専用サーバーを起動し、全ジョブ終了時に閉じます。
- `--record-env` は設定ディレクトリの `ignored_vars` に環境変数名を保存します。`--min-version` が比較するのは互換対象の 20261222 です。rarallel のバージョンは `--version` で確認してください。
- `--shebang` はスクリプト先頭を読み飛ばし、残りを引数として読みます。`--embed` は現在の OS・CPU 用の実行ファイルを含む POSIX シェル関数を出力します。`--combineexec 出力名 実行ファイル` はローカルの実行ファイルも同梱します。展開には `base64` と実行可能な一時領域が必要です。

## Slurm 単体と rarallel 併用の使い分け

Slurm が計算資源を確保し、[ジョブ配列（Job Array）](https://slurm.schedmd.com/job_array.html)の各要素を計算ノードに配置します。rarallel を併用すると、各要素に割り当てられた CPU を使って、ノード内で複数の処理を並列実行できます。

| 方式 | 向いている処理 | ジョブ配列の 1 要素 |
|---|---|---|
| Slurm 単体 | 1 件に時間がかかる計算や、個別に監視・キャンセルしたい処理 | 入力 1 件 |
| Slurm + rarallel | 画像変換など、短時間で終わる処理を大量に繰り返す場合 | 入力を複数件まとめたグループ |

以下の例では、どちらも ID 0〜999 の 1,000 件を最大 64 並列で処理します。1 件につき 1 CPU を使います。

### サンプルを準備する

リポジトリを計算ノードからも見える共有ディレクトリに置き、リポジトリ直下で[準備スクリプト](scripts/slurm-example.sh)を実行します。rarallel を併用する場合は、あらかじめ計算ノード向けに[ビルド](#ビルド)してください。

```sh
export PATH="$PWD/target/release:$PATH"
./scripts/slurm-example.sh && cd target/slurm-example && ./simulation 237
```

`./simulation 237` は ID とその 2 乗を `id=237 square=56169` と出力します。準備スクリプトは同じディレクトリに `single.sbatch` と `batch.sbatch` も作成します。ジョブを投入するには、このディレクトリで以下のいずれかの [`sbatch`](https://slurm.schedmd.com/sbatch.html) コマンドを実行します。各要素の出力は既定で `slurm-配列ジョブID_配列番号.out` に保存されます。

既存のディレクトリは上書きしません。再開時は作成済みのディレクトリを使います。別の場所に新規作成する場合は `./scripts/slurm-example.sh target/slurm-example-2` のように指定できます。

### Slurm 単体で 1 件ずつ実行する

`single.sbatch` では、配列番号 `SLURM_ARRAY_TASK_ID` をそのまま ID として渡します。

```bash
#!/bin/bash
#SBATCH --nodes=1
#SBATCH --ntasks=1
#SBATCH --cpus-per-task=1

exec ./simulation "$SLURM_ARRAY_TASK_ID"
```

```sh
sbatch --array=0-999%64 single.sbatch
```

`%64` は同時に実行する配列要素数の上限です。例えば ID 237 だけが失敗した場合は、`sbatch --array=237 single.sbatch` で再投入できます。

### rarallel を併用して 100 件ずつまとめる

計算ノードで `rarallel` を実行できるように `PATH` を設定します。`batch.sbatch` では配列番号 0 に ID 0〜99、番号 1 に ID 100〜199 と、各要素に 100 件ずつ割り当てます。Slurm が起動する配列要素は 1,000 個から 10 個に減ります。

```bash
#!/bin/bash
#SBATCH --nodes=1
#SBATCH --ntasks=1
#SBATCH --cpus-per-task=16

set -euo pipefail
run=$1
id=$SLURM_ARRAY_TASK_ID
first=$((id * 100))

seq "$first" "$((first + 99))" |
  rarallel --plain -j "$SLURM_CPUS_PER_TASK" \
    --joblog "$run/$id.tsv" --resume-failed \
    --exec ./simulation '{}'
```

```sh
mkdir run01 && sbatch --array=0-9%4 batch.sbatch run01
```

同時に動く配列要素は最大 4 個、各要素で rarallel が実行する処理は最大 16 件です。実際のノード数は Slurm の配置によります。1 件で 4 スレッドを使う場合は、16 CPU の割り当てに収まるように `-j4` に変更します。

例えば ID 237 が失敗した場合は、配列要素 2 の終了後に同じログディレクトリを指定して再投入します。

```sh
sbatch --array=2 batch.sbatch run01
```

`--resume-failed` は `run01/2.tsv` で成功済みの連番をスキップし、ID 200〜299 のうち失敗・未完了の処理だけを実行します。再開時は分割方法、入力順、コマンドを維持し、新しい実験では別のログディレクトリを使ってください。

### Slurm なしで再開を試す

サンプルのディレクトリで、配列番号と CPU 数を環境変数で指定します。初回だけ `DEMO_FAIL_ID=237` を付け、ID 237 を意図的に失敗させます。

```sh
mkdir local-run
DEMO_FAIL_ID=237 SLURM_ARRAY_TASK_ID=2 SLURM_CPUS_PER_TASK=4 bash batch.sbatch local-run
```

初回は 99 件が成功し、`id=237 failed` を標準エラーに出して終了コード 1 を返します。次のコマンドで再開すると、`id=237 square=56169` の 1 行だけが出力されます。

```sh
SLURM_ARRAY_TASK_ID=2 SLURM_CPUS_PER_TASK=4 bash batch.sbatch local-run
```

## 制約

- SSH 分散、任意の Perl 式、リモート SQL ワーカーは対象外です。`-S :` はローカル指定として受け付けます。
- `--check` は引数と対応構文の静的検査です。入力の内容や実行環境まで保証しません。
- 引数入力の `--colsep` と `--match` は通常の Rust `regex` に加え、先読み・後読み・後方参照などに `fancy-regex` を使います。後者はバイト単位の照合で、バックトラック上限は 100 万回です。Perl の全構文には対応していません。
- 正規表現によるレコード分割とヘッダーには約 8 MiB の制限があります。`--group-by`、`--bin`、`--shard` の単一バイト区切りではキー自体が 8 MiB まで、正規表現区切りではキーが先頭 8 MiB 内に収まる必要があります。8 MiB を超える CSV 行では、先頭 8 MiB でキーの次の列まで読み取れる必要があります。
- `--pipe --tee` は CSV や複数の `:::`、`:::+`、`--link` でも、全ジョブを同時起動できる場合に逐次配信します。引数ファイルや負荷制御など一部の条件では全入力を一時保存するため、有限入力が必要です。
- `--buffer-limit` は出力ストリームごとに既定 1 MiB、`--memory-limit` はグループ出力全体で既定 64 MiB のバッファ予算です。プロセス全体の RSS 上限ではありません。`--tmpdir` で入力と出力の一時保存先を指定できます。十分な空き容量を確保してください。
- `--fast` に `-p`、`--tag`、`--tagstring`、`--joblog` を併用するとジョブごとにシェルを起動します。既定では失敗数を返しません。失敗数を終了コードに反映するには `--halt never` を指定します。`--fast` と `--exec` は併用できません。
- Windows で複雑な引数を実行ファイルに渡すには `--exec` を推奨します。`--fifo`、バックグラウンドセマフォ、`--nice` は Unix 専用です。負荷・空きメモリ・物理 CPU の監視は macOS / Linux 向けです。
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
python3 -B scripts/test_package.py -v
python3 scripts/test_bench.py -v
python3 scripts/bench.py
```

`scripts/portable.py` は 3 OS 共通です。GNU 比較と `scripts/test_terminal.py` は macOS / Linux 用です。`sh scripts/reference.sh` は GNU Parallel 20261222 と Text::CSV のハッシュを検証して `target/` に展開し、Rust の実機比較を実行します。`python3 scripts/differential.py` は 29 系列 12,000 ケースで終了状態と両出力を比較し、900 件では生成ファイルやディレクトリも検査します。`--quick` は 1,202 ケースです。意図的な差異も JSONL に記録し、`--strict` ではその差異も失敗に数えます。[検証記録](docs/validation.md) に再現方法を記載しています。端末試験では `PARALLEL_TMUX` に tmux のパスを設定すると専用ソケットで tmux も検証できます。

[ベンチマーク](docs/benchmarks.md)では、ファイルのチェックサム計算、ログの圧縮と抽出、CSV からの画像生成など 8 ケースで GNU Parallel 20261222 と比較します。`python3 scripts/bench.py --quick` で動作を確認できます。通常の計測では各回の出力を検証し、所要時間と処理量を `target/bench.json` に保存します。比較には `scripts/reference.sh` で用意した固定版を優先し、`GNU_PARALLEL` でも指定できます。

詳しい使い方は [man ページ](man/rarallel.1) と `rarallel --help`、内部設計は [実行モデル](docs/architecture.md) を参照してください。補完スクリプトは `rarallel --shell-completion bash` で生成できます。`zsh`、`pwsh` も指定できます。補完の指定では `powershell` は `pwsh` の別名です。`--shell-completion auto` はジョブ用シェルの名前から判定します。

### リリースの準備

1. [Build binaries](https://github.com/shuichi/rarallel/actions/workflows/build.yml) を手動実行すると、4 環境でテストとビルドを行い、アーカイブと `SHA256SUMS` を Actions の成果物に保存します。リリースは作成しません。手元ではリリースビルド後に `python3 scripts/package.py` を実行すると、現在の環境のアーカイブを展開して動作を確認し、`target/dist/` に保存します。
2. `Cargo.toml` のバージョンに `v` を付けた新しいタグ（例 `v0.2.1`）を push すると、同じ検証の後に、5 ファイルを添付したプレリリースの下書きを作成します。タグとバージョンが一致しない場合は失敗します。
3. 同じコミットの CI 結果、添付ファイル、リリースノートを確認し、GitHub Releases で手動公開します。公開後、サイトのダウンロード画面に 4 種類のアーカイブと `SHA256SUMS` がそろった最新の公開版が表示されます。
