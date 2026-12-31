//! Expand command words as bytes. Only the template is scanned, never the
//! inserted values (which can themselves contain braces or shell syntax).
pub(crate) mod length;

use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    path::Path,
};

use anyhow::{Result, bail, ensure};
use memchr::{memchr, memmem};
use regex::bytes::{Regex, RegexBuilder};

use crate::{
    field_regex::FieldRegex,
    model::{Job, TemplateOptions},
    os, raw,
};

type Pools = BTreeMap<String, String>;

/// Resolve +N references after parsing the full command line. GNU permits
/// references to later input sources, e.g. --match +2 --match '([a-z]+)'.
pub fn compile_matches(patterns: &[String]) -> Result<Vec<FieldRegex>> {
    let mut matches = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let expression = if let Some(n) = pattern.strip_prefix('+') {
            let index = n.parse::<usize>()?;
            let Some(target) = index.checked_sub(1).and_then(|i| patterns.get(i)) else {
                bail!("missing --match source {index}");
            };
            target
        } else {
            pattern
        };
        matches.push(FieldRegex::new(expression, false)?);
    }
    Ok(matches)
}

pub fn validate_pattern(pattern: &OsStr) -> Result<()> {
    ensure!(
        memmem::find(&raw(pattern), b"{=").is_none(),
        "Perl replacement expressions are not supported"
    );
    Ok(())
}

pub fn validate(opts: &TemplateOptions) -> Result<()> {
    // This public helper has no input settings, so allow named columns.
    validate_words(opts, &Pools::new(), opts.command.iter(), true)
}

fn patterns(o: &crate::cli::Options) -> impl Iterator<Item = &OsString> {
    o.template
        .command
        .iter()
        .chain(&o.tag)
        .chain(&o.workdir)
        .chain(&o.results)
        .chain(&o.retry_expression)
        .chain(o.templates.iter().flat_map(|(dest, body)| [dest, body]))
        .chain(o.filters.iter().flat_map(|f| f.operands()))
}

pub(crate) fn validate_patterns(o: &crate::cli::Options) -> Result<()> {
    validate_words(
        &o.template,
        &o.input.sizing_pools,
        patterns(o),
        o.input.header.is_some(),
    )
}

fn validate_words<'a>(
    opts: &TemplateOptions,
    pools: &Pools,
    words: impl Iterator<Item = &'a OsString>,
    named_columns: bool,
) -> Result<()> {
    ensure!(
        !opts.exec || !opts.command.is_empty(),
        "--exec requires an executable"
    );
    for (_, name) in aliases(opts) {
        ensure!(!name.is_empty(), "a replacement string cannot be empty");
    }
    let example = Job {
        seq: 1,
        args: vec![],
        headers: Default::default(),
        payload: None,
    };
    let ctx = Context {
        opts,
        job: &example,
        slot: 1,
        pools,
    };
    for word in words {
        validate_pattern(word)?;
        // Reject malformed expressions and formats before launching jobs.
        for token in ctx.parse(&raw(word))? {
            let Token::Field(field) = token else { continue };
            // Headers such as {sequence} and {slot/} are resolved at run time.
            let possible_header = named_columns
                && field
                    .op
                    .strip_prefix("seq")
                    .or_else(|| field.op.strip_prefix("slot"))
                    .is_some_and(|expr| {
                        matches!(expr, "/" | "//" | "/.")
                            || !expr
                                .trim_ascii_start()
                                .starts_with(['+', '-', '*', '/', '%'])
                    });
            if !possible_header && !matches!(field.op, "##" | "0#") {
                // Reuse the runtime parser for arithmetic, regexes and bounds.
                // The job count is only available after reading the input.
                ctx.value(field.op, b"")?;
            }
            if let Some(spec) = field.format {
                format_field(b"0", spec)?;
            }
        }
    }
    Ok(())
}

