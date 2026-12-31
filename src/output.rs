//! Keep a shared byte budget across live streams and jobs waiting for -k.
//! A slow first job cannot cause unbounded reordering: the scheduler also
//! bounds the number of completed jobs whose output has not been emitted.
mod compression;
mod latest;
mod style;

use crate::{
    cli::{Mode, Options},
    model::{Attempt, Job},
    raw, template,
};
use anyhow::{Context, Result};
use std::{
    io::{self, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use style::Style;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[derive(Clone)]
pub struct Budget(Arc<AtomicUsize>, latest::Screen);
impl Budget {
    pub fn new(amount: usize) -> Self {
        Self(
            Arc::new(AtomicUsize::new(amount)),
            latest::Screen::default(),
        )
    }
    fn take(&self, n: usize) -> bool {
        self.0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(n))
            .is_ok()
    }
}
struct Reserved {
    budget: Budget,
    used: usize,
}
impl Drop for Reserved {
    fn drop(&mut self) {
        self.budget.0.fetch_add(self.used, Ordering::Relaxed);
    }
}

pub struct Capture {
    reader: Box<dyn Read + Send>,
    pub size: u64,
    pub tail: Vec<u8>,
    pub compression_failed: bool,
    latest: Option<latest::Line>,
    _reservation: Option<Reserved>,
}
impl Capture {
    pub fn bytes(v: Vec<u8>) -> Self {
        Self {
            size: v.len() as u64,
            compression_failed: false,
            reader: Box::new(io::Cursor::new(v)),
            tail: vec![],
            latest: None,
            _reservation: None,
        }
    }
}

async fn open_spill(dir: &Path) -> Result<tokio::fs::File> {
    let dir = dir.to_owned();
    let f = tokio::task::spawn_blocking(move || tempfile::tempfile_in(dir)).await??;
    Ok(tokio::fs::File::from_std(f))
}

fn write_chunk(err: bool, data: &[u8], style: Style<'_>, last: &mut Option<u8>) -> io::Result<()> {
    let mut write_to = |w: &mut dyn Write| {
        if style.tag.is_none() && style.color.is_empty() {
            style.write(&mut *w, data, last)?;
            return w.flush();
        }
        let mut w = io::BufWriter::new(w);
        style.write(&mut w, data, last)?;
        w.flush()
    };
    if err {
        write_to(&mut io::stderr().lock())
    } else {
        write_to(&mut io::stdout().lock())
    }
}

// Live and replayed -k output must use identical line boundaries. In particular,
// GNU colors full lines, but prints a partial final line with just its tag.
struct Lines<'a> {
    err: bool,
    style: Style<'a>,
    pending: Vec<u8>,
    limit: usize,
    last: Option<u8>,
}

impl<'a> Lines<'a> {
    fn new(err: bool, style: Style<'a>, limit: usize) -> Self {
        Self {
            err,
            style,
            pending: Vec::new(),
            limit,
            last: None,
        }
    }

    fn plain(&mut self, data: &[u8]) -> io::Result<()> {
        write_chunk(
            self.err,
            data,
            Style::new(0, self.style.tag, false, false),
            &mut self.last,
        )
    }

    fn push(&mut self, mut data: &[u8]) -> io::Result<()> {
        // An oversized record was already started without ANSI attributes.
        if !matches!(self.last, None | Some(b'\n' | b'\r')) {
            let end = memchr::memchr2(b'\n', b'\r', data).map_or(data.len(), |n| n + 1);
            self.plain(&data[..end])?;
            data = &data[end..];
        }
        // The pending prefix has no delimiter. Only scan the new bytes.
        if let Some(last) = memchr::memrchr2(b'\n', b'\r', data) {
            let (complete, rest) = data.split_at(last + 1);
            let lines = if self.pending.is_empty() {
                complete
            } else {
                self.pending.extend_from_slice(complete);
                self.pending.as_slice()
            };
            write_chunk(self.err, lines, self.style, &mut self.last)?;
            self.pending.clear();
            data = rest;
        }
        self.pending.extend_from_slice(data);
        if self.pending.len() > self.limit {
            self.finish()?;
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            self.plain(&rest)?;
        } else if !self.style.color.is_empty() && self.last == Some(b'\r') {
            // Only at EOF do we know that this CR has no following LF.
            write_chunk(self.err, b"\n", self.style, &mut self.last)?;
        }
        Ok(())
    }
}

