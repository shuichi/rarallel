# rarallel の開発ガイド

このファイルはリポジトリ全体に適用します。作業前に [SPEC.md](SPEC.md) で外部仕様を、[互換表](docs/compatibility.md) で対象オプションの制約を確認してください。内部の処理の流れは [実行モデル](docs/architecture.md) にあります。

## 互換性の判断

- 判断が衝突したときは、実装の単純さと堅牢性、3 OS での一貫性、GNU 版単独実行時の外部動作、速度、独自機能の順に優先します。共通処理と既存の依存関係を活用し、互換モード、OS 分岐や新しい依存を増やす前に小さな修正で済むかを検討します。
- データの消失や内部例外の再現は互換性の要件に含めません。[確定した制限と差異](SPEC.md#互換性の境界) を守り、対応範囲内で発見した不具合は「要改善」に残します。「制限付き対応」「意図的差異」「OS 制約」への分類変更は挙動の修正と分けて報告します。
- 基準は **GNU Parallel 20261222 のローカル実行**です。既存スクリプトから見える引数展開、引用、出力先、出力順、終了コード、TSV の再開動作を優先します。独自機能は明示的なオプションで有効にし、既定の出力に進捗や案内を混ぜません。
- SSH 分散、リモート SQL ワーカー、任意の Perl 式は対象外です。[README で未定義としたオプション](README.md#正式サポート対象外のオプション) は別名も含めて CLI、シェル補完、互換表から除きます。
- 互換性の修正は、最小の入力とコマンドで参照版の動作を確かめ、回帰テストに残します。仕様と実測が食い違ったら、参照版、再現条件、意図した差異を記録します。既知の差異をテストの無効化で隠さないでください。
- GNU Parallel と Perl は比較試験用です。通常実行で GNU 版に処理を委譲せず、OS ごとの単一バイナリで配布できる構成を保ちます。
- セマフォは各 OS 共通の rarallel 専用ファイルロックを維持します。GNU 版との比較は各実装を個別に起動して行い、両者でのロック共有は対象外とします。

## 変更箇所と守るべき動作

| 関心事 | 主な実装と注意点 |
|---|---|
| CLI と置換 | `src/cli.rs`、`src/template.rs`、`src/predicate.rs`。コマンド以降の引数をランナーのオプションとして消費しないこと。置換は一度だけ行い、Unix の非 UTF-8 データと `--exec` の引数境界を保ちます。 |
| 入出力 | `src/input/`、`src/tee.rs`、`src/output.rs`。有界キューと一時ファイルへの退避を維持します。大きなレコード、遅い先頭ジョブ、早期終了した読み手でデータ欠落や停止が起きないか確認します。 |
| 実行と停止 | `src/scheduler.rs`、`src/executor.rs`、`src/workdir.rs`、`src/control.rs`、`src/platform.rs`。子の待機、stdin 送信、stdout・stderr 読み取りを並行して進めます。中断時は対象の子プロセスを回収し、スロットとプールを解放します。作業ディレクトリは子にだけ設定し、入力の展開結果を自動削除の対象にしません。 |
| ログと再開 | `src/joblog.rs`、`src/results.rs`。ジョブ連番、初回スロット、現在のスロット、試行番号を区別します。TSV の列順、JSONL・SQLite の試行履歴、既存ログの読み込みを確認します。 |
| 端末 | `src/ui.rs`、`src/terminal.rs`。TUI がジョブの stdin を消費しないようにします。端末表示とリダイレクト時の出力を別々に検証します。 |

Tokio のワーカースレッドを同期 I/O で長時間占有しないでください。キャンセル不能な標準入力の読み取りは専用スレッドに隔離します。OS 固有の処理は `cfg` で分け、`unsafe` には安全性の根拠を `SAFETY` コメントで残します。

## ビルドと検証

Rust の版は [rust-toolchain.toml](rust-toolchain.toml)、Edition と依存関係は [Cargo.toml](Cargo.toml) に従います。組み込み SQLite のビルドには C コンパイラが必要です。リポジトリ直下で変更箇所の試験から始め、Rust の変更後は次を実行します。

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 scripts/compatibility.py --check
```

- **GNU 比較**　通常の `cargo test` では参照版を要する試験がスキップされます。macOS / Linux では `sh scripts/reference.sh` で固定版と依存物を取得し、チェックサム検証後に比較します。検証済みの参照版がある場合は下記のコマンドで再実行できます。

  ```sh
  GNU_PARALLEL="$PWD/target/parallel-20261222/src/parallel" cargo test --locked --tests -- --ignored --nocapture
  ```

- **試験の隔離**　GNU 比較は一時ディレクトリ内で `HOME` と `PARALLEL_HOME` を分離し、両方に `--plain`、`PARALLEL_SHELL=/bin/sh`、`LC_ALL=C` を使います。GNU Parallel 20261222 では `--plain` だけで引用案内を抑制できます。決定的な出力は両ストリームの生バイト列と終了状態で比較します。割り当てが変動する `--shard` では同一キーの同居と全レコードの保存を検査します。
- **自動差分試験**　参照版とリリース版を用意し、`python3 scripts/differential.py` で一括比較します。`--case csv` で系列を、`--case csv-6-0-0` で単一ケースを再現できます。全 29 系列 12,000 件のうち `--quick` で 1,202 件を再現可能な形で抽出します。出力先に関わる変更ではファイルの内容と空ディレクトリの有無も検査します。差分は意図的なものも含め `target/differential.jsonl` に記録し、`--strict` で全差分を失敗にできます。再現時は `--report` で別の保存先を指定し、初回の記録を残してください。
- **実機試験**　`cargo build --locked --release` 後、3 OS 共通で `python3 scripts/portable.py`、Unix では追加で `python3 scripts/smoke.py` と `RARALLEL_BIN=target/release/rarallel python3 scripts/test_terminal.py -v` を使います。tmux の試験には `PARALLEL_TMUX` に実行ファイルのパスを指定します。Windows では Python の起動名を環境に合わせます。詳細は [Windows x64](docs/prompts/windows-x64.md) と [Linux・WSL](docs/prompts/linux-wsl.md) を参照してください。
- **完了報告**　実行した環境、成功・失敗、未実施の試験、残る差異を明記します。クロスターゲットの型検査と実機での実行結果は区別してください。

## 仕様と生成物

- 外部仕様を変えたら [SPEC.md](SPEC.md) と関連する README、`src/help.txt`、`src/completion.rs`、`man/rarallel.1` を確認します。利用者向けの説明は既存の言語に合わせます。
- `docs/compatibility.md` は生成物です。`src/cli.rs` の解析結果と `scripts/compatibility.py` の分類・注記を確認し、`python3 scripts/compatibility.py` で再生成します。オプション名の検出だけで互換性を判定しないでください。
- `src/gnu-options.txt` は rarallel が認識する GNU 版のオプション名と別名の一覧です。除外ルールは `scripts/options.py` で管理し、`python3 scripts/options.py target/parallel-20261222/src/parallel` で再生成します。rarallel 独自の指定は `src/cli.rs` の `EXTRA` に定義します。
- 試験ログ、参照版、ビルド成果物は `target/` に置きます。文書だけの変更では、リンク、記載したコマンドや既定値、該当する生成物の整合性を確認します。
