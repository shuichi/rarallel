//! Build one logical record per consecutive run of equal column values.
//! The original bytes (including line endings and CSV quoting) go to workers.
use super::{Block, IN_MEMORY, InputOptions, Payload, Record, Records, payload, spool};
use crate::{field_regex::FieldRegex, input::visit_fields};
use anyhow::{Context, Result, ensure};
use std::io::{BufRead, BufReader, Read, Seek};
use tempfile::SpooledTempFile;

pub(in crate::input) fn validate_group_by(opts: &InputOptions) -> Result<()> {
    let Some(key) = opts.group_by.as_deref() else {
        return Ok(());
    };
    if key.bytes().all(|c| c.is_ascii_digit()) {
        ensure!(
            key.parse::<usize>().is_ok_and(|n| n > 0),
            "--group-by requires a positive column number"
        );
    } else {
        ensure!(
            key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && !key.as_bytes()[0].is_ascii_digit(),
            "--group-by accepts only a column number or name. Perl expressions are unsupported"
        );
        ensure!(
            opts.header.as_deref() != Some("0"),
            "Named --group-by requires a header"
        );
    }
    ensure!(
        !opts.regexp
            && !opts.remove_rec_sep
            && opts.recstart.is_empty()
            && (opts.recend.is_empty() || opts.recend == b"\n"),
        "--group-by requires newline-separated records"
    );
    ColumnSplit::new(opts)?;
    Ok(())
}

pub(super) enum ColumnSplit {
    Literal(u8),
    Regex(FieldRegex),
    Csv(u8),
}

impl ColumnSplit {
    pub(super) fn new(opts: &InputOptions) -> Result<Self> {
        let sep = opts.colsep.as_deref().unwrap_or(
            if opts.csv || opts.bin.is_some() || opts.shard.is_some() {
                ","
            } else {
                "\t"
            },
        );
        if opts.csv {
            let delim = match sep {
                "\\t" => b'\t',
                s if s.len() == 1 => s.as_bytes()[0],
                _ => anyhow::bail!("--csv requires a single-byte --colsep"),
            };
            return Ok(Self::Csv(delim));
        }
        if sep == "\\t" {
            return Ok(Self::Literal(b'\t'));
        }
        if sep.len() == 1 && regex::escape(sep) == sep {
            return Ok(Self::Literal(sep.as_bytes()[0]));
        }
        Ok(Self::Regex(
            FieldRegex::new(sep, false).context("Invalid --colsep")?,
        ))
    }

    fn csv_record(input: &[u8], delim: u8) -> Result<csv::ByteRecord> {
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(false)
            .delimiter(delim)
            .from_reader(input);
        let mut record = csv::ByteRecord::new();
        reader.read_byte_record(&mut record)?;
        Ok(record)
    }

    pub(super) fn index(&self, column: &str, header: &[u8]) -> Result<usize> {
        if let Ok(n) = column.parse::<usize>() {
            return n.checked_sub(1).context("Column numbers start at 1");
        }
        let header = header.split(|&b| b == b'\n').next().unwrap_or_default();
        let is_name = |v: &[u8]| v.trim_ascii() == column.as_bytes();
        match self {
            Self::Literal(delim) => header.split(|c| c == delim).position(is_name),
            Self::Regex(re) => visit_fields(re, header, |i, v| is_name(v).then_some(i))?,
            Self::Csv(delim) => Self::csv_record(header, *delim)?.iter().position(is_name),
        }
        .with_context(|| format!("Column '{column}' not found in header"))
    }

