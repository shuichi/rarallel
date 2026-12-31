//! Completions advertise only implemented options. gnu-options.txt also lists
//! options recognized for diagnostics, including remote and Perl features.
use anyhow::{Result, bail};

const FLAGS: &str = "
-h --help -V --version --plain --silent
--use-cores-instead-of-threads --use-cpus-instead-of-cores --use-sockets-instead-of-threads
--number-of-cores --number-of-cpus --number-of-sockets --number-of-threads --noswap
--tty -o --open-tty --interactive -p --tmux --tmux-pane --shebang
--compress --color --color-failed --ctag --latest-line --cleanup --record-env
--show-limits --max-line-length-allowed --embed --unsafe
--semaphore --wait --fg --bg -k --keep-order --no-keep-order --group -u --ungroup
--line-buffer --lb --tag --files --files0 -v -t --verbose --dry-run -0 --null
--link -r --no-run-if-empty --skip-first-line --xargs -m -X --csv --shuf --shuffle
-q --quote --shell-quote --plus --fast --resume --resume-failed --retry-failed
--resume-verified --eta --bar --progress --pipe --pipe-part --pipepart --regexp
--remove-rec-sep --round-robin --cat --fifo --tee --exec --check --tui --summary";

const VALUES: &str = "
-J --profile -j -P --jobs --max-procs --load --memfree --id --semaphore-name
--semaphore-timeout --term-seq --tagstring --tag-string -d --delimiter --arg-sep
--arg-file-sep -E --eof -n --max-args -N --max-replace-args -L --max-lines
-s --max-chars --header -C --colsep --col-sep --match -I --replace
--seqreplace --slotreplace --extensionreplace --basenamereplace --dirnamereplace
--basenameextensionreplace --process-slot-var --timeout --delay --retries --halt
--halt-on-error --nice --total-jobs --block --block-size --recstart --recend
--ctag-string --use-compress-program --use-decompress-program --linkinputsource
--memsuspend --limit --min-version --block-timeout --bin --shard --milestone
--debug --template --filter --env --group-by --groupby --pool --buffer-limit --memory-limit";

const FILES: &str = "
--combineexec -a --arg-file --results --joblog --jl --joblog-jsonl --joblog-sqlite --shell";
const DIRS: &str = "--tmpdir --workdir --work-dir";
const CHOICES: &[(&str, &str)] = &[
    ("--shell-completion", "auto bash zsh powershell pwsh"),
    ("--trim", "n l r lr rl"),
];

pub(crate) fn auto(shell: &std::ffi::OsStr) -> Result<String> {
    let name = std::path::Path::new(shell)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    generate(name.strip_suffix(".exe").unwrap_or(&name)).map_err(|_| {
        crate::compat::Diagnostic(format!(
            "--shellcompletion is not implemented for '{}'.",
            shell.to_string_lossy()
        ))
        .into()
    })
}

pub fn generate(shell: &str) -> Result<String> {
    match shell {
        "bash" => Ok(bash()),
        "zsh" => Ok(zsh()),
        "powershell" | "pwsh" => Ok(powershell()),
        _ => bail!("--shell-completion expects auto, bash, zsh or powershell"),
    }
}

fn available(flags: &str) -> impl Iterator<Item = &str> {
    flags.split_whitespace().filter(|&name| {
        let unix = matches!(
            name,
            "--bg" | "--fifo" | "--nice" | "--tmux" | "--tmux-pane" | "--combineexec" | "--embed"
        );
        let monitored = matches!(
            name,
            "--number-of-cores"
                | "--number-of-cpus"
                | "--number-of-sockets"
                | "--use-cores-instead-of-threads"
                | "--use-cpus-instead-of-cores"
                | "--use-sockets-instead-of-threads"
                | "--load"
                | "--memfree"
                | "--memsuspend"
                | "--noswap"
        );
        (!unix || cfg!(unix)) && (!monitored || cfg!(any(target_os = "macos", target_os = "linux")))
    })
}

fn option_lists() -> (String, String) {
    let choices = CHOICES.iter().map(|(flag, _)| *flag);
    let options = [FLAGS, VALUES, FILES, DIRS]
        .into_iter()
        .flat_map(available)
        .chain(choices.clone())
        .collect::<Vec<_>>()
        .join(" ");
    let takes_value = [VALUES, FILES, DIRS]
        .into_iter()
        .flat_map(available)
        .chain(choices)
        .collect::<Vec<_>>()
        .join("|");
    (options, takes_value)
}

