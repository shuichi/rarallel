//! GNU's command-size calculation is additive by input record. Compile the
//! replacement layout once and avoid re-rendering an ever-growing -m batch.
use super::{Context, Field, Job, Pools, TemplateOptions, Token, format_field, quote};
use crate::model::InputOptions;
use anyhow::Result;

pub(crate) struct Layout<'a> {
    opts: &'a TemplateOptions,
    pools: &'a Pools,
    fields: Vec<Field<'a>>,
    initial: usize,
    extra: usize,
    scale: usize,
    quote_values: bool,
    posix_quotes: bool,
    simple: bool,
}

impl<'a> Layout<'a> {
    pub(crate) fn new(
        opts: &'a TemplateOptions,
        job: &'a Job,
        input: &'a InputOptions,
        words: &'a [Vec<u8>],
    ) -> Result<Self> {
        let pools = &input.sizing_pools;
        let ctx = Context {
            opts,
            job,
            slot: 1,
            pools,
        };
        let mut literal = words.len().saturating_sub(1);
        let mut context_literal = 0;
        let mut context_words = 0;
        let mut fields = vec![];
        let mut in_program = words.is_empty();
        for (i, word) in words.iter().enumerate() {
            let tokens = ctx.parse(word)?;
            if i == 0 {
                in_program = tokens
                    .iter()
                    .find_map(|t| match t {
                        Token::Text(s) if s.iter().any(|b| b" \t\n=".contains(b)) => Some(false),
                        Token::Field(_) => Some(true),
                        _ => None,
                    })
                    .unwrap_or(false);
            }
            // Direct execution repeats an entire argv element. For a shell
            // command, NUL marks fields within whitespace-delimited words.
            let direct = super::argv_context(opts);
            let start = literal;
            let mut repeated = false;
            let mut shape = vec![];
            for token in tokens {
                match token {
                    Token::Text(s) => {
                        literal += measured_len(s, opts);
                        if !direct {
                            shape.extend_from_slice(s);
                        }
                    }
                    Token::Field(field) => {
                        repeated |= field.repeated();
                        fields.push(field);
                        if !direct {
                            shape.push(0);
                        }
                    }
                }
            }
            if direct {
                if repeated {
                    context_words += 1;
                    context_literal += literal - start;
                }
                continue;
            }
            for group in shape.split(u8::is_ascii_whitespace) {
                if group.contains(&0) {
                    context_words += 1;
                    context_literal += group.iter().filter(|&&b| b != 0).count();
                }
            }
        }
        if fields.is_empty() && (words.is_empty() || !input.sizing_pipe) {
            literal += usize::from(!words.is_empty());
            fields.push(Field::input());
            context_words = 1;
        }
        let context = opts.context || opts.max_replace_args.is_some();
        let groups = if context { context_words } else { fields.len() };
        let pointer_bytes = if cfg!(target_os = "macos") {
            8 * groups
        } else {
            0
        };
        let simple = fields.iter().all(|f| {
            f.format.is_none()
                && f.capture.is_none()
                && matches!(f.op, "" | "." | "/" | "//" | "/." | "#" | "%")
        });
        let mut scale: usize = if opts.quote { 3 } else { 1 };
        if input.sizing_shell_quote > 0 {
            let count = u32::try_from(input.sizing_shell_quote).unwrap_or(u32::MAX);
            scale = scale
                .saturating_mul(5)
                .saturating_mul(3usize.saturating_pow(count));
        }
        let shell = std::path::Path::new(&opts.shell)
            .file_stem()
            .and_then(|s| s.to_str());
        Ok(Self {
            opts,
            pools,
            fields,
            initial: literal + pointer_bytes,
            extra: groups + pointer_bytes + if context { context_literal } else { 0 },
            scale,
            quote_values: !opts.exec && !opts.quote && !in_program,
            posix_quotes: matches!(shell, Some("sh" | "bash" | "dash" | "ksh" | "zsh")),
            simple,
        })
    }

    /// A cheap upper bound for the common single-record path. Any case
    /// near the limit goes through the precise replacement calculation.
    pub(crate) fn fits(&self, row: &[Vec<u8>], limit: isize) -> bool {
        if !self.simple {
            return false;
        }
        let mut size = self.initial + self.extra * row.len().saturating_sub(1);
        let bound = row.iter().map(|s| 24 + 4 * s.len()).sum::<usize>();
        size = size.saturating_add(bound.saturating_mul(self.fields.len()));
        size.saturating_mul(self.scale) < limit.max(0) as usize
    }