    pub(super) fn key(&self, row: &mut Record, index: usize) -> Result<Vec<u8>> {
        let mut prefix = Vec::new();
        let data: &[u8] = match &mut row.data {
            Payload::Bytes(data) => data,
            Payload::Spool(file) => {
                if let Self::Literal(delim) = self {
                    let field = read_field(BufReader::new(&mut *file), *delim, index)?;
                    file.rewind()?;
                    return Ok(field);
                }
                // Regular expressions and CSV fields need the record prefix.
                file.by_ref()
                    .take(IN_MEMORY as u64)
                    .read_to_end(&mut prefix)?;
                file.rewind()?;
                &prefix
            }
            Payload::File { .. } => unreachable!(),
        };
        let partial = row.len > data.len();
        let data = data.strip_suffix(b"\n").unwrap_or(data);
        let data = data.strip_suffix(b"\r").unwrap_or(data);
        let field = match self {
            Self::Literal(delim) => data.split(|c| c == delim).nth(index),
            Self::Regex(re) => visit_fields(re, data, |i, v| (i == index).then_some(v))?,
            Self::Csv(delim) => {
                let record = Self::csv_record(data, *delim)?;
                // The decoder accepts a final, unfinished field at EOF. A
                // following column proves the requested field is complete.
                ensure!(
                    !partial || record.get(index + 1).is_some(),
                    "Cannot read the CSV grouping key within the first {IN_MEMORY} bytes"
                );
                return Ok(record.get(index).unwrap_or_default().to_vec());
            }
        };
        if partial {
            ensure!(
                field.is_some_and(|s| s.as_ptr_range().end != data.as_ptr_range().end),
                "Cannot read the grouping key within the first {IN_MEMORY} bytes"
            );
        }
        Ok(field.unwrap_or_default().to_vec())
    }
}

// Discard earlier columns without buffering them. A short key can follow
// arbitrarily large fields. Leave room for a separator or CRLF, and one
// extra byte to detect an overlong field even if the last bytes look like EOL.
fn read_field(mut input: impl BufRead, delim: u8, index: usize) -> Result<Vec<u8>> {
    for _ in 0..index {
        if input.skip_until(delim)? == 0 {
            return Ok(Vec::new());
        }
    }
    let mut field = Vec::new();
    input
        .take((IN_MEMORY + 3) as u64)
        .read_until(delim, &mut field)?;
    if delim != b'\n' && field.last() == Some(&delim) {
        field.pop();
    } else {
        if field.last() == Some(&b'\n') {
            field.pop();
        }
        if field.last() == Some(&b'\r') {
            field.pop();
        }
    }
    ensure!(
        field.len() <= IN_MEMORY,
        "Column key exceeds {IN_MEMORY} bytes"
    );
    Ok(field)
}

fn group(data: SpooledTempFile, len: usize) -> Result<Record> {
    Ok(Record {
        data: payload(data)?,
        len,
        complete: true,
        preamble: false,
    })
}

pub(super) fn collect<R: Read, F: FnMut(Payload) -> bool>(
    opts: &InputOptions,
    column: &str,
    reader: &mut Records<'_, R>,
    batch: &mut Block<'_, F>,
) -> Result<()> {
    let split = ColumnSplit::new(opts)?;
    let index = split.index(column, batch.header)?;
    let mut previous: Option<Vec<u8>> = None;
    let mut data = spool(IN_MEMORY, opts.tmpdir.as_deref());
    let mut len = 0usize;
    if opts.pipepart && opts.header.is_none() && !batch.header.is_empty() {
        use std::io::Write;
        // A file's implicit column names belong to its first group. Only
        // --header explicitly requests a copy in every --pipe-part job.
        data.write_all(batch.header)?;
        len = batch.header.len();
        batch.header = &[];
    }
    while let Some(mut row) = reader.next_with_timeout(opts, || batch.on_timeout())? {
        let key = split.key(&mut row, index)?;
        if previous.as_ref().is_some_and(|value| value != &key) {
            if !batch.push(group(data, len)?)? {
                return Ok(());
            }
            data = spool(IN_MEMORY, opts.tmpdir.as_deref());
            len = 0;
        }
        previous = Some(key);
        len = len.saturating_add(row.len);
        row.append(&mut data)?;
    }
    if len > 0 && batch.push(group(data, len)?)? {
        batch.flush()?;
    }
    Ok(())
}