fn powershell() -> String {
    let (options, values) = option_lists();
    let choices = CHOICES
        .iter()
        .map(|(flag, words)| format!("        '{flag}' = '{words}'.Split(' ')"))
        .collect::<Vec<_>>()
        .join("\n");
    // Only constant option names are embedded. Never evaluate the partially
    // typed command, which may contain expressions or subcommands.
    format!(
        r#"Register-ArgumentCompleter -Native -CommandName rarallel,rarallel.exe -ScriptBlock {{
    param($wordToComplete, $commandAst, $cursorPosition)
    $options = '{options}'.Split(' ')
    $values = '{values}'.Split('|')
    $choices = @{{
{choices}
    }}
    $pending = $null
    foreach ($element in $commandAst.CommandElements | Select-Object -Skip 1) {{
        if ($element.Extent.EndOffset -ge $cursorPosition) {{ break }}
        if ($pending) {{ $pending = $null; continue }}
        $arg = $element.Extent.Text
        if ($arg -eq '--' -or !$arg.StartsWith('-')) {{ return }}
        if ($values -ccontains $arg) {{ $pending = $arg }}
    }}
    if ($pending) {{ $options = $choices[$pending] }}
    elseif (!$wordToComplete.StartsWith('-')) {{ return }}
    foreach ($option in $options) {{
        if ($option.StartsWith($wordToComplete, [StringComparison]::Ordinal)) {{ $option }}
    }}
}}"#
    )
}

fn bash() -> String {
    let (options, takes_value) = option_lists();
    let mut values = String::new();
    for (flag, words) in CHOICES {
        values.push_str(&format!(
            "        {flag}) COMPREPLY=( $(compgen -W '{words}' -- \"$cur\") ) ;;\n"
        ));
    }
    // All compgen -W word lists contain only literals supplied above. File
    // completion goes through Bash itself to retain spaces and quoting.
    format!(
        r#"_rarallel_complete() {{
    local cur="${{COMP_WORDS[COMP_CWORD]}}" i next=""
    COMPREPLY=()
    for ((i=1; i<COMP_CWORD; ++i)); do
        if [[ -n $next ]]; then next=""; continue; fi
        case "${{COMP_WORDS[i]}}" in
            --) return 0 ;;
            {takes_value}) next="${{COMP_WORDS[i]}}" ;;
            -*) ;;
            *) return 0 ;;
        esac
    done
    case "$next" in
{values}        "") if [[ $cur == -* ]]; then
                COMPREPLY=( $(compgen -W '{options}' -- "$cur") )
            else
                COMPREPLY=( $(compgen -c -- "$cur") )
            fi ;;
    esac
    return 0
}}
complete -o default -F _rarallel_complete rarallel"#
    )
}

fn zsh() -> String {
    use std::fmt::Write;
    let mut script = String::from("#compdef rarallel\n_rarallel_complete() {\n  _arguments -s -S");
    for (flags, suffix) in [
        (FLAGS, ""),
        (VALUES, ":value:"),
        (FILES, ":file:_files"),
        (DIRS, ":directory:_directories"),
    ] {
        for flag in available(flags) {
            write!(script, " \\\n    '{flag}{suffix}'").unwrap();
        }
    }
    for (flag, words) in CHOICES {
        write!(script, " \\\n    '{flag}:value:({words})'").unwrap();
    }
    script.push_str(" \\\n    '1:command:_command_names' '*:argument:_files'\n}\n");
    script.push_str(
        r#"if [[ ${funcstack[1]} == _rarallel ]]; then
  _rarallel_complete
else
  compdef _rarallel_complete rarallel
fi"#,
    );
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_lists_only_implemented_options() {
        for shell in ["bash", "zsh", "powershell", "pwsh"] {
            let script = generate(shell).unwrap();
            let has_option =
                |option: &str| script.split([' ', '\'', ':', '|']).any(|s| s == option);
            for option in [
                "--jobs",
                "--joblog",
                "--pool",
                "--resume-verified",
                "--pipe-part",
                "--xargs",
                "--silent",
                "-X",
            ] {
                assert!(has_option(option), "{shell} missing {option}");
            }
            for option in [
                "--rpl",
                "--sshlogin",
                "--transfer",
                "--tollef",
                "--gnu",
                "--exit",
                "-x",
                "--session",
                "--citation",
                "--bibtex",
                "--will-cite",
                "--willcite",
                "--nn",
                "--nonotice",
                "--no-notice",
            ] {
                assert!(!has_option(option), "{shell} unexpectedly offers {option}");
            }
        }
        assert!(generate("unknown").is_err());
    }
}
