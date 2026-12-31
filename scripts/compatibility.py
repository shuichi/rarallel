"""Report CLI coverage separately from semantic equivalence."""
import json
from pathlib import Path
import re
import sys

cli = Path("src/cli.rs").read_text(encoding="utf-8")
arms = cli.split("match k {", 1)[1].split('_ => bail!("unsupported GNU Parallel option:', 1)[0]
accepted = set()
for arm in re.findall(r'(?m)^            ("[\w-]+"(?:\s*\|\s*"[\w-]+")*)(?: if [^\n]*)? =>', arms):
    accepted.update(re.findall(r'"([\w-]+)"', arm))
assert "max-procs" in accepted and "ssh" not in accepted

# This table classifies the public contract, not how much code exists.
# Keep a known bug in "要改善" until its reproducer passes.
limited = set("""bin block-timeout col-sep env fast filter group-by match max-chars
max-procs plus regexp retries shard tee timeout work-dir""".split())
intentional = set("""version debug sshlogin
bar cleanup compress csv eta interactive latest-line link milestone progress recordenv
results shebang template unsafe use-compress-program use-decompress-program""".split())
platform = set("""combineexec embed memsuspend memfree tmux tmux-pane
max-line-length-allowed show-limits limit open-tty semaphore tty""".split())
improve = set()
excluded = set("""basefile controlmaster filter-hosts hgrp nonall onall parens return rpl
rsync-opts sql-and-worker sql-master sql-worker ssh ssh-delay sshloginfile transfer transfer-file trc""".split())
notes = {
    "work-dir": "展開後に親も含め自動作成。--dry-run も対象。... は --tmpdir 配下に一時作成し、背景セマフォでは不可",
    "remove-rec-sep": "通常の --pipe では空になったブロックも連番と引数を消費。--round-robin の配分に差異あり",
    "csv": "引数は CRLF を受理し不正引用は 255。--pipe では CSV 境界が -N/-n に優先。-L 単独では物理行。Perl の Unicode 警告は出さない",
    "link": "長さの異なる入力を循環。空と非空の混在は 255。--milestone 併用時も暗黙の入力破棄を避ける",
    "results": "表形式は 0 件でも初期化。ドライランでは非表形式の既存結果を保持。ディレクトリ形式で引数のないパイプ入力は連番別に保存。JSON 再開時の内部エラーは再現しない。Windows の自動生成名は予約名をエスケープ",
    "joblog": "TSV 末尾の完全な行に改行がなければ、追記時に改行を補う",
    "retry-failed": "複数のログを併用する場合、失敗コマンドや照合値が食い違えば追記前に停止",
    "sshlogin": "ローカル指定の -S : のみ",
    "env": "ローカル環境は OS 標準の継承に従う。--env _ は ignored_vars を確認。シェル関数を他のシェル向けに再構築しない",
    "recordenv": "ignored_vars には受け取った環境変数名だけをソートして保存。GNU 内部変数は追加しない",
    "silent": "指定順にかかわらず -v のコマンド表示を抑制。-t / --verbose と --dry-run の出力は維持",
    "min-version": "互換対象の 20261222 を返す。実装の充足度はこの表を参照",
    "show-limits": "OS と環境に依存。Windows はシェルと起動引数を考慮した概算",
    "max-line-length-allowed": "Unix は外部 echo で実測。Windows は 32767 UTF-16 単位",
    "debug": "init, run, autojobs, limit, all。内部診断の内容は異なる",
    "embed": "POSIX 用の自己展開する parallel 関数。env_parallel と parset は含まない",
    "combineexec": "POSIX 用。実行ファイルを同梱し、新規ファイルを生成。展開に base64 が必要",
    "shebang": "先頭でのみ解釈。ひとまとまりの引数を分割するが環境変数やコマンドは再展開しない。--shebang-wrap は対象外",
    "filter": "符号・指数表記を含む数値、剰余、文字列、正規表現による比較。複数指定で論理積。汎用式は対象外",
    "template": "出力名と本文を置換。--dry-run でも書き込みあり。入力・ログ等と衝突する出力を拒否",
    "cleanup": "--template なしは警告して続行。新規作成した同一の通常ファイルだけを削除。既存ファイルへの上書きを拒否",
    "limit": "コマンドの終了値 0・1・2 で起動・保留・直近ジョブ停止。mem と load は macOS / Linux、io は Linux の diskstats または対応する iostat が必要",
    "memsuspend": "Unix のプロセス停止・再開。測定とタイミングは OS 依存",
    "bin": "--pipe の固定ワーカーに数値キーで振り分け。列名・列番号のみ。動的並列数・再試行は不可",
    "shard": "--pipe の固定ワーカー。列名・列番号のみ。同一実行中は同じキーを同じワーカーへ送る。割当番号は不定のため、連番による再開は 255。再試行も不可",
    "shuf": "実行ごとに入力順が変わるため、--resume・--resume-failed・--resume-verified との併用は 255",
    "milestone": "引数入力で明示マーカーのみ待ち合わせ。-n などでまとめた端数も実行。--shuf はマーカーも混ぜる",
    "block-size": "負の整数はスロット当たりの目標分割数。通常の --pipe では全長を求めるため入力を最後まで一時保存",
    "block-timeout": "通常の --pipe で 1 秒以上の時間を指定。小数秒は切り捨て。計算式は不可。負の --block、--tee、--bin、--shard、--pipe-part では値の検査のみ",
    "interactive": "制御端末で確認。端末がなければエラー、回答なしの EOF は拒否。見送ったジョブの個別結果は保存しない。背景セマフォと併用不可",
    "open-tty": "子の標準入力を制御端末に接続。端末が開けなければ空の入力とし、呼び出し元のパイプを消費しない",
    "tty": "既定は 1 並列・非グループ化。端末の取得方法は OS 依存。出力オプション併用時の GNU 内部例外は再現しない",
    "tmux": "Unix、専用セッション、引数入力。全ジョブ終了時に閉じる",
    "tmux-pane": "Unix、専用ペイン、引数入力。全ジョブ終了時に閉じる",
    "latest-line": "非端末では各ジョブの最終表示を 1 回だけ出力。表示幅、更新時刻、両ストリームの読取順に差がある",
    "compress": "外部プログラムを自動選択。なければ非圧縮。--results の JSON にも出力を保持し、展開失敗はエラー",
    "use-compress-program": "Unix は /bin/sh、Windows は PATH 上の pwsh.exe で指定コマンドを実行。空の指定は起動前に拒否し、圧縮失敗はジョブ失敗",
    "use-decompress-program": "Unix は /bin/sh、Windows は PATH 上の pwsh.exe で指定コマンドを実行。空の指定は起動前に拒否。展開器の失敗による出力欠落を成功扱いしない",
    "unsafe": "一部の環境変数の文字種警告だけを抑制。値の末尾にある制御文字も自動で書き換えない",
    "max-procs": "-j0 は Unix で記述子予算に応じ最大 4096、Windows で最大 512。上限ファイルの再読込と auto の調整は独自",
    "retries": "固定回数・置換式。前後の ASCII 空白を許容。0 は無制限、非数値は実行前に拒否",
    "tag-string": "空文字または 0 の直接指定は独自タグを無効化。--tag 等があればそちらを使用。置換結果の 0 は出力。8 進エスケープは 1 桁か 3 桁",
    "nice": "Unix のみ",
    "fifo": "Unix のみ",
    "fast": "全 OS で pwsh、Unix では POSIX 系シェルにも対応。タグ・TSV ログ・対話確認の併用時は個別実行。--exec、--timeout、--results、プール等との併用不可",
    "memfree": "低メモリ時に新しいジョブを停止して再投入。再送できないストリームは対象外",
    "load": "macOS / Linux。数値、割合、相対値、上限ファイルの再読込",
    "noswap": "macOS / Linux の起動制御",
    "tee": "--pipe で全読者を同時起動できる引数リストは逐次配信。枠不足・引数ファイル・負荷制御などでは有限入力を EOF まで一時保存。--pipe-part では配信ファイル以外に引数元がなければ標準入力から引数を読む",
    "group-by": "列番号・列名で連続する同値を保持。--pipe-part では暗黙のヘッダーはファイル先頭のみ、明示すると各ブロック。分割数は異なる場合あり。CSV キー探索は先頭 8 MiB",
    "regexp": "レコード境界には Rust regex を使用。先読み・後読み・後方参照は不可。探索バッファは約 8 MiB",
    "col-sep": "バイト単位で捕捉列と一部の先読み・後読み・後方参照に対応。Perl 固有の分岐リセット等は対象外",
    "match": "後戻りは最大 100 万回。不一致は警告し、捕捉値は空文字。GNU が返すことのある 1 は補わない",
    "plus": "組み込み文字列操作、総件数、seq・slot と整数の単一演算。正規表現の置換文字列はリテラル。複合式と任意の Perl は対象外",
    "max-chars": "展開後の長さを OS 別に見積もる。スロット番号や総件数は安全側に桁を確保するため上限付近で分割・拒否位置が異なる",
    "version": "rarallel 自身のバージョンを表示",
    "semaphore": "全 OS で従来の rarallel 専用ファイルロック。Windows と対話確認は前景実行のみ。GNU とのロック共有は対象外",
    "bg": "セマフォの背景実行は Unix のみ",
    "wait": "同じキャッシュ内の rarallel のセマフォに空きができるまで待機",
    "timeout": "固定時間または完了時間の推定中央値に対する割合。実行中も更新。起動負荷、タイマー精度、中央値の推定で停止判定が変わり得る",
    "progress": "実行中・完了件数などを標準エラーに表示。CPU 情報、出力間隔、端末診断の完全一致は保証しない",
    "eta": "標準エラーに残件数・残り時間・平均時間を表示。推定方法と丸めは独自",
    "bar": "標準エラーに機械可読な進捗率、完了・残件数と入力値を表示。秒数の精度・幅・描画間隔は独自",
    "shell-completion": "bash、zsh、pwsh（補完の別名は powershell）。auto は選択したシェル名から判定。候補は rarallel 用",
}
classes = {"制限付き対応": limited, "意図的差異": intentional, "OS 制約": platform, "要改善": improve}
assert sum(map(len, classes.values())) == len(set.union(*classes.values()))
assert set.union(*classes.values()) <= accepted & notes.keys()
paths = [*Path("tests").glob("*.rs"), Path("scripts/test_terminal.py"), Path("scripts/portable.py"), Path("scripts/differential.py")]
cases = "\n".join(path.read_text(encoding="utf-8") for path in paths)