/// Count only when a parsed replacement actually uses the total. Regex
/// literals, input values and escaped output are never scanned for fields.
pub(crate) fn needs_total(o: &crate::cli::Options) -> Result<bool> {
    if !o.template.plus {
        return Ok(false);
    }
    let example = Job {
        seq: 1,
        args: vec![],
        headers: Default::default(),
        payload: None,
    };
    let ctx = Context {
        opts: &o.template,
        job: &example,
        slot: 1,
        pools: &o.input.sizing_pools,
    };
    for word in patterns(o) {
        if word.as_encoded_bytes().contains(&b'#')
            && ctx.parse(&raw(word))?.iter().any(|token| {
                matches!(
                    token,
                    Token::Field(Field {
                        op: "##" | "0#",
                        ..
                    })
                )
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The two filtering replacements leave the argument unchanged when the
/// combination is accepted. Sequence numbers are assigned before filtering.
pub fn skip(opts: &TemplateOptions, job: &Job) -> bool {
    if !opts.plus || job.args.len() < 2 {
        return false;
    }
    static FILTER: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = FILTER.get_or_init(|| Regex::new(r"\{(?:-?[0-9]+)?(uniq|choose_k)\}").unwrap());
    for word in &opts.command {
        for captured in re.captures_iter(word.as_encoded_bytes()) {
            if &captured[1] == b"uniq" {
                let mut unique = std::collections::HashSet::new();
                if job.args.iter().any(|a| !unique.insert(a)) {
                    return true;
                }
            } else if job.args.windows(2).any(|pair| pair[0] >= pair[1]) {
                return true;
            }
        }
    }
    false
}

pub fn render(
    opts: &TemplateOptions,
    job: &Job,
    slot: usize,
    pools: &Pools,
) -> Result<Vec<OsString>> {
    let ctx = Context {
        opts,
        job,
        slot,
        pools,
    };
    let words = opts.command.iter().map(|w| raw(w)).collect::<Vec<_>>();
    if words.is_empty() {
        ensure!(!opts.exec, "--exec requires an executable");
        // The default command is the input line verbatim, even with -I.
        let mut result = Vec::new();
        for arg in &job.args {
            result.push(if opts.quote {
                quote(arg, &opts.shell)?
            } else {
                arg.clone()
            });
        }
        return shell_command(opts, result);
    }

    let mut parsed = words
        .iter()
        .map(|w| ctx.parse(w))
        .collect::<Result<Vec<_>>>()?;
    if job.payload.is_none()
        && !parsed
            .iter()
            .flatten()
            .any(|t| matches!(t, Token::Field(_)))
    {
        parsed.push(vec![Token::Field(Field::input())]);
    }
    // GNU leaves replacements unquoted when they form the command itself.
    // V={} and "echo {}" still need normal argument quoting.
    let in_program = parsed[0]
        .iter()
        .find_map(|t| match t {
            Token::Text(s) if s.iter().any(|b| b" \t\n=".contains(b)) => Some(false),
            Token::Field(_) => Some(true),
            _ => None,
        })
        .unwrap_or(false);
    let quote_values = !opts.exec && !opts.quote && !in_program;
    let mut argv = Vec::new();
    for tokens in &parsed {
        if argv_context(opts) {
            // In direct execution the caller already supplied one argv word.
            // Embedded spaces and tabs are literal parts of that word.
            let mut word = Vec::new();
            ctx.append_group(tokens, false, &mut word, &mut argv)?;
            argv.push(word);
        } else {
            ctx.append_word(tokens, quote_values, &mut argv)?;
        }
    }
    if opts.exec {
        return Ok(argv.iter().map(|v| os(v)).collect());
    }
    if opts.quote {
        for word in &mut argv {
            *word = quote(word, &opts.shell)?;
        }
    }
    shell_command(opts, argv)
}

fn argv_context(opts: &TemplateOptions) -> bool {
    opts.exec && (opts.context || opts.max_replace_args.is_some())
}

fn shell_command(opts: &TemplateOptions, mut words: Vec<Vec<u8>>) -> Result<Vec<OsString>> {
    if opts.quote && powershell(&opts.shell) {
        // PowerShell treats a quoted executable as a string expression until
        // it sees the invocation operator.
        words.insert(0, b"&".to_vec());
    }
    Ok(vec![os(&words.join(&b' '))])
}

/// Tags and filenames use exactly the same substitution rules without shell
/// quoting, and they never receive an implicit trailing {}.
pub fn expand(
    opts: &TemplateOptions,
    job: &Job,
    slot: usize,
    pools: &Pools,
    pattern: &OsStr,
) -> Result<OsString> {
    validate_pattern(pattern)?;
    let ctx = Context {
        opts,
        job,
        slot,
        pools,
    };
    let mut result = Vec::new();
    ctx.append_word(&ctx.parse(&raw(pattern))?, false, &mut result)?;
    Ok(os(&result.join(&b' ')))
}

fn aliases(opts: &TemplateOptions) -> impl Iterator<Item = (&str, &str)> {
    [
        ("{}", &opts.replace),
        ("{#}", &opts.seqreplace),
        ("{%}", &opts.slotreplace),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, value.as_deref()?)))
    .chain(
        opts.replacements
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    )
    .filter(|(old, new)| old != new)
}

struct Context<'a> {
    opts: &'a TemplateOptions,
    job: &'a Job,
    slot: usize,
    pools: &'a Pools,
}

enum Token<'a> {
    Text(&'a [u8]),
    Field(Field<'a>),
}

#[derive(Clone, Copy)]
struct Field<'a> {
    position: Option<isize>,
    capture: Option<(usize, usize)>,
    op: &'a str,
    format: Option<&'a str>,
}

impl Field<'_> {
    fn input() -> Self {
        Self {
            position: None,
            capture: None,
            op: "",
            format: None,
        }
    }

    fn repeated(&self) -> bool {
        self.position.is_none()
            && !matches!(
                self.op,
                "#" | "%" | "##" | "0#" | "0%" | "host" | "sshlogin" | "hgrp" | "agrp"
            )
            && !self.op.starts_with('@')
    }
}