pub async fn drain(
    mut pipe: impl AsyncRead + Unpin,
    err: bool,
    mode: Mode,
    labels: (usize, Option<&[u8]>),
    o: &Options,
    budget: Budget,
    order: Option<(usize, tokio::sync::watch::Receiver<usize>)>,
) -> Result<Capture> {
    if mode == Mode::Lines && compression::enabled(o) {
        // Do not run external filters on an empty stream.
        let mut prefix = vec![0; 32768];
        let n = pipe.read(&mut prefix).await?;
        if n != 0 {
            let (pipeline, decoded) = compression::Pipeline::start(o)?;
            let (failed, mut capture) = tokio::try_join!(
                pipeline.run(AsyncReadExt::chain(&prefix[..n], pipe)),
                collect(decoded, err, mode, labels, o, budget, order)
            )?;
            capture.compression_failed = failed;
            return Ok(capture);
        }
    }
    collect(pipe, err, mode, labels, o, budget, order).await
}

async fn collect(
    mut pipe: impl AsyncRead + Unpin,
    err: bool,
    mode: Mode,
    (seq, tag): (usize, Option<&[u8]>),
    o: &Options,
    budget: Budget,
    mut order: Option<(usize, tokio::sync::watch::Receiver<usize>)>,
) -> Result<Capture> {
    let mut mem = Vec::new();
    let mut spill: Option<tokio::fs::File> = None;
    let mut latest =
        (mode == Mode::Lines && o.latest_line).then(|| latest::Line::new(budget.1.clone(), o.keep));
    let style = Style::new(seq, tag, o.color, false);
    let mut lines = Lines::new(err, style, o.buffer_limit);
    let mut compressed: Option<compression::Encoder> = None;
    let mut compression_failed = false;
    let compress = mode == Mode::Group && compression::enabled(o);
    let mut reservation = Reserved { budget, used: 0 };
    let mut buf = vec![0; 32768];
    let mut tail = vec![];
    let mut size = 0;
    loop {
        // With -k --line-buffer, keep draining all pipes even when a job is
        // waiting its turn. Promote the new head as soon as its predecessor
        // is printed, including when no more input is currently arriving.
        let n = if let Some((index, ref mut next)) = order {
            tokio::select! {
                biased;
                front=async{next.wait_for(|&i|i==index).await.map(drop)}=>{
                    front.context("output coordinator stopped")?;
                    if let Some(mut f)=spill.take(){
                        f.flush().await?;
                        f.rewind().await?;
                        while let n @ 1..=usize::MAX = f.read(&mut buf).await? {
                            tokio::task::block_in_place(||lines.push(&buf[..n]))?;
                        }
                    }
                    if !mem.is_empty(){
                        tokio::task::block_in_place(||lines.push(&mem))?;
                        mem=Vec::new();
                    }
                    reservation.budget.0.fetch_add(reservation.used,Ordering::Relaxed);
                    reservation.used=0;
                    order=None;
                    continue
                }
                n=pipe.read(&mut buf)=>n?,
            }
        } else {
            pipe.read(&mut buf).await?
        };
        if n == 0 {
            break;
        }
        let piece = &buf[..n];
        size += n as u64;
        if err && o.tui {
            tail.extend_from_slice(piece);
            if tail.len() > 2048 {
                tail.drain(..tail.len() - 2048);
            }
        }
        if let Some(line) = &mut latest {
            line.push(piece, seq, style)?;
            continue;
        }
        if mode == Mode::Ungroup {
            tokio::task::block_in_place(|| write_chunk(err, piece, Style::default(), &mut None))?;
            continue;
        }
        if mode == Mode::Lines && order.is_none() {
            tokio::task::block_in_place(|| lines.push(piece))?;
            continue;
        }
        if compress {
            if compressed.is_none() {
                compressed = Some(compression::Encoder::start(o).await?);
            }
            compressed.as_mut().unwrap().write(piece).await?;
            continue;
        }
        if spill.is_none() && mem.len() + n <= o.buffer_limit && reservation.budget.take(n) {
            reservation.used += n;
            mem.extend_from_slice(piece);
        } else {
            if spill.is_none() {
                let mut f = open_spill(&o.tmpdir)
                    .await
                    .context("cannot create output spill file")?;
                f.write_all(&mem).await?;
                mem = vec![];
                reservation
                    .budget
                    .0
                    .fetch_add(reservation.used, Ordering::Relaxed);
                reservation.used = 0;
                spill = Some(f);
            }
            spill.as_mut().unwrap().write_all(piece).await?;
        }
    }
    if mode == Mode::Lines && order.is_none() {
        tokio::task::block_in_place(|| lines.finish())?;
    }
    let reader: Box<dyn Read + Send> = if let Some(encoder) = compressed {
        let keep = o.files.is_some()
            || o.results
                .as_deref()
                .is_some_and(|n| !crate::results::is_table(n));
        let (reader, failed) = encoder.finish(keep).await?;
        compression_failed = failed;
        reader
    } else if let Some(mut f) = spill {
        f.flush().await?;
        f.rewind().await?;
        Box::new(f.into_std().await)
    } else {
        Box::new(io::Cursor::new(mem))
    };
    if mode == Mode::Ungroup {
        size = 0
    }
    Ok(Capture {
        reader,
        size,
        tail,
        compression_failed,
        latest,
        _reservation: Some(reservation),
    })
}

