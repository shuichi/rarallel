# GNU Parallel と rarallel のローカル性能比較

計測用に生成した 64 MiB のアクセスログを 4 並列で処理したところ、`--pipe` でエラー行を抽出する時間は GNU Parallel で 1.05 秒、rarallel で 0.46 秒でした。一方、Python で 12 枚の画像を描く処理では 1.54 秒と 1.43 秒でした。子プロセスの計算に時間がかかるほど、起動や入出力の違いが全体に占める割合は小さくなります。

## 実測結果

2026-12-31 に macOS 27.3.1（Apple M2 Max、論理 CPU 12、メモリ 96 GiB）で、GNU Parallel 20261222 と rarallel 0.2.0（Rust 1.101.0、release ビルド）を比較しました。計測と画像の生成には Python 3.15.3 を使いました。

各ツールを 1 回ずつ予備実行し、続く 6 回の経過時間の中央値を示します。括弧内は各回の時間が中央値からどれくらい離れたかを示す中央絶対偏差（MAD）です。並列数は単発起動のみ `-j1`、ほかは `-j4` です。**時間比は GNU Parallel の中央値 ÷ rarallel の中央値**で、1 より大きい場合は rarallel の方が短時間で完了しています。

| ケース | 処理 | GNU Parallel（ms） | rarallel（ms） | 時間比 |
|---|---|---:|---:|---:|
| `cksum` | 64 KiB のファイル 256 件を 1 件ずつ検査 | 990.35 (22.38) | 356.33 (9.91) | 2.78 |
| `batch` | 同じファイルを 16 件ずつ検査 | 164.03 (0.96) | 41.28 (0.40) | 3.97 |
| `gzip` | 4 MiB のログ 16 本を個別に圧縮 | 413.23 (3.62) | 298.52 (1.02) | 1.38 |
| `pipe` | 標準入力から 64 MiB のログを読み、エラー行を抽出 | 1,052.38 (4.57) | 456.01 (2.50) | 2.31 |
| `pipe-part` | 同じログをファイルから範囲ごとに読み、エラー行を抽出 | 709.42 (3.25) | 456.52 (1.23) | 1.55 |
| `render` | CSV から PNG を 12 枚生成し、ジョブログを記録 | 1,543.37 (9.50) | 1,426.65 (0.88) | 1.08 |
| `startup` | 起動と 1 件の `echo` | 92.30 (2.15) | 7.83 (0.23) | 11.79 |
| `short` | 1,000 件の ID を `echo` で入力順に出力 | 3,250.60 (24.99) | 845.32 (5.74) | 3.85 |

小さなファイルを大量に扱うときは、1 回のコマンドに渡す件数も重要です。両ツールに `-n16` を指定すると、`cksum` の起動は 256 回から 16 回に減りました。出力は全 256 件で一致しています。

### 並列数による違い

同じ 64 MiB の入力で並列数を変えたときの処理量です。上表と同じ条件で 1 並列と 8 並列を追加計測し、4 並列には上表の値を使いました。単位は MiB/秒で、値が大きいほど短時間で処理できます。

| 処理 | ツール | 1 並列 | 4 並列 | 8 並列 |
|---|---|---:|---:|---:|
| ログ圧縮（`gzip`） | GNU Parallel | 44.1 | 154.9 | 228.5 |
| ログ圧縮（`gzip`） | rarallel | 56.4 | 214.4 | 410.2 |
| ログ抽出（`pipe`） | GNU Parallel | 16.7 | 60.8 | 98.4 |
| ログ抽出（`pipe`） | rarallel | 36.6 | 140.3 | 271.8 |

## 手元で測る

macOS / Linux で、ソースツリーのルートから実行します。Python 3.8 以上の標準ライブラリと `/bin/sh`、`cksum`、`gzip`、`awk`、Perl を使います。検証済みの GNU Parallel と Text::CSV があれば、最初のコマンドは省略できます。

```sh
sh scripts/reference.sh
cargo build --locked --release
python3 scripts/bench.py --quick
python3 scripts/bench.py
```

`--quick` は入力を縮小し、予備実行後に 1 回ずつ実行する動作確認用です。結果は `target/bench-quick.json`、通常の結果は `target/bench.json` に保存します。再計測時に先の結果を残すには `--report` で別のファイルを指定してください。