impl<'a> Context<'a> {
    fn parse(&self, mut input: &'a [u8]) -> Result<Vec<Token<'a>>> {
        let mut result = vec![];
        let mut cursor = 0;
        let aliases: Vec<_> = aliases(self.opts).collect();
        while cursor < input.len() {
            if aliases.is_empty() {
                let Some(next) = memchr(b'{', &input[cursor..]) else {
                    break;
                };
                cursor += next;
            }
            let tail = &input[cursor..];
            let mut matched = aliases
                .iter()
                .filter(|(_, new)| !new.is_empty() && tail.starts_with(new.as_bytes()))
                .max_by_key(|(_, new)| new.len())
                .map(|(old, new)| {
                    (
                        Field {
                            op: old.trim_start_matches('{').trim_end_matches('}'),
                            ..Field::input()
                        },
                        new.len(),
                    )
                });
            if matched.is_none()
                && tail[0] == b'{'
                && let Some(end) = memchr(b'}', tail)
                && let Ok(key) = std::str::from_utf8(&tail[1..end])
            {
                matched = self.field(key)?.map(|f| (f, end + 1));
            }
            if let Some((field, len)) = matched {
                if cursor > 0 {
                    result.push(Token::Text(&input[..cursor]));
                }
                result.push(Token::Field(field));
                input = &tail[len..];
                cursor = 0;
            } else {
                cursor += 1;
            }
        }
        if !input.is_empty() {
            result.push(Token::Text(input));
        }
        Ok(result)
    }

    fn field(&self, key: &'a str) -> Result<Option<Field<'a>>> {
        let (mut op, format) = match key.find(":%") {
            Some(n) => (&key[..n], Some(&key[n + 2..])),
            None => (key, None),
        };
        let mut position = None;
        let mut capture = None;
        if let Some(pool) = op.strip_prefix('@')
            && self.pools.contains_key(pool)
        {
            ensure!(
                !self.job.headers.contains_key(op),
                "pool {pool} conflicts with a column header"
            );
            return Ok(Some(Field {
                position,
                capture,
                op,
                format,
            }));
        }
        if !self.job.headers.is_empty() {
            for suffix in ["", "/.", "//", ".", "/"] {
                if let Some(name) = op.strip_suffix(suffix)
                    && let Some(pos) = self.job.headers.get(name)
                {
                    return Ok(Some(Field {
                        position: Some(*pos as isize),
                        capture,
                        op: suffix,
                        format,
                    }));
                }
            }
        }
        if !(self.opts.plus && matches!(op, "0#" | "0%")) {
            let sign = usize::from(op.starts_with('-'));
            let digits = op.as_bytes()[sign..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits > 0 {
                let n = op[..sign + digits].parse::<isize>()?;
                position = (n != 0).then_some(n);
                op = op[sign + digits..].trim_start();
                if let Some(number) = op.strip_prefix('.')
                    && number.as_bytes().first().is_some_and(u8::is_ascii_digit)
                {
                    let digits = number.bytes().take_while(u8::is_ascii_digit).count();
                    let group = number[..digits].parse::<usize>()?;
                    ensure!(
                        n > 0 && n as usize <= self.opts.matches.len(),
                        "{{{key}}} requires corresponding --match"
                    );
                    ensure!(group > 0, "--match capture groups start at 1");
                    capture = Some((n as usize - 1, group));
                    op = number[digits..].trim_start();
                }
            }
        }
        // A custom braced token such as -I '{file}' also accepts {2file}.
        let inner = |s: &'a str| s.strip_prefix('{').and_then(|s| s.strip_suffix('}'));
        if let Some(original) = aliases(self.opts)
            .find_map(|(old, new)| (inner(new) == Some(op)).then(|| inner(old)).flatten())
        {
            op = original;
        } else if aliases(self.opts).any(|(old, _)| inner(old) == Some(op)) {
            return Ok(None);
        }
        match op {
            "" | "/" | "//" | "/." | "." | "#" | "%" => (),
            _ if self.opts.plus && plus_operator(op) => (),
            _ => return Ok(None),
        }
        // GNU's single-value operators use an implicit position of 1. An
        // explicit position is prefixed to it, so {2#} looks for argument 21.
        if matches!(op, "#" | "%" | "##" | "0#" | "0%")
            && let Some(p) = position
        {
            position = Some(p.saturating_mul(10).saturating_add(p.signum()));
        }
        Ok(Some(Field {
            position,
            capture,
            op,
            format,
        }))
    }

    fn append_word(
        &self,
        tokens: &[Token<'a>],
        quote_values: bool,
        argv: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        let mut word = Vec::new();
        if self.opts.context || self.opts.max_replace_args.is_some() {
            // -X and -N repeat the surrounding word with each input, even
            // when multiple shell words occur inside a single command string.
            let mut group = vec![];
            for token in tokens {
                match token {
                    Token::Text(s) => {
                        let mut rest = *s;
                        while let Some(n) = memchr::memchr2(b' ', b'\t', rest) {
                            group.push(Token::Text(&rest[..n]));
                            self.append_group(&group, quote_values, &mut word, argv)?;
                            group.clear();
                            word.push(rest[n]);
                            rest = &rest[n + 1..];
                        }
                        group.push(Token::Text(rest));
                    }
                    Token::Field(f) => group.push(Token::Field(*f)),
                }
            }
            self.append_group(&group, quote_values, &mut word, argv)?;
        } else {
            for t in tokens {
                self.append_group(std::slice::from_ref(t), quote_values, &mut word, argv)?;
            }
        }
        argv.push(word);
        Ok(())
    }

    fn append_group(
        &self,
        group: &[Token<'a>],
        quote_values: bool,
        word: &mut Vec<u8>,
        argv: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        let n = if group
            .iter()
            .any(|token| matches!(token, Token::Field(f) if f.repeated()))
        {
            self.job.args.len().max(1)
        } else {
            1
        };
        for i in 0..n {
            if i > 0 {
                argv.push(std::mem::take(word));
            }
            for token in group {
                match token {
                    Token::Text(literal) => word.extend_from_slice(literal),
                    Token::Field(field) => {
                        let arg = match field.position {
                            Some(p) => {
                                let len = self.job.args.len() as isize;
                                let mut index = if p > 0 { p - 1 } else { len + p };
                                // A negative result indexes from the end again in Perl.
                                if index < 0 {
                                    index += len;
                                }
                                let Some(value) = self.job.args.get(index as usize) else {
                                    continue;
                                };
                                value.as_slice()
                            }
                            None => self.job.args.get(i).map_or(&[][..], Vec::as_slice),
                        };
                        if self.opts.max_replace_args == Some(0) && field.repeated() {
                            continue;
                        }
                        let arg = if let Some((source, group)) = field.capture {
                            let re = &self.opts.matches[source];
                            if let Some(capture) = re.capture(arg, group)? {
                                capture
                            } else {
                                eprintln!(
                                    "rarallel: Warning: '{}' did not match '{}'",
                                    String::from_utf8_lossy(arg),
                                    re.as_str()
                                );
                                &[]
                            }
                        } else {
                            arg
                        };
                        let mut value = self.value(field.op, arg)?;
                        if let Some(fmt) = field.format {
                            value = Cow::Owned(format_field(&value, fmt)?);
                        }
                        if quote_values
                            && !matches!(field.op, "host" | "sshlogin" | "hgrp" | "agrp")
                        {
                            word.extend(quote(&value, &self.opts.shell)?);
                        } else {
                            word.extend_from_slice(&value);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn value(&self, op: &str, arg: &'a [u8]) -> Result<Cow<'a, [u8]>> {
        use Cow::{Borrowed, Owned};
        let seq = self.job.seq;
        let slot = self.slot;
        let total = || {
            self.opts
                .total_jobs
                .ok_or_else(|| anyhow::anyhow!("{{{op}}} requires the total job count"))
        };
        let result: Cow<'a, [u8]> = match op {
            "" | "uniq" | "choose_k" => Borrowed(arg),
            "#" => Owned(seq.to_string().into_bytes()),
            "%" => Owned(slot.to_string().into_bytes()),
            "/" => Borrowed(basename(arg)),
            "//" => Borrowed(dirname(arg)),
            "." | ".." | "..." | "/." | "/.." | "/..." => {
                let (s, dots) = if let Some(dots) = op.strip_prefix('/') {
                    (basename(arg), dots)
                } else {
                    (arg, op)
                };
                Borrowed(extension(s, dots.len()).map_or(s, |(base, _)| base))
            }
            "+/" => Borrowed(
                arg.iter()
                    .rposition(is_separator)
                    .map_or(&[][..], |n| &arg[..n]),
            ),
            "+." => Borrowed(
                arg.iter()
                    .rposition(|&b| b == b'.')
                    .map_or(&[][..], |i| &arg[i + 1..]),
            ),
            "+.." | "+..." => {
                Borrowed(extension(arg, op.len() - 1).map_or(&[][..], |(_, ext)| ext))
            }
            "##" => Owned(total()?.to_string().into_bytes()),
            "0#" => {
                Owned(format!("{seq:0width$}", width = total()?.to_string().len()).into_bytes())
            }
            "0%" => Owned(
                format!("{slot:0width$}", width = self.opts.jobs.to_string().len()).into_bytes(),
            ),
            "host" => Borrowed(b"${PARALLEL_SSHHOST}"),
            "sshlogin" => Borrowed(b"${PARALLEL_SSHLOGIN}"),
            "hgrp" => Borrowed(b"${PARALLEL_HOSTGROUPS}"),
            "agrp" => Borrowed(b"${PARALLEL_ARGHOSTGROUPS}"),
            _ if op.starts_with('@') => Borrowed(self.pools[&op[1..]].as_bytes()),
            _ if let Some(expr) = op.strip_prefix("seq") => Owned(counter(seq, expr)?.into_bytes()),
            _ if let Some(expr) = op.strip_prefix("slot") => {
                Owned(counter(slot, expr)?.into_bytes())
            }
            _ => return dynamic(op, arg),
        };
        Ok(result)
    }
}

// GNU permits arbitrary Perl after seq and slot. Accept a single operator
// and a signed integer only, even when the expression is part of an argument.
fn counter(value: usize, expr: &str) -> Result<String> {
    let expr = expr.trim_ascii();
    let Some(operator) = expr.chars().next() else {
        return Ok(value.to_string());
    };
    let operand = expr[operator.len_utf8()..].trim_ascii();
    let rhs = i128::from_str_radix(operand, integer_radix(operand))?;
    let lhs = value as i128;
    let result = match operator {
        '+' => lhs.checked_add(rhs),
        '-' => lhs.checked_sub(rhs),
        '*' => lhs.checked_mul(rhs),
        '/' | '%' if rhs == 0 => bail!("--plus cannot divide by zero"),
        '/' if lhs % rhs != 0 => return Ok(number_string(lhs as f64 / rhs as f64)),
        '/' => Some(lhs / rhs),
        '%' => {
            let rem = lhs % rhs;
            Some(if rhs < 0 && rem != 0 { rem + rhs } else { rem })
        }
        _ => bail!("unsupported --plus operator {operator}"),
    };
    Ok(result
        .ok_or_else(|| anyhow::anyhow!("--plus integer overflow"))?
        .to_string())
}

// Bare integer operands in both --plus and --filter follow Perl's octal
// convention. Strings, including quoted numbers, retain their original bytes.
pub(crate) fn integer_radix(text: &str) -> u32 {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.len() > 1 && digits.starts_with('0') && digits.bytes().all(|c| c.is_ascii_digit()) {
        8
    } else {
        10
    }
}

pub(crate) fn number_string(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    // Perl stringifies a floating-point value with 15 significant digits.
    scientific(value, 'g', 15, false)
}

fn is_separator(c: &u8) -> bool {
    *c == b'/' || (cfg!(windows) && *c == b'\\')
}

fn basename(path: &[u8]) -> &[u8] {
    path.rsplit(is_separator).next().unwrap_or_default()
}

fn dirname(path: &[u8]) -> &[u8] {
    let end = path
        .iter()
        .rposition(|c| !is_separator(c))
        .map_or(0, |i| i + 1);
    let Some(sep) = path[..end].iter().rposition(is_separator) else {
        return if path.first().is_some_and(is_separator) {
            &path[..1]
        } else {
            b"."
        };
    };
    if cfg!(windows) && sep == 2 && path[1] == b':' {
        return &path[..3];
    }
    let n = path[..sep]
        .iter()
        .rposition(|c| !is_separator(c))
        .map_or(1, |i| i + 1);
    &path[..n]
}

fn extension(path: &[u8], count: usize) -> Option<(&[u8], &[u8])> {
    let i = path
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, c)| !is_separator(c))
        .filter(|(_, c)| **c == b'.')
        .nth(count - 1)?
        .0;
    Some((&path[..i], &path[i + 1..]))
}

fn plus_operator(op: &str) -> bool {
    if let Some(range) = op.strip_prefix(':') {
        let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        return range.strip_prefix('-').is_some_and(|s| !s.is_empty())
            || numeric(range)
            || range
                .split_once(':')
                .is_some_and(|(a, b)| numeric(a) && numeric(b));
    }
    matches!(
        op,
        "0#" | "0%"
            | ".."
            | "..."
            | "/.."
            | "/..."
            | "+/"
            | "+."
            | "+.."
            | "+..."
            | "host"
            | "sshlogin"
            | "hgrp"
            | "agrp"
            | "choose_k"
            | "uniq"
    ) || op.starts_with("seq")
        || op.starts_with("slot")
        || (op.len() > 1 && op.starts_with(['#', '%', '^', ',']))
        || op.strip_prefix('/').is_some_and(|s| s.contains('/'))
}

// --plus operators use byte-oriented regular expressions, without interpreting
// the argument or the replacement as Perl code.
fn dynamic<'a>(op: &str, arg: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    if let Some(fallback) = op.strip_prefix(":-") {
        return Ok(if arg.is_empty() || arg == b"0" {
            Cow::Owned(fallback.as_bytes().to_vec())
        } else {
            Cow::Borrowed(arg)
        });
    }
    if let Some(bounds) = op.strip_prefix(':') {
        let (from, len) = bounds
            .split_once(':')
            .map_or((bounds, None), |(f, l)| (f, Some(l)));
        let start = from.parse::<usize>()?.min(arg.len());
        let end = start
            .saturating_add(
                len.map(str::parse::<usize>)
                    .transpose()?
                    .unwrap_or(arg.len()),
            )
            .min(arg.len());
        return Ok(Cow::Borrowed(&arg[start..end]));
    }
    let regex =
        |pattern: &str| -> Result<Regex> { Ok(RegexBuilder::new(pattern).unicode(false).build()?) };
    if op.starts_with(['#', '%']) {
        ensure!(!op.starts_with("%jq:"), "jq expressions are not supported");
        let prefix = op.starts_with('#');
        let greedy = op.starts_with("##") || op.starts_with("%%");
        let pattern = &op[1 + usize::from(greedy)..];
        let re = if prefix {
            RegexBuilder::new(&format!(r"\A(?:{pattern})"))
                .unicode(false)
                .swap_greed(!greedy)
                .build()?
        } else {
            // A greedy prefix leaves the shortest matching suffix.
            let quantifier = if greedy { "*?" } else { "*" };
            regex(&format!(r"(?s)\A(.{quantifier})(?:{pattern})\z"))?
        };
        return Ok(if let Some(found) = re.captures(arg) {
            if prefix {
                Cow::Borrowed(&arg[found.get(0).unwrap().end()..])
            } else {
                Cow::Borrowed(&arg[..found.get(1).unwrap().end()])
            }
        } else {
            Cow::Borrowed(arg)
        });
    }
    if let Some(replacement) = op.strip_prefix('/') {
        let (mode, rest) = match replacement.as_bytes().first() {
            Some(b @ (b'/' | b'#' | b'%')) => (*b, &replacement[1..]),
            _ => (0, replacement),
        };
        let Some((pattern, text)) = rest.split_once('/') else {
            bail!("invalid --plus substitution {{{op}}}")
        };
        let re = match mode {
            b'#' => regex(&format!(r"\A(?:{pattern})"))?,
            b'%' => regex(&format!(r"(?:{pattern})\z"))?,
            _ => regex(pattern)?,
        };
        return Ok(re.replacen(
            arg,
            if mode == b'/' { 0 } else { 1 },
            regex::bytes::NoExpand(text.as_bytes()),
        ));
    }
    if op.starts_with(['^', ',']) {
        let all = op.starts_with("^^") || op.starts_with(",,");
        let pattern = &op[1 + usize::from(all)..];
        let re = if all {
            regex(pattern)?
        } else {
            regex(&format!(r"\A(?:{pattern})"))?
        };
        return Ok(re.replace_all(arg, |caps: &regex::bytes::Captures<'_>| {
            if op.starts_with('^') {
                caps[0].to_ascii_uppercase()
            } else {
                caps[0].to_ascii_lowercase()
            }
        }));
    }
    bail!("unsupported --plus replacement {{{op}}}")
}

fn scientific(value: f64, kind: char, precision: usize, alternate: bool) -> String {
    let general = matches!(kind, 'g' | 'G');
    let p = if general {
        precision.saturating_sub(1)
    } else {
        precision
    };
    let form = format!("{value:.p$e}");
    let Some((mantissa, exponent)) = form.split_once('e') else {
        return form;
    };
    let exp = exponent.parse::<i32>().unwrap_or_default();
    let decimal = general && (-4..=p as i32).contains(&exp);
    let mut text = if decimal {
        format!("{value:.prec$}", prec = (p as i32 - exp) as usize)
    } else {
        mantissa.to_string()
    };
    if alternate && !text.contains('.') {
        text.push('.');
    }
    if general && !alternate && text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if !decimal {
        text.push(if kind.is_ascii_uppercase() { 'E' } else { 'e' });
        text.push_str(&format!("{exp:+03}"));
    }
    text
}

fn format_field(value: &[u8], spec: &str) -> Result<Vec<u8>> {
    let Some(kind) = spec.chars().last() else {
        bail!("empty replacement format")
    };
    let raw = &spec[..spec.len() - kind.len_utf8()];
    let body = raw.trim_start_matches(['-', '0', '+', ' ', '#']);
    let flags = &raw[..raw.len() - body.len()];
    let (width, precision) = body
        .split_once('.')
        .map_or((body, None), |(w, p)| (w, Some(p)));
    let width = if width.is_empty() {
        0
    } else {
        width.parse::<usize>()?
    };
    let precision = precision.map(str::parse::<usize>).transpose()?;
    // Rust's formatting engine bounds dynamic precision at u16::MAX. A
    // decimal %g rendering can require up to four additional places.
    ensure!(
        width <= 131072 && precision.unwrap_or(0) <= usize::from(u16::MAX) - 4,
        "replacement format too large"
    );

    let is_integer = matches!(kind, 'd' | 'i' | 'u' | 'o' | 'x' | 'X' | 'b');
    let mut prefix_len = 0;
    let mut rendered = if kind == 's' {
        value[..precision.unwrap_or(value.len()).min(value.len())].to_vec()
    } else if kind == 'c' {
        vec![
            std::str::from_utf8(value)
                .unwrap_or("")
                .trim()
                .parse::<u8>()
                .unwrap_or_default(),
        ]
    } else {
        let number = std::str::from_utf8(value).unwrap_or("").trim();
        let integer = number
            .parse::<i64>()
            .unwrap_or_else(|_| number.parse::<f64>().unwrap_or_default() as i64);
        let float = || number.parse::<f64>().unwrap_or_default();
        let p = precision.unwrap_or(6);
        let formatted = match kind {
            'd' | 'i' => integer.to_string(),
            'u' => (integer as u64).to_string(),
            'o' => format!("{integer:o}"),
            'x' => format!("{integer:x}"),
            'X' => format!("{integer:X}"),
            'b' => format!("{integer:b}"),
            'f' | 'F' => format!("{:.p$}", float()),
            'e' | 'E' | 'g' | 'G' => scientific(float(), kind, p, flags.contains('#')),
            _ => bail!("unsupported replacement format %{spec}"),
        };
        let mut bytes = formatted.into_bytes();
        if is_integer && let Some(precision) = precision {
            let offset = usize::from(bytes.starts_with(b"-"));
            let count = precision.saturating_sub(bytes.len() - offset);
            bytes.splice(offset..offset, std::iter::repeat_n(b'0', count));
        }
        if flags.contains('#') && integer != 0 {
            let prefix = match kind {
                'x' => "0x",
                'X' => "0X",
                'o' => "0",
                'b' => "0b",
                _ => "",
            };
            prefix_len = prefix.len();
            bytes.splice(0..0, prefix.bytes());
        }
        if !bytes.starts_with(b"-") && (flags.contains('+') || flags.contains(' ')) {
            bytes.insert(0, if flags.contains('+') { b'+' } else { b' ' });
        }
        prefix_len += usize::from(bytes.first().is_some_and(|b| b"-+ ".contains(b)));
        bytes
    };
    let pad = width.saturating_sub(rendered.len());
    if pad > 0 {
        if flags.contains('-') {
            rendered.resize(width, b' ');
        } else {
            let zero = flags.contains('0') && !(is_integer && precision.is_some());
            let start = if zero { prefix_len } else { 0 };
            rendered.splice(
                start..start,
                std::iter::repeat_n(if zero { b'0' } else { b' ' }, pad),
            );
        }
    }
    Ok(rendered)
}

fn powershell(shell: &OsStr) -> bool {
    Path::new(shell)
        .file_stem()
        .is_some_and(|s| s.eq_ignore_ascii_case("powershell") || s.eq_ignore_ascii_case("pwsh"))
}

pub(crate) fn quote(value: &[u8], shell: &OsStr) -> Result<Vec<u8>> {
    if powershell(shell) {
        let mut text = String::from("'");
        for c in std::str::from_utf8(value)?.chars() {
            // PowerShell recognizes curly single quotes as string delimiters.
            if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
                text.push(c);
            }
            text.push(c);
        }
        text.push('\'');
        return Ok(text.into_bytes());
    }
    let shell = Path::new(shell)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("");
    if shell.eq_ignore_ascii_case("cmd") {
        if !value.is_empty()
            && value
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+/:\\".contains(b))
        {
            return Ok(value.to_vec());
        }
        ensure!(
            !value.iter().any(|b| b"%!\r\n\"".contains(b)),
            "cmd cannot quote this argument safely, use --exec"
        );
        let mut out = vec![b'"'];
        out.extend_from_slice(value);
        out.extend(value.iter().rev().take_while(|b| **b == b'\\'));
        out.push(b'"');
        return Ok(out);
    }
    if shell == "rc" {
        let mut out = vec![b'\''];
        for &b in value {
            out.push(b);
            if b == b'\'' {
                out.push(b);
            }
        }
        out.push(b'\'');
        return Ok(out);
    }
    if value.is_empty() {
        return Ok(b"''".to_vec());
    }
    if value
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.+/".contains(b))
    {
        return Ok(value.to_vec());
    }
    let mut out = Vec::with_capacity(value.len() + 2);
    if matches!(shell, "csh" | "tcsh") {
        for &b in value {
            if b == b'\n' {
                out.extend_from_slice(b"\"\\\n\"");
            } else {
                if b.is_ascii_control()
                    || !b.is_ascii()
                    || b"\\#?`(){ }[]^*<=>~|;\"!$&'".contains(&b)
                {
                    out.push(b'\\');
                }
                out.push(b);
            }
        }
        return Ok(out);
    }
    // As in GNU's dry-run output: runs of single quotes go inside double
    // quotes, all remaining bytes are enclosed in single quotes.
    let mut rest = value;
    while let Some(&b) = rest.first() {
        let apostrophe = b == b'\'';
        let delimiter = if apostrophe { b'"' } else { b'\'' };
        let len = rest
            .iter()
            .take_while(|v| (**v == b'\'') == apostrophe)
            .count();
        out.push(delimiter);
        out.extend_from_slice(&rest[..len]);
        out.push(delimiter);
        rest = &rest[len..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Payload;
    use std::sync::Arc;

    fn job(args: &[&str]) -> Job {
        Job {
            seq: 7,
            args: args.iter().map(|s| s.as_bytes().to_vec()).collect(),
            headers: Arc::default(),
            payload: None,
        }
    }

    fn command(words: &[&str]) -> TemplateOptions {
        TemplateOptions {
            command: words.iter().map(OsString::from).collect(),
            ..Default::default()
        }
    }

    fn line(opts: &TemplateOptions, job: &Job) -> String {
        render(opts, job, 2, &Pools::new()).unwrap()[0]
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn shell_quoting_and_implicit_inputs() {
        let j = job(&["A B", "a''b", "{}", "", "x;y", "'"]);
        assert_eq!(
            line(&command(&["echo"]), &j),
            r#"echo 'A B' 'a'"''"'b' '{}' '' 'x;y' "'""#
        );
        assert_eq!(line(&command(&["echo {}"]), &job(&["a b"])), "echo 'a b'");
        assert_eq!(line(&command(&[]), &job(&["echo a b"])), "echo a b");
        assert_eq!(
            line(&command(&["{}", "{2}"]), &job(&["a b", "x y"])),
            "a b x y x y"
        );
        assert_eq!(
            line(&command(&["VAR={} echo"]), &job(&["$foo"])),
            "VAR='$foo' echo"
        );
    }

    #[test]
    fn pipe_has_no_implicit_argument() {
        let mut j = job(&[]);
        j.payload = Some(Payload::Bytes(bytes::Bytes::from_static(b"input")));
        assert_eq!(line(&command(&["cat"]), &j), "cat");
        assert_eq!(line(&command(&["echo {} {#} {%}"]), &j), "echo '' 7 2");
    }

    #[test]
    fn path_and_header_replacements_preserve_bytes() {
        let mut j = job(&["/a/b c.txt", "dir.with.dot/.config", "foo//bar/"]);
        Arc::make_mut(&mut j.headers).insert("file".to_string(), 1);
        assert_eq!(
            line(
                &command(&["echo", "{file/.}", "{2.}", "{-1//}", "{1/}", "x{8}y"]),
                &j
            ),
            "echo 'b c' dir.with.dot/ foo 'b c.txt' xy"
        );
        assert_eq!(
            expand(
                &command(&[]),
                &j,
                1,
                &Pools::new(),
                OsStr::new("out/{file/}")
            )
            .unwrap(),
            "out/b c.txt"
        );
        assert_eq!(dirname(b"/"), b"/");
        assert_eq!(dirname(b"/a"), b"/");
        assert_eq!(dirname(b"no-parent"), b".");
        assert_eq!(basename(b"foo/"), b"");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_does_not_use_lossy_conversion() {
        let mut j = job(&[]);
        j.args.push(vec![b'a', 255, b'.', b'b']);
        let result = render(&command(&["echo", "{.}"]), &j, 1, &Pools::new()).unwrap();
        assert_eq!(raw(&result[0]), b"echo 'a\xff'");
    }

    #[test]
    fn contextual_batching_and_exec_keep_argv_boundaries() {
        let mut opts = command(&["echo", "x{}y", "{#}", "a{}b{}"]);
        let j = job(&["a", "b"]);
        assert_eq!(line(&opts, &j), "echo xa by 7 aa bba b");
        opts.max_replace_args = Some(2);
        assert_eq!(line(&opts, &j), "echo xay xby 7 aaba abbb");
        let mut opts = command(&["echo", "prefix={}", "foo bar", "{}"]);
        opts.exec = true;
        let j = job(&["a b", "$(touch /tmp/no)"]);
        assert_eq!(
            render(&opts, &j, 1, &Pools::new()).unwrap(),
            [
                "echo",
                "prefix=a b",
                "$(touch /tmp/no)",
                "foo bar",
                "a b",
                "$(touch /tmp/no)"
            ]
        );
        opts.exec = false;
        opts.quote = true;
        assert_eq!(
            line(&opts, &j),
            "echo 'prefix=a b' '$(touch /tmp/no)' 'foo bar' 'a b' '$(touch /tmp/no)'"
        );
    }

    #[test]
    fn custom_replacements_and_pool_scope() {
        let mut opts = command(&["echo", "{#}", "QQ", "{}", "@", "{%}", "PP"]);
        opts.replace = Some("@".into());
        opts.seqreplace = Some("QQ".into());
        opts.slotreplace = Some("PP".into());
        assert_eq!(line(&opts, &job(&["a"])), "echo {#} 7 {} a {%} 2");
        let opts = command(&["echo", "{@gpu}", "{}"]);
        let mut j = job(&["a"]);
        assert_eq!(line(&opts, &j), "echo {@gpu} a");
        let pools = Pools::from([("gpu".into(), "card 0".into())]);
        assert_eq!(render(&opts, &j, 1, &pools).unwrap()[0], "echo 'card 0' a");
        Arc::make_mut(&mut j.headers).insert("@gpu".into(), 1);
        assert!(render(&opts, &j, 1, &pools).is_err());
    }

    #[test]
    fn plus_operators_and_formats() {
        let mut opts = command(&[
            "echo", "{#:%04d}", "{%:%02d}", "{slot-1}", "{seq+2}", "{0#}", "{##}", "{/..}",
            "{+..}", "{:1:2}",
        ]);
        opts.plus = true;
        opts.total_jobs = Some(100);
        assert_eq!(
            line(&opts, &job(&["abcd.tar.gz"])),
            "echo 0007 02 1 9 007 100 abcd tar.gz bc"
        );
        opts.command = vec![
            "echo {/%zip/tgz} {/#zip/tgz} {//zip/z} {#zip} {%%zip} {^.} {^^.} {,.} {,,.}".into(),
        ];
        assert_eq!(
            line(&opts, &job(&["zipAzip"])),
            "echo zipAtgz tgzAzip zAz Azip zipA ZipAzip ZIPAZIP zipAzip zipazip"
        );
    }

    #[test]
    fn plus_preserves_literal_replacement_bytes_and_checks_overflow() {
        assert_eq!(dynamic("/(a)/$1", b"abc").unwrap().as_ref(), b"$1bc");
        assert_eq!(dynamic("//a/$$", b"a\xffa").unwrap().as_ref(), b"$$\xff$$");
        assert!(counter(2, &format!("*{}", i128::MAX)).is_err());
        assert!(counter(1, &format!("+{}", i128::MAX)).is_err());
        let mut opts = command(&["echo", "{slot/}", "{sequence}"]);
        opts.plus = true;
        validate(&opts).unwrap();
    }

    #[test]
    fn numeric_formats_and_bounds() {
        assert_eq!(format_field(b"-2", "10.4d").unwrap(), b"     -0002");
        assert_eq!(format_field(b"123", "#06x").unwrap(), b"0x007b");
        assert_eq!(format_field(b"3.145627", "g").unwrap(), b"3.14563");
        assert_eq!(format_field(b"12345678", "G").unwrap(), b"1.23457E+07");
        assert_eq!(format_field(b"3.14", ".1e").unwrap(), b"3.1e+00");
        assert!(validate(&command(&["echo", "{:%.70000f}"])).is_err());
        assert!(validate(&command(&["echo", "{1.1}"])).is_err());
    }

    #[test]
    fn match_groups_can_be_reused_and_formatted() {
        let mut opts = command(&["echo", "{1.1}", "{2.1}", "{1.2:%03d}", "{2.2:%03d}"]);
        opts.matches = compile_matches(&["+2".into(), r"([a-z]+)-(\d+)".into()]).unwrap();
        assert_eq!(
            line(&opts, &job(&["abc-7", "def-12"])),
            "echo abc def 007 012"
        );
        opts.matches = compile_matches(&[r"([a-z]+)-(\d+)".into(), "+1".into()]).unwrap();
        assert_eq!(line(&opts, &job(&["a-2", "b-3"])), "echo a b 002 003");
        assert!(compile_matches(&["+2".into()]).is_err());
        assert!(compile_matches(&["[".into()]).is_err());
    }

    #[test]
    fn braced_aliases_take_positions() {
        let mut opts = command(&["echo", "{file}", "{1file}", "{2file}", "{}"]);
        opts.replace = Some("{file}".into());
        assert_eq!(line(&opts, &job(&["a", "b"])), "echo a b a b {}");
    }

    #[test]
    fn plus_filters_combinations() {
        let mut opts = command(&["echo", "{uniq}"]);
        assert!(!skip(&opts, &job(&["a", "a"])));
        opts.plus = true;
        assert!(skip(&opts, &job(&["a", "b", "a"])));
        assert!(!skip(&opts, &job(&["b", "a"])));
        opts.command = vec!["echo {1choose_k}".into()];
        assert!(skip(&opts, &job(&["b", "a"])));
        assert!(!skip(&opts, &job(&["a", "b"])));
    }

    #[test]
    fn windows_command_line_dialects() {
        let mut opts = command(&["Write-Output", "{}"]);
        opts.shell = "pwsh.exe".into();
        opts.quote = true;
        assert_eq!(line(&opts, &job(&["a’b"])), "& 'Write-Output' 'a’’b'");
        assert_eq!(quote(b"a'b", OsStr::new("pwsh.exe")).unwrap(), b"'a''b'");
        assert_eq!(quote(b"a&b", OsStr::new("cmd.exe")).unwrap(), b"\"a&b\"");
        assert!(quote(b"%VAR%", OsStr::new("cmd.exe")).is_err());
    }

    #[test]
    fn validate_unsafe_or_empty_templates_before_input() {
        assert!(validate(&command(&["echo", "{= s/x/y/ =}"])).is_err());
        assert!(validate(&command(&["echo", "{=1", "s/x/y/", "=}"])).is_err());
        assert!(
            validate(&TemplateOptions {
                exec: true,
                ..Default::default()
            })
            .is_err()
        );
    }
}