    pub(crate) fn append(&self, previous: Option<usize>, job: &Job) -> Result<usize> {
        let row = &job.args;
        let mut len = previous.map_or(self.initial, |n| n / self.scale + self.extra);
        len += self.extra * row.len().saturating_sub(1);
        let ctx = Context {
            opts: self.opts,
            job,
            slot: self.opts.jobs.max(1),
            pools: self.pools,
        };
        for field in &self.fields {
            // A positional replacement selects within this record. Even
            // single-use fields such as {#} contribute once per input row.
            let values = if let Some(p) = field.position {
                let idx = if p > 0 {
                    p as usize - 1
                } else {
                    row.len().wrapping_sub(p.unsigned_abs())
                };
                row.get(idx..=idx).unwrap_or_default()
            } else if field.repeated() {
                row
            } else {
                &row[..row.len().min(1)]
            };
            for value in values {
                let mut arg = value.as_slice();
                if let Some((source, group)) = field.capture {
                    arg = self.opts.matches[source]
                        .capture(arg, group)?
                        .unwrap_or_default();
                }
                let value = ctx.value(field.op, arg)?;
                let formatted;
                let bytes = if let Some(spec) = field.format {
                    formatted = format_field(&value, spec)?;
                    &formatted[..]
                } else {
                    &value
                };
                let quoted =
                    self.quote_values && !matches!(field.op, "host" | "sshlogin" | "hgrp" | "agrp");
                len += if quoted && self.posix_quotes {
                    posix_quoted_len(bytes)
                } else if quoted {
                    measured_len(&quote(bytes, &self.opts.shell)?, self.opts)
                } else {
                    measured_len(bytes, self.opts)
                };
            }
        }
        Ok(len.saturating_mul(self.scale))
    }
}

fn measured_len(bytes: &[u8], _opts: &TemplateOptions) -> usize {
    #[cfg(unix)]
    {
        bytes.len()
    }
    #[cfg(windows)]
    {
        windows_len(bytes, _opts.exec)
    }
}

// Win32 budgets UTF-16 code units. In direct argv mode the standard
// launcher also quotes whitespace and escapes quotes and trailing slashes.
#[cfg(any(windows, test))]
fn windows_len(bytes: &[u8], exec: bool) -> usize {
    let mut n = String::from_utf8_lossy(bytes).encode_utf16().count();
    if !exec {
        return n;
    }
    let mut slashes = 0;
    for &b in bytes {
        if b == b'"' {
            n += 1 + slashes;
        }
        slashes = if b == b'\\' { slashes + 1 } else { 0 };
    }
    if bytes.is_empty() || bytes.iter().any(|&b| matches!(b, b' ' | b'\t')) {
        n += 2 + slashes;
    }
    n
}

#[test]
fn exec_context_budget_repeats_literal_spaces_with_the_word() {
    let opts = TemplateOptions {
        exec: true,
        max_replace_args: Some(2),
        ..Default::default()
    };
    let input = InputOptions::default();
    let words = [
        b"echo".to_vec(),
        b"name with space={}".to_vec(),
        b"{} {}".to_vec(),
    ];
    let mut job = Job {
        seq: 1,
        args: vec![b"a".to_vec()],
        headers: Default::default(),
        payload: None,
    };
    let first = {
        let layout = Layout::new(&opts, &job, &input, &words).unwrap();
        layout.append(None, &job).unwrap()
    };
    job.args[0] = b"bb".to_vec();
    let layout = Layout::new(&opts, &job, &input, &words).unwrap();
    let extra = [b"name with space=bb" as &[u8], b"bb bb"]
        .into_iter()
        .map(|w| measured_len(w, &opts) + 1 + if cfg!(target_os = "macos") { 8 } else { 0 })
        .sum::<usize>();
    assert_eq!(layout.append(Some(first), &job).unwrap(), first + extra);
}

#[test]
fn windows_command_length_counts_surrogates_and_escaped_arguments() {
    assert_eq!(windows_len("猫🦀".as_bytes(), true), 3);
    assert_eq!(windows_len(b"", true), 2);
    assert_eq!(windows_len(b"a b\\", true), 7);
    assert_eq!(windows_len(br#"a\"b"#, true), 6);
    assert_eq!(windows_len(b"\"a b\"", false), 5);
}

// Avoid allocating another copy of each argument just to measure it. As
// in super::quote, an apostrophe run starts a new pair of delimiters and
// so does the non-apostrophe run following it.
fn posix_quoted_len(value: &[u8]) -> usize {
    if !value.is_empty()
        && value
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.+/".contains(b))
    {
        return value.len();
    }
    let changes = value
        .windows(2)
        .filter(|pair| (pair[0] == b'\'') != (pair[1] == b'\''))
        .count();
    value.len() + 2 * (1 + changes)
}

#[test]
fn posix_size_matches_shell_quoting_for_all_bytes_and_apostrophe_runs() {
    let values = [
        b"",
        b"abc123-.+/_" as &[u8],
        b"one two",
        b"a'b''c'''",
        b"''a'",
    ];
    for value in values {
        assert_eq!(
            posix_quoted_len(value),
            quote(value, "/bin/sh".as_ref()).unwrap().len()
        );
    }
    for b in 1..=255 {
        let value = [b, b'\'', b];
        assert_eq!(
            posix_quoted_len(&value),
            quote(&value, "/bin/bash".as_ref()).unwrap().len()
        );
    }
}