```sh
# ケース一覧
python3 scripts/bench.py --list

# 同じファイル群で 1 件ずつと 16 件ずつを比較
python3 scripts/bench.py --case cksum --case batch --report target/files.json

# 同じ入力で並列数を変え、各条件を 1 回予備実行して 6 回計測
python3 scripts/bench.py --case gzip --case pipe -j 1 -j 4 -j 8 \
  --warmup 1 --repeat 6 --report target/scaling.json
```

- GNU 版は `--gnu`、環境変数 `GNU_PARALLEL`、`target/parallel-20261222/src/parallel`、`PATH` 上の `parallel` の順で選び、20261222 版であることを確認します。rarallel は `--bin`、`RARALLEL_BIN`、`target/release/rarallel` の順です。
- 端末に表示する表の右端は、中央値から求めた 1 秒当たりの処理量です。ファイルは件数、圧縮と抽出は入力 MiB、画像は枚数を使います。JSON にはコマンド引数、各回の時間（`samples_ms`）、中央値（`median_ms`）、ばらつきを示す中央絶対偏差（`mad_ms`）、処理量（`per_second`）、実行環境、両実行ファイルのバージョンと SHA-256 も記録します。
- 1 回の制限時間は 120 秒です。時間のかかる環境では `--timeout 300` のように延長できます。`python3 scripts/test_bench.py -v` で、実行順や集計、異常時の判定を確認できます。

## 計測方法と結果の検証

[計測スクリプト](../scripts/bench.py)は両方に `--plain`、`PARALLEL_SHELL=/bin/sh`、`LC_ALL=C` を設定します。ツールごとに `HOME`、`PARALLEL_HOME`、`TMPDIR` を隔離し、出力先は毎回空の作業ディレクトリにします。2 つを同時に動かさず、各組で先に動かすツールを交互に替えます。

プロセスの起動直前から、両ストリームの読み取りとプロセスの終了までを計測します。入力の生成、逐次実行による正解の作成、結果の検査は時間に含めません。OS のファイルキャッシュは消去しません。初めてディスクから読む場合やバックグラウンド負荷の高い環境では時間が変わります。

予備実行も含めて、終了コード 0 と空の標準エラーを確認します。出力が一致しない場合や時間切れの場合はその時点で停止し、新しい結果を保存しません。

| ケース | 確認する内容 |
|---|---|
| `startup`、`short` | 期待する行と標準出力のバイト列が一致すること。連番は入力順を含めて照合 |
| `cksum`、`batch` | 空白を含むファイル名を NUL 区切りで渡し、`-0 -k` で得た結果を 1 回の `cksum` の出力と照合 |
| `gzip` | `gzip -n -c` の出力ファイル名を確認し、全ファイルを展開して原本と照合 |
| `pipe`、`pipe-part` | 連番入りの 1,048,576 行を `-k --block 1M` で処理。`awk '$4 >= 500'` の逐次実行結果と全バイトを照合 |
| `render` | [デモ](../README.md#csv-から画像を並列生成するデモ)の `--size 448 --iterations 160` を使用。`--csv --header :` で処理し、全 PNG を逐次生成した画像と照合。`--joblog` の連番、終了コード、シグナルも検査。PID や所要時間を含むワーカーの表示は破棄 |

## 入出力の負荷試験（過去の単独測定）

macOS の `/usr/bin/time -l` で測った 1 回の最大 RSS です。下流の `wc` で出力量も確認しました。上記の比較試験とは実行モードが異なります。

| 入力 | モード | 確認した出力 | 最大 RSS |
|---|---|---:|---:|
| 1,000,000 行 | `--fast`、4 並列、入力順 | 1,000,000 行 | 5,128,192 B |
| 128 MiB | `--pipe`、4 並列、4 MiB ブロック | 134,217,728 B | 44,580,864 B |

```sh
export PARALLEL_SHELL=/bin/sh
python3 -c 'import sys; sys.stdout.buffer.write(b"x\n"*1000000)' |
  /usr/bin/time -l target/release/rarallel --plain -kj4 --fast echo | wc -l

python3 -c 'import sys; [sys.stdout.buffer.write(b"0123456789abcde\n"*65536) for i in range(128)]' |
  /usr/bin/time -l target/release/rarallel --plain -kj4 --memory-limit 4MiB \
    --buffer-limit 128KiB --pipe --block 4MiB cat | wc -c
```

`--memory-limit` はグループ出力のメモリ予算です。入力キュー、実行中のブロック、ランタイム、ログの状態などは別途メモリを使います。
