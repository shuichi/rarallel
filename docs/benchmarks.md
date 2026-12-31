# ローカル性能測定

2026-12-31 に Apple Silicon の macOS で計測しました。比較対象は GNU Parallel 20261222、ビルドは Rust 1.101.0 の release プロファイルです。計測時は両方に `--plain --will-cite`、`PARALLEL_SHELL=/bin/sh` を指定し、標準出力を破棄しました。最初の 1 回を除く 3 回の中央値です。

| 処理 | GNU Parallel | rarallel | 経過時間の比（GNU / rarallel） |
|---|---:|---:|---:|
| `-j1 true ::: x` | 101.71 ms | 8.85 ms | 11.5 倍 |
| `-j4 true` に 1,000 行 | 3,526.74 ms | 908.23 ms | 3.9 倍 |
| `-j4 --pipe --block 1M cat` に 16 MiB | 399.42 ms | 90.34 ms | 4.4 倍 |

`cargo build --release --locked` の後に `python3 scripts/bench.py` で測定できます。現在の測定スクリプトでは両方に `--plain` のみを指定して設定ファイルと引用案内の影響を除きます。起動コストの比率が高いケースを選んでいます。長時間の計算やディスク待ちの多い処理、別の OS で同じ比率になる保証はありません。

## 入出力の負荷試験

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
