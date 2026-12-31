# Linux / WSL 実機検証用 Codex プロンプト

Linux または WSL のディストリビューション内でこのリポジトリを Codex で開き、以下を依頼してください。

---

rarallel の Linux ネイティブ版をビルドし、固定した GNU Parallel 20261222 との実機比較を含めて検証してください。作業ディレクトリはリポジトリのルートです。ソース ZIP を使う場合は Cargo.toml のあるディレクトリで作業し、.git がなければ Git 操作を省略してアーカイブ名と実行ファイルのバージョンを記録してください。日本語で結果を報告してください。

## 環境確認

- `git status --short`、`git rev-parse HEAD`、`uname -srm`、`cat /etc/os-release`、`rustup show`、`rustc -Vv`、`cargo -V`、`python3 --version`、`perl -v` を確認してください。README.md、SPEC.md と docs/compatibility.md を読んでください。
- WSL では `/proc/sys/kernel/osrelease` と `findmnt -T .` を確認し、ディストリビューション、カーネル、ファイルシステムの種類を記録します。Rust の host が Linux で、Cargo と Python が Linux 側の実行ファイルであることを確認してください。Windows から同時に作業する場合はビルド先を分けます。既存のソース変更を保持し、Windows 側のビルド成果物を削除しないでください。
- Rust のバージョンは rust-toolchain.toml に従ってください。C コンパイラ、Python 3.9 以上、Perl、curl、shasum、tar、bzip2、gzip、任意で tmux の有無を確認してください。システムの parallel やエイリアスは変更しないでください。

## 実行

以下は Bash 向けです。各コマンドの終了コードとログを `target/verification/linux/` または `target/verification/wsl/` に記録します。パイプでログを取る場合は `set -o pipefail` を使います。

```bash
export CARGO_TARGET_DIR="$PWD/target/linux-native"
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --release --locked
cargo build --release --locked
export RARALLEL_BIN="$CARGO_TARGET_DIR/release/rarallel"
"$RARALLEL_BIN" --version
python3 scripts/portable.py "$RARALLEL_BIN"
python3 scripts/smoke.py "$RARALLEL_BIN"
python3 scripts/test_terminal.py -v
python3 scripts/compatibility.py --check
sh scripts/reference.sh
export GNU_PARALLEL="$PWD/target/parallel-20261222/src/parallel"
python3 scripts/differential.py --bin "$RARALLEL_BIN" --report "$CARGO_TARGET_DIR/differential.jsonl"
cargo test --locked --release --tests -- --ignored --nocapture
```

- `scripts/reference.sh` はチェックサムを検証した GNU Parallel と parcat、Text::CSV をリポジトリの target 内に展開します。取得できない場合は既存の検証済みファイルの有無を確認してください。別バージョンの結果は区別し、参照版がないまま GNU 比較を合格扱いしないでください。
- tmux が利用可能なら `PARALLEL_TMUX="$(command -v tmux)" python3 scripts/test_terminal.py -v` を追加実行してください。この試験は専用ソケットを使います。既存の tmux セッションを操作しないでください。
- 全 12,000 ケースの完全一致・意図的差異・予期しない差異を分けて報告してください。JSONL の `intentional` が真のものも内容を確認します。差分を再現する際は `--case` にケース ID を渡し、別の `--report` を指定して全件の結果を残してください。参照版の CPU 数検出が制限されていないか確認し、`-j +1` の比較結果を記録してください。
- 新規 8 系列の `workdir`、`csvblocks`、`arithmetic`、`tagvalues`、`retrycounts`、`numeric`、`namedgroups`、`cleanup` では、出力や終了状態に加えて作業ディレクトリ・生成ファイルやジョブ境界の差も確認します。`--dry-run` でも `--workdir` は作成されるため、再現は専用の一時ディレクトリで行ってください。`--shell-completion auto` の判定は個別の Rust 試験と `scripts/portable.py` で確認します。
- 個別の GNU 比較では stdout と stderr のバイト列、終了コード、TSV の双方向再開、色付き出力、圧縮、キーの振り分け、ブロックのタイムアウト、ジョブ間の待ち合わせを確認します。乱数や経過時間を含むケースではテストが何を比較したか記録してください。
- `--pipe-part`、一時ファイルの退避、FIFO、セマフォ、プロセスグループへの停止通知も確認してください。WSL の場合は利用可能なら Linux ファイルシステムと /mnt/c 配下の自分用の一時ディレクトリで同じ小さな入出力試験を実行し、改行、権限、ロック、処理時間の違いを切り分けてください。
- 新しい不具合は小さな回帰テストを加えて修正し、該当試験と全体試験を再実行してください。参照版や既存テストの期待値を安易に変更しないでください。未コミットの変更を壊さず、コミットや外部送信は行わないでください。

## 成果物

検証用ディレクトリに report.md を作成し、OS、WSL の有無、対象リビジョン、実行コマンド、終了コード、通常試験と GNU 比較それぞれの合格・失敗・スキップ数、再現方法、修正内容、制約、ログへのパスを記録してください。秘密情報や環境変数の値を丸ごと保存しないでください。最後に `git diff --check` と `git status --short` を確認して報告してください。
