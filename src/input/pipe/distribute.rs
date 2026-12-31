//! Route complete records to a fixed number of persistent workers. The
//! scheduler creates those workers from the first N jobs, then uses the job
//! sequence as a one-based destination for each subsequent payload.
use super::{
    Boundary, IN_MEMORY, InputOptions, Jobs, Payload, READ_SIZE, Records, group::ColumnSplit,
};
use anyhow::{Result, ensure};
use bytes::{Bytes, BytesMut};
use std::{
    hash::{BuildHasher, RandomState},
    io::{BufRead, Read},
    time::Duration,
};

pub(in crate::input) fn validate_distribution(opts: &InputOptions) -> Result<()> {
    if opts.milestone.is_some() {
        ensure!(
            !opts.pipe && !opts.pipepart,
            "--milestone requires argument input"
        );
    }
    // GNU checks the duration in all modes. Only the regular --pipe
    // splitter uses it. Broadcast and fixed workers keep the same streams.
    if opts
        .block_timeout
        .is_some_and(|t| t < Duration::from_secs(1))
    {
        return Err(crate::compat::Diagnostic("--block-timeout must be at least 1".into()).into());
    }
    let Some(key) = opts.bin.as_deref().or(opts.shard.as_deref()) else {
        return Ok(());
    };
    ensure!(
        opts.bin.is_none() || opts.shard.is_none(),
        "--bin and --shard are mutually exclusive"
    );
    ensure!(
        opts.pipe && !opts.pipepart && opts.jobs > 0,
        "--bin and --shard require --pipe and a fixed number of jobs"
    );
    ensure!(
        opts.group_by.is_none(),
        "--group-by is incompatible with --bin or --shard"
    );
    let named = key
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
    ensure!(
        named || key.parse::<usize>().is_ok_and(|n| n > 0),
        "--bin and --shard accept only a positive column number or name. Perl expressions are unsupported"
    );
    ColumnSplit::new(opts)?;
    Ok(())
}

// Perl's numeric conversion accepts leading whitespace, an optional sign,
// and a numeric prefix. Non-numeric and empty fields use zero. Compute modulo
// before narrowing so even values larger than machine integers are safe.
fn bin(key: &[u8], workers: usize) -> usize {
    let key = key.trim_ascii_start();
    let negative = key.first() == Some(&b'-');
    let digits = if matches!(key.first(), Some(b'-' | b'+')) {
        &key[1..]
    } else {
        key
    };
    let n = bin_remainder(digits, workers);
    if n == 0 {
        workers
    } else if negative {
        workers - n
    } else {
        n
    }
}

fn bin_remainder(digits: &[u8], workers: usize) -> usize {
    let mut value = 0u128;
    for &b in digits {
        if b.is_ascii_digit() {
            value = (value * 10 + u128::from(b - b'0')) % workers as u128;
            continue;
        }
        // A decimal point alone doesn't change the integer part. Exponents
        // do, so parse that prefix only on this less common path.
        if matches!(b, b'.' | b'e' | b'E') {
            static SCIENTIFIC: std::sync::LazyLock<regex::bytes::Regex> =
                std::sync::LazyLock::new(|| {
                    regex::bytes::Regex::new(r"\A(?:[0-9]+\.?[0-9]*|\.[0-9]+)[eE][+-]?[0-9]+")
                        .unwrap()
                });
            if let Some(m) = SCIENTIFIC.find(digits)
                && let Ok(number) = std::str::from_utf8(m.as_bytes()).unwrap().parse::<f64>()
                && number.is_finite()
            {
                return (number % workers as f64) as usize;
            }
        }
        break;
    }
    value as usize
}

fn send(jobs: &Jobs, worker: usize, buf: &mut Vec<u8>) -> bool {
    buf.is_empty()
        || jobs.send_to(
            worker,
            vec![],
            Some(Payload::Bytes(Bytes::from(std::mem::take(buf)))),
        )
}

pub(super) fn route(
    mut src: impl BufRead,
    opts: &InputOptions,
    column: &str,
    jobs: &mut Jobs,
    args: Vec<super::super::Row>,
) -> Result<()> {
    let split = ColumnSplit::new(opts)?;
    let mut header = Vec::new();
    if column.parse::<usize>().is_err() {
        // In contrast to --group-by, the column-name header is consumed,
        // not sent to each worker. Numbered columns use every input row.
        src.by_ref()
            .take((IN_MEMORY + 1) as u64)
            .read_until(b'\n', &mut header)?;
        ensure!(
            header.len() <= IN_MEMORY,
            "Routing header exceeds {IN_MEMORY} bytes"
        );
    }
    let index = split.index(column, &header)?;
    let mut args = args.into_iter();
    for _ in 0..opts.jobs {
        if !jobs.send(
            args.next().unwrap_or_default(),
            Some(Payload::Bytes(Bytes::new())),
        ) {
            return Ok(());
        }
    }
    let newline = Boundary::Literal {
        marker: vec![b'\n'],
        end_len: 1,
    };
    let mut rows = Records {
        input: src,
        boundary: if opts.csv { &Boundary::Csv } else { &newline },
        buf: BytesMut::new(),
        eof: false,
    };
    let hash = RandomState::new();
    // Cap the sum of the per-worker staging buffers. Large rows move
    // directly to the bounded worker queue without an extra payload copy.
    let limit = (IN_MEMORY / opts.jobs).clamp(1, READ_SIZE);
    let mut pending = vec![Vec::new(); opts.jobs];
    // The GNU routing helper receives stdin directly. Separator options
    // for ordinary --pipe blocks do not strip or split these lines.
    let records = InputOptions {
        tmpdir: opts.tmpdir.clone(),
        ..Default::default()
    };
    while let Some(mut row) = rows.next(&records)? {
        let key = split.key(&mut row, index)?;
        let worker = if opts.bin.is_some() {
            bin(&key, opts.jobs)
        } else {
            (hash.hash_one(&key) % opts.jobs as u64) as usize + 1
        };
        let buf = &mut pending[worker - 1];
        if row.len >= limit {
            if !send(jobs, worker, buf) || !jobs.send_to(worker, vec![], Some(row.data)) {
                return Ok(());
            }
        } else {
            row.append(buf)?;
            if buf.len() >= limit && !send(jobs, worker, buf) {
                return Ok(());
            }
        }
    }
    for (i, buf) in pending.iter_mut().enumerate() {
        if !send(jobs, i + 1, buf) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modulo_is_one_based_including_negative_and_oversized_values() {
        for (key, expected) in [
            ("1", 1),
            ("2", 2),
            ("3", 3),
            ("0", 3),
            ("4", 1),
            ("-1", 2),
            ("  +2.7", 2),
            ("1.5e1", 3),
            ("-1e-1", 3),
            ("2.5E+1x", 1),
            (".45e1", 1),
            ("1e+", 1),
            ("xyz", 3),
            ("18446744073709551616", 1),
        ] {
            assert_eq!(bin(key.as_bytes(), 3), expected);
        }
    }
}