fn emit(mut src: impl Read, err: bool, style: Style<'_>, o: &Options) -> io::Result<Option<u8>> {
    let mut buf = [0; 65536];
    let mut last = None;
    let mut replay =
        (o.mode == Mode::Lines && !o.logs.dry_run).then(|| Lines::new(err, style, o.buffer_limit));
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(lines) = &mut replay {
            lines.push(&buf[..n])?;
        } else {
            write_chunk(err, &buf[..n], style, &mut last)?;
        }
    }
    if let Some(mut lines) = replay {
        lines.finish()?;
    } else if (o.color || o.color_failed) && last.is_some_and(|byte| byte != b'\n') {
        write_chunk(err, b"\n", style, &mut last)?;
    }
    Ok(last)
}

/// Return the last byte of grouped terminal output, if any, so the inline
/// display can start on a fresh line without changing the job's stdout.
pub fn end(
    o: &Options,
    job: &Job,
    a: &Attempt,
    mut out: Capture,
    mut err: Capture,
    table: Option<&mut crate::results::TableWriter>,
) -> Result<Option<u8>> {
    // Declining a command must not replace a result file or mark a directory
    // complete for --resume. Tables and job logs still record its status.
    if a.reason.as_deref() == Some("skipped") && table.is_none() {
        return Ok(None);
    }
    let expand =
        |s: &std::ffi::OsStr| template::expand(&o.template, job, a.original_slot, &a.resources, s);
    let tag = o.tag.as_deref().map(expand).transpose()?.map(|s| raw(&s));
    if let Some(name) = &o.results
        && (!o.logs.dry_run || table.is_some())
    {
        // An ordered job may be published long after its command finishes.
        // A newer job must not be using its result paths as templates.
        let _reservation = if table.is_none() {
            Some(crate::results::reserve(o, job, a, vec![])?)
        } else {
            None
        };
        let expanded = if crate::results::is_table(name) {
            name.clone()
        } else {
            expand(name)?
        };
        crate::results::save(
            &expanded,
            crate::results::Layout::for_job(o, &expanded != name, tag.as_deref()),
            job,
            a,
            &mut out.reader,
            &mut err.reader,
            table,
        )?;
        return Ok(None);
    }
    if !o.logs.dry_run
        && let Some(delimiter) = o.files
    {
        let mut file = tempfile::NamedTempFile::new_in(&o.tmpdir)?;
        io::copy(&mut out.reader, &mut file)?;
        let (_, path) = file.keep()?;
        let mut name = raw(path.as_os_str());
        name.push(delimiter);
        let mut dest = io::stdout().lock();
        if let Some(tag) = &tag {
            dest.write_all(tag)?;
            dest.write_all(b"\t")?;
        }
        dest.write_all(&name)?;
        dest.flush()?;
        return Ok(Some(delimiter));
    }
    let style = Style::new(
        a.seq,
        tag.as_deref(),
        o.color,
        o.color_failed && a.exit != 0 && (o.mode != Mode::Lines || o.latest_line),
    );
    if let Some(line) = out.latest {
        line.finish(err.latest, a.seq, style)?;
        return Ok(None);
    }
    let stdout = emit(out.reader, false, style, o)?;
    let stderr = emit(err.reader, true, style, o)?;
    Ok(stderr.or(stdout))
}