def option_flags(line):
    aliases = re.split("[=:]", line)[0].split("|")
    return [("-" if len(a) == 1 else "--") + a for a in aliases]


rows = []
public_options = {}
for line in Path("src/gnu-options.txt").read_text(encoding="utf-8").splitlines():
    if line.startswith("_"):
        continue
    flags = option_flags(line)
    name = flags[0].lstrip("-")
    if name not in accepted:
        status = "対象外" if name in excluded else "要改善"
    else:
        status = next((k for k, names in classes.items() if name in names), "対応")
    if status != "対象外":
        public_options[tuple(sorted(flags))] = (status, "=" in line or ":" in line)
    test = any(f'"{f}"' in cases for f in flags)
    rows.append((status, " ".join(f"`{f}`" for f in flags), "あり" if test else "", notes.get(name, "")))

lines = [
    "# GNU Parallel 20261222 との互換状況", "",
    "この表は `python3 scripts/compatibility.py` で生成します。内部専用オプションは省略し、別名を一行にまとめています。",
    "「対応」はサポート範囲で主要動作が一致する項目、「制限付き対応」は構文や併用条件を限定した項目です。全組み合わせの一致は保証しません。",
    "「意図的差異」は設計上維持する挙動、「OS 制約」は OS や外部環境による違いが主な項目です。「要改善」は解消予定の差異、「対象外」はサポートしない機能です。",
    "「試験内表記」は Rust 結合テストまたは差分・端末・移植性試験で指定名を検出した場合に記載します。GNU との一致の証明にはなりません。",
    "仕様として確定した範囲は [外部仕様](../SPEC.md#互換性の境界)、自動差分試験の対象と判定方法は [検証記録](validation.md) を参照してください。", "",
    "、".join(f"{status} {sum(r[0] == status for r in rows)} 件" for status in ("対応", *classes, "対象外")) + "。", "",
    "| 状態 | オプション・別名 | 試験内表記 | 備考 |", "|---|---|---|---|",
    *["| " + " | ".join(row) + " |" for row in rows],
]
dest = Path("docs/compatibility.md")
text = "\n".join(lines) + "\n"
if "--check" in sys.argv:
    if dest.read_text(encoding="utf-8") != text:
        sys.exit("Run python3 scripts/compatibility.py to update docs/compatibility.md")

    # The self-contained website groups aliases in display order and also documents EXTRA.
    extra = re.search(r'const EXTRA: &str = "([^"]+)";', cli)[1]
    for line in extra.split(r"\n"):
        public_options[tuple(sorted(option_flags(line)))] = ("独自", "=" in line or ":" in line)
    html = Path("docs/index.html").read_text(encoding="utf-8")
    data = json.loads(html.partition('id="option-data">')[2].partition("</script>")[0])
    for flags, group, value, summary, detail, example, status in data:
        expected = public_options.pop(tuple(sorted(flags.split())), None)
        if expected != (status, bool(value)) or not (group and summary and detail and example):
            sys.exit(f"Check docs/index.html option entry: {flags}")
    if public_options:
        sys.exit("Missing options in docs/index.html: " + ", ".join(key[0] for key in public_options))
else:
    dest.write_text(text, encoding="utf-8")
