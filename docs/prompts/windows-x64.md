# Windows x64 実機検証用 Codex プロンプト

このリポジトリを Windows マシン上の Codex で開き、以下を依頼してください。

---

rarallel の Windows x64 ネイティブ版を、このチェックアウトで実際にビルドして検証してください。作業ディレクトリはリポジトリのルートです。ソース ZIP を使う場合は Cargo.toml のあるディレクトリで作業し、.git がなければ Git 操作を省略してアーカイブ名と実行ファイルのバージョンを記録してください。日本語で結果を報告してください。

## 環境確認

- PowerShell（`pwsh.exe`）で `Get-Command pwsh.exe`、`git status --short`、`git rev-parse HEAD`、`[Environment]::OSVersion`、`[System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture`、`$PSVersionTable.PSVersion`、`rustup show`、`rustc -Vv`、`cargo -V`、`python --version` を確認してください。Python ランチャーしかない環境では `py -3` も使えます。
- Rust のバージョンは rust-toolchain.toml、ホストは `x86_64-pc-windows-msvc` を基準にします。MSVC の C/C++ コンパイラと Windows SDK が bundled SQLite のビルドに必要です。WSL の Linux バイナリや MinGW の検査結果は分けてください。
- README.md、SPEC.md、docs/compatibility.md と直近の変更を読み、未コミットの変更を保ってください。システム全体の設定、エイリアス、既存の GNU Parallel の設定は変更しないでください。ログは `target/verification/windows-x64/` に置きます。秘密情報や環境変数の値を丸ごと保存しないでください。

## 実行

以下を順番に実行し、各コマンドの直後に `$LASTEXITCODE` を記録してください。失敗した試験は原因を絞り込み、独立した検査も続けてください。別の Cargo ターゲットディレクトリを使っている場合は実際のバイナリパスに合わせてください。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --release --locked
cargo build --release --locked
& .\target\release\rarallel.exe --version
python scripts/portable.py .\target\release\rarallel.exe
python scripts/compatibility.py --check
```

- `scripts/portable.py` は Python 3.9 以上で実行します。一時ディレクトリで日本語と空白を含むパス、引用符、引数の境界、CSV と CRLF、タグ内の総件数、大きな整数の比較、バイナリの分割と退避、リソース割り当て、3 形式のジョブログ、検証付き再開、前景セマフォの競合・タイムアウト・再取得を試します。
- Windows の通常実行と `--fast` では既定の `pwsh.exe` を使い、`--shell` と `PARALLEL_SHELL` で `pwsh` のパスを指定した場合も確認します。`SHELL` が選択に影響しないこと、`pwsh` 以外のジョブ用シェルを指定すると終了コード 255 で拒否されること、`--exec` がシェルを介さずに動くことを確認してください。
- 同じスクリプトで、ジョブごとの `--workdir` 自動作成と再試行時の再利用、`--retries` の空白、`--filter` の指数表記、`--plus` の演算、`--tagstring 0`、`--cleanup` の警告、`--shell-completion auto` の PowerShell 判定を確認します。`--pipe --csv -N1` と `--pipe-part --group-by` は、CRLF とジョブ境界を含む生バイト列で判定します。
- `--shell-completion pwsh` と `--shell-completion powershell` の補完が一致することを確認します。`pwsh -NoProfile` の新しいセッションに読み込み、`rarallel --job` の候補に `--jobs` と `--joblog` が現れることを確認してください。
- 実際のコンソールで `--tui` の進捗、エラー表示、終了後の画面復帰を確認し、リダイレクト時に制御文字が出ないことも検査してください。対話端末が使えない場合は未検証とします。
- `--timeout`、`--halt now,fail=1`、Ctrl-C を、自分で起動した子・孫プロセスだけを対象に試してください。長時間処理の末尾に一時ファイルを書かせ、停止後にそのファイルが出現しないことと、対象 PID の終了を確認してください。Windows Job Object の失敗を見逃さないでください。名前でプロセスを一括終了しないでください。
- GNU 版との 12,000 ケースの実機比較と Unix 専用試験は別途 [Linux / WSL 用プロンプト](linux-wsl.md)で実施します。Windows の `#[cfg(unix)]` 対象外を成功数に含めないでください。

## 成果物

再現できた実装上の問題は最小の回帰テストを先に加え、既存の互換仕様と照合して修正し、該当試験と全体試験を再実行してください。期待値の緩和やテストの無効化で通さないでください。インストールや設定変更が必要な場合は不足物を明記してください。コミットや外部への送信は行わないでください。

`target/verification/windows-x64/report.md` に環境、対象リビジョン、実行コマンド、終了コード、合格・失敗・スキップの件数、確認したシェル、修正内容、未検証項目、ログの場所を残し、最後に `git diff --check` と `git status --short` を確認してください。
