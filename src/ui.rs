//! The optional inline display writes only to stderr. Draw relative to the
//! current line, without querying the cursor (which could consume job input).
use crate::model::Attempt;
use crossterm::{
    cursor::{MoveToColumn, MoveToNextLine, MoveToPreviousLine},
    queue,
    style::{Attribute, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use ratatui::{
    backend::IntoCrossterm,
    buffer::{Buffer, CellWidth},
    layout::Rect,
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{LineGauge, Widget},
};
use std::{
    collections::BTreeMap,
    io::{self, IsTerminal, Write},
    time::Instant,
};

struct Running {
    started: Instant,
    slot: usize,
    command: String,
    args: Option<String>,
    resources: String,
}

pub struct Ui {
    tui: bool,
    summary: bool,
    progress: Option<String>,
    total: Option<usize>,
    jobs: usize,
    started: Instant,
    active: BTreeMap<usize, Running>,
    completed: usize,
    failed: usize,
    retries: usize,
    reasons: BTreeMap<String, usize>,
    error: Option<String>,
    newest: String,
    previous: Buffer,
    text_visible: bool,
}

// Never pass terminal control sequences from a command or a child's stderr
// through to the display. The actual job output is left completely untouched.
fn column_text(bytes: &[u8]) -> String {
    let (shown, rest) = bytes.split_at(bytes.len().min(1024));
    let mut text = String::from_utf8_lossy(shown).replace(char::is_control, " ");
    if !rest.is_empty() {
        text.push('…');
    }
    text
}

fn preview(bytes: &[u8]) -> String {
    column_text(bytes).chars().take(256).collect()
}

impl Ui {
    pub fn new(
        tui: bool,
        summary: bool,
        progress: Option<&str>,
        total: Option<usize>,
        jobs: usize,
    ) -> Self {
        let tui = tui
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && std::env::var_os("TERM").is_none_or(|s| s != "dumb");
        let progress = if tui { None } else { progress };
        if matches!(progress, Some("progress" | "eta")) {
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            let _ = writeln!(
                io::stderr(),
                "\nComputers / CPU threads / Max jobs to run\n1:local / {cpus} / {jobs}\n\nComputer:jobs running/jobs completed/%of started jobs/Average seconds to complete"
            );
        }
        Self {
            tui,
            summary,
            progress: progress.map(str::to_owned),
            total,
            jobs,
            started: Instant::now(),
            active: BTreeMap::new(),
            completed: 0,
            failed: 0,
            retries: 0,
            reasons: BTreeMap::new(),
            error: None,
            newest: String::new(),
            previous: Buffer::default(),
            text_visible: false,
        }
    }

    pub fn start(
        &mut self,
        seq: usize,
        slot: usize,
        command: &[u8],
        program_len: Option<usize>,
        inputs: &[Vec<u8>],
        resources: &BTreeMap<String, String>,
    ) {
        if !self.tui && self.progress.is_none() {
            return;
        }
        if self.progress.as_deref() == Some("bar") {
            // The bar describes input values, never the shell program.
            let mut label = Vec::new();
            for (index, arg) in inputs.iter().enumerate() {
                if label.len() >= 1024 {
                    break;
                }
                if index != 0 {
                    label.push(b' ');
                }
                label.extend_from_slice(&arg[..arg.len().min(1024 - label.len())]);
            }
            self.newest = preview(&label);
        }
        let (command, args) = if !self.tui {
            (String::new(), None)
        } else if let Some((program, rest)) = program_len.and_then(|n| command.split_at_checked(n))
        {
            (
                column_text(program),
                Some(column_text(rest.strip_prefix(b" ").unwrap_or(rest))),
            )
        } else {
            (column_text(command), None)
        };
        let resources = resources
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        self.active.insert(
            seq,
            Running {
                started: Instant::now(),
                slot,
                command,
                args,
                resources: column_text(resources.as_bytes()),
            },
        );
    }

    pub fn done(&mut self, attempt: &Attempt, stderr_tail: &[u8]) {
        self.active.remove(&attempt.seq);
        if !attempt.finished {
            self.retries += 1;
            return;
        }
        self.completed += 1;
        if attempt.exit == 0 && attempt.signal == 0 {
            return;
        }
        self.failed += 1;
        if !self.summary && !self.tui {
            return;
        }
        let reason = match attempt.reason.as_deref() {
            Some("nonzero_exit") => format!("exit {}", attempt.exit),
            Some("signal") => format!("signal {}", attempt.signal),
            Some(reason) => preview(reason.as_bytes()),
            None if attempt.signal != 0 => format!("signal {}", attempt.signal),
            None => format!("exit {}", attempt.exit),
        };
        if self.tui {
            let detail = stderr_tail
                .rsplit(|&b| b == b'\n')
                .find(|line| !line.is_empty())
                .map(preview)
                .unwrap_or_default();
            self.error = Some(format!("#{}  {reason}  {detail}", attempt.seq));
        }
        *self.reasons.entry(reason).or_default() += 1;
    }

    fn frame(&self, width: u16, height: u16) -> Buffer {
        let show_gauge = self.total.is_some_and(|n| n > 0) && height >= 3;
        let show_error = self.error.is_some() && height >= 2;
        let fixed = 1 + u16::from(show_gauge) + u16::from(show_error);
        // Only reserve a header when at least one job fits beneath it.
        let visible = self
            .active
            .len()
            .min(usize::from(height.saturating_sub(fixed + 1)));
        let table_height = visible as u16 + u16::from(visible > 0);
        let area = Rect::new(0, 0, width, fixed + table_height);
        let mut screen = Buffer::empty(area);
        let row = |y| Rect::new(0, y, width, 1);
        let elapsed = self.started.elapsed().as_secs();
        Line::from(vec![
            "rarallel  ".cyan(),
            format!("{}/{} running   ", self.active.len(), self.jobs).white(),
            format!("{} ok   ", self.completed - self.failed).green(),
            format!("{} failed   ", self.failed).red(),
            format!(
                "{:02}:{:02}:{:02}",
                elapsed / 3600,
                elapsed / 60 % 60,
                elapsed % 60
            )
            .gray(),
        ])
        .render(row(0), &mut screen);
        let mut y = 1;
        if show_gauge && let Some(total) = self.total {
            let ratio = (self.completed as f64 / total as f64).min(1.);
            LineGauge::default()
                .ratio(ratio)
                .label(format!(
                    "{}/{}  {:3.0}%",
                    self.completed,
                    total,
                    100. * ratio
                ))
                .filled_style(Color::Cyan)
                .unfilled_style(Color::DarkGray)
                .render(row(y), &mut screen);
            y += 1;
        }
        if visible > 0 {
            self.job_table(&mut screen, y, visible);
            y += table_height;
        }
        if show_error && let Some(error) = &self.error {
            Line::from(vec!["last error  ".red(), error.as_str().yellow()])
                .render(row(y), &mut screen);
        }
        screen
    }

    fn job_table(&self, screen: &mut Buffer, mut y: u16, visible: usize) {
        let header = ["JOB", "SLOT", "ELAPSED", "RESOURCES", "COMMAND", "ARGS"]
            .map(|title| title.gray().bold());
        // Reserve enough digits for known job counts before crossing a power of ten.
        let job_width = self.total.unwrap_or_default().to_string().len().max(5) as u16;
        let slot_width = self.jobs.to_string().len().max(4) as u16;
        let mut widths = [job_width, slot_width, 7, 0, 7, 0];
        let mut rows = Vec::with_capacity(visible);
        let mut exec = false;
        for (seq, job) in self.active.iter().take(visible) {
            let cells = [
                seq.to_string().cyan(),
                job.slot.to_string().gray(),
                format!("{}s", job.started.elapsed().as_secs()).gray(),
                job.resources.as_str().yellow(),
                job.command.as_str().white(),
                job.args.as_deref().unwrap_or_default().white(),
            ];
            exec |= job.args.is_some();
            for (width, cell) in widths.iter_mut().zip(&cells) {
                *width = (*width).max(cell.content.cell_width());
            }
            rows.push(cells);
        }

        // Leave room for the command and, for direct execution, its arguments.
        let [job, slot, elapsed, mut resources, mut command, _] = widths;
        let mut left = screen.area.width.saturating_sub(job + slot + elapsed + 6);
        if resources > 0 {
            resources = resources.clamp(9, (left / 3).max(9));
            left = left.saturating_sub(resources + 2);
        }
        let args = if exec {
            command = command.min((left / 2).max(7));
            left.saturating_sub(command + 2)
        } else {
            command = left;
            0
        };
        let widths = [job, slot, elapsed, resources, command, args];
        for row in std::iter::once(header).chain(rows) {
            let mut x = 0;
            for (i, (cell, width)) in row.iter().zip(widths).enumerate() {
                if width == 0 {
                    continue;
                }
                let width = width.min(screen.area.width.saturating_sub(x));
                if width == 0 {
                    break;
                }
                let size = cell.content.cell_width();
                let pad = if i < 3 { width.saturating_sub(size) } else { 0 };
                let clipped = size > width;
                let (end, _) = screen.set_span(x + pad, y, cell, width - u16::from(clipped));
                if clipped {
                    screen.set_string(end, y, "…", cell.style);
                }
                x += width + 2;
            }
            y += 1;
        }
    }

    // The cursor rests at column zero just below the inline display. Only new
    // rows need a line feed to scroll the terminal at the bottom of the screen.
    fn draw(&mut self, out: &mut impl Write, screen: Buffer) -> io::Result<()> {
        if self.previous == screen {
            return Ok(());
        }
        if self.previous.area.width != screen.area.width {
            self.erase(out)?;
        }
        let rows = self.previous.area.height;
        let height = screen.area.height;
        self.previous.resize(screen.area);
        let (mut col, mut row, mut color) = (0, rows, Color::Reset);
        let mut bold = false;
        for (x, y, cell) in self.previous.diff_iter(&screen) {
            if row != y {
                move_row(out, row, y, rows)?;
                row = y;
                col = 0;
            }
            if x != col {
                queue!(out, MoveToColumn(x))?;
            }
            if cell.fg != color {
                color = cell.fg;
                queue!(out, SetForegroundColor(color.into_crossterm()))?;
            }
            let is_bold = cell.modifier.contains(Modifier::BOLD);
            if bold != is_bold {
                bold = is_bold;
                let intensity = if bold {
                    Attribute::Bold
                } else {
                    Attribute::NormalIntensity
                };
                queue!(out, SetAttribute(intensity))?;
            }
            queue!(out, Print(cell.symbol()))?;
            col = x + cell.cell_width();
        }
        queue!(out, ResetColor)?;
        move_row(out, row, height, rows)?;
        if height < rows {
            queue!(out, Clear(ClearType::FromCursorDown))?;
        }
        self.previous = screen;
        Ok(())
    }

    fn erase(&mut self, out: &mut impl Write) -> io::Result<()> {
        let rows = std::mem::take(&mut self.previous).area.height;
        if rows > 0 {
            queue!(
                out,
                MoveToPreviousLine(rows),
                Clear(ClearType::FromCursorDown)
            )?;
        }
        Ok(())
    }

    fn text(&self, out: &mut impl Write, finishing: bool) -> io::Result<()> {
        let elapsed = self.started.elapsed().as_secs_f64();
        let done = self.completed;
        let total = self.total.unwrap_or(done + self.active.len()).max(done);
        let left = total - done;
        let average = if done > 0 { elapsed / done as f64 } else { 0. };
        let eta = (average * left as f64) as u64;
        if self.progress.as_deref() == Some("bar") {
            // GNU --bar is also consumed by line-oriented tools such as Zenity.
            let pct = done.saturating_mul(100).checked_div(total).unwrap_or(0);
            let seconds = if finishing { elapsed as u64 } else { eta };
            let width = usize::from(terminal::size().map_or(80, |s| s.0).clamp(1, 512));
            let label = format!("{pct}% {done}:{left}={seconds}s {}", self.newest);
            let mut bar = String::new();
            let mut used = 0;
            let mut split = 0;
            let limit = width * pct / 100;
            for part in Line::from(label).styled_graphemes(Style::default()) {
                let cells = Span::raw(part.symbol).width();
                if used + cells > width {
                    break;
                }
                used += cells;
                bar.push_str(part.symbol);
                if used <= limit {
                    split = bar.len();
                }
            }
            split += limit.saturating_sub(used);
            bar.extend(std::iter::repeat_n(' ', width - used));
            write!(
                out,
                "\r\r#   {seconds} sec {}\r{pct}\r\x1b[7m{}\x1b[0m{}\x1b[0m",
                self.newest,
                &bar[..split],
                &bar[split..]
            )?;
        } else {
            write!(out, "\r")?;
            if self.progress.as_deref() == Some("eta") {
                write!(out, "ETA: {eta}s Left: {left} AVG: {average:.2}s  ")?;
            }
            let share = if self.active.is_empty() && done == 0 {
                0
            } else {
                100
            };
            write!(
                out,
                "local:{}/{done}/{share}%/{average:.1}s \x1b[K",
                self.active.len()
            )?;
        }
        Ok(())
    }

    pub fn tick(&mut self) {
        if self.tui {
            let (width, height) = terminal::size().unwrap_or((80, 24));
            if width < 8 || height < 3 {
                self.clear();
                return;
            }
            let buffer = self.frame((width - 1).min(512), (height - 2).min(14));
            let mut out = io::BufWriter::new(io::stderr().lock());
            if self
                .draw(&mut out, buffer)
                .and_then(|_| out.flush())
                .is_err()
            {
                self.tui = false;
            }
        } else if self.progress.is_some() {
            self.text_visible = self.text(&mut io::stderr().lock(), false).is_ok();
        }
    }

    // Preserve single-line progress handling even when the TUI can stay put.
    pub(crate) fn before_output(&mut self, writes_to_terminal: bool) {
        if writes_to_terminal || self.text_visible {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        if self.previous.area.height > 0 || self.text_visible {
            let mut out = io::BufWriter::with_capacity(64, io::stderr().lock());
            if self.text_visible && out.get_ref().is_terminal() {
                let _ = write!(out, "\r\x1b[K");
            } else {
                let _ = self.erase(&mut out);
            }
            let _ = out.flush();
            self.text_visible = false;
        }
    }

    pub(crate) fn after_output(&self, last: Option<u8>) -> io::Result<()> {
        if self.tui && last.is_some_and(|b| b != b'\n') {
            writeln!(io::stderr())?;
        }
        Ok(())
    }

    pub(crate) fn resume(&mut self) {
        if self.tui && self.previous.area.height == 0 && !self.active.is_empty() {
            self.tick();
        }
    }

    pub fn finish(&mut self) {
        self.clear();
        let mut out = io::stderr().lock();
        if self.progress.is_some() {
            let _ = self.text(&mut out, true);
            let _ = writeln!(out);
        }
        if self.tui || self.summary {
            let _ = writeln!(
                out,
                "rarallel: {} succeeded, {} failed, {} retries in {:.2}s",
                self.completed - self.failed,
                self.failed,
                self.retries,
                self.started.elapsed().as_secs_f64()
            );
            for (reason, count) in &self.reasons {
                let _ = writeln!(out, "  {count:>5}  {reason}");
            }
        }
    }
}

fn move_row(out: &mut impl Write, from: u16, to: u16, rows: u16) -> io::Result<()> {
    if to < from {
        queue!(out, MoveToPreviousLine(from - to))?;
    } else if to <= rows && to > from {
        queue!(out, MoveToNextLine(to - from))?;
    } else {
        for _ in from..to {
            write!(out, "\r\n")?;
        }
    }
    Ok(())
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(frame: &Buffer, y: u16) -> String {
        (0..frame.area.width)
            .map(|x| frame[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn exec_table_keeps_quoted_words_under_their_headers() {
        let mut ui = Ui::new(false, false, None, Some(100_000), 12);
        ui.tui = true;
        let pool = BTreeMap::from([("gpu".into(), "2".into())]);
        let program = "'/opt/my tool'";
        let command = format!("{program} 'a b' '' --flag");
        ui.start(8, 4, command.as_bytes(), Some(program.len()), &[], &pool);
        ui.start(100_000, 12, b"echo", Some(4), &[], &pool);
        let frame = ui.frame(96, 10);
        let header = line(&frame, 2);
        let first = line(&frame, 3);
        let second = line(&frame, 4);
        assert_eq!(
            header,
            "   JOB  SLOT  ELAPSED  RESOURCES  COMMAND         ARGS"
        );
        assert!(first.starts_with("     8     4  "));
        assert!(second.starts_with("100000    12  "));
        assert_eq!(first.find("gpu=2"), header.find("RESOURCES"));
        assert_eq!(first.find(program), header.find("COMMAND"));
        assert_eq!(second.find("echo"), header.find("COMMAND"));
        assert_eq!(&first[header.find("ARGS").unwrap()..], "'a b' '' --flag");
        assert!(frame[(3, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(frame[(3, 2)].fg, Color::Gray);
        assert_eq!(frame[(5, 3)].fg, Color::Cyan);
    }

    #[test]
    fn shell_table_preserves_the_pipeline_and_narrow_exec_clips_wide_args() {
        let mut ui = Ui::new(false, false, None, None, 1);
        ui.tui = true;
        let pools = BTreeMap::new();
        ui.start(1, 1, b"echo 'a b' | cat", None, &[], &pools);
        let frame = ui.frame(80, 5);
        assert_eq!(line(&frame, 1), "  JOB  SLOT  ELAPSED  COMMAND");
        assert!(line(&frame, 2).ends_with("echo 'a b' | cat"));
        assert_eq!(ui.frame(80, 2).area.height, 1);

        ui.start(
            1,
            1,
            "python3 日本語の引数".as_bytes(),
            Some(7),
            &[],
            &pools,
        );
        let narrow = ui.frame(37, 5);
        assert!(line(&narrow, 1).ends_with("COMMAND  ARGS"));
        assert_eq!(narrow[(31, 2)].symbol(), "日");
        assert_eq!(narrow[(33, 2)].symbol(), "本");
        assert_eq!(narrow[(35, 2)].symbol(), "…");
        assert_eq!(line(&ui.frame(80, 5), 2).matches('…').count(), 0);
    }

    #[test]
    fn clips_commands_without_terminal_injection_or_cursor_queries() {
        let mut ui = Ui::new(false, false, None, Some(3), 2);
        ui.tui = true;
        ui.start(
            1,
            2,
            "学習\n\x1b[2J sample".as_bytes(),
            None,
            &[],
            &BTreeMap::from([("gpu".into(), "0".into())]),
        );
        ui.error = Some("last error".into());
        for width in [7, 15, 35, 80] {
            for height in 1..=5 {
                let frame = ui.frame(width, height);
                assert!(frame.area.height <= height);
                let mut bytes = Vec::new();
                ui.draw(&mut bytes, frame).unwrap();
                let rendered = String::from_utf8(bytes).unwrap();
                assert!(!rendered.contains("\x1b[2J"));
                assert!(!rendered.contains("\x1b[6n"));
                if width == 80 && height == 5 {
                    assert!(rendered.contains("学"));
                    assert!(rendered.contains("gpu=0"));
                }
            }
        }
        ui.erase(&mut Vec::new()).unwrap();
    }

    #[test]
    fn draws_only_changed_cells_and_forgets_erased_content() {
        let mut ui = Ui::new(false, false, None, None, 1);
        let mut bytes = Vec::new();
        let mut screen = Buffer::with_lines(["time 0", "学習"]);
        ui.draw(&mut bytes, screen.clone()).unwrap();
        assert!(!bytes.starts_with(b"\r\n"));
        bytes.clear();
        ui.draw(&mut bytes, screen.clone()).unwrap();
        assert!(bytes.is_empty());

        screen[(5, 0)].set_symbol("9");
        ui.draw(&mut bytes, screen.clone()).unwrap();
        let update = String::from_utf8(bytes).unwrap();
        assert!(update.contains('9'));
        assert!(!update.contains("time"));
        assert!(!update.contains("学習"));
        assert!(!update.contains('\n'));
        assert!(!update.contains("\x1b[J"));

        ui.erase(&mut Vec::new()).unwrap();
        let mut redrawn = Vec::new();
        ui.draw(&mut redrawn, screen).unwrap();
        assert!(String::from_utf8(redrawn).unwrap().contains("学習"));
        ui.erase(&mut Vec::new()).unwrap();
    }

    #[test]
    fn retry_counts_and_final_error() {
        let mut ui = Ui::new(false, true, None, None, 1);
        ui.tui = true;
        let mut a = Attempt {
            seq: 1,
            original_slot: 1,
            slot: 1,
            attempt: 1,
            command: b"false".to_vec(),
            start: std::time::UNIX_EPOCH,
            runtime: Default::default(),
            send: 0,
            receive: 0,
            exit: 2,
            signal: 0,
            reason: None,
            resources: BTreeMap::new(),
            fingerprint: None,
            finished: false,
        };
        ui.start(1, 1, &a.command, None, &[], &a.resources);
        ui.done(&a, b"retry");
        assert_eq!((ui.completed, ui.failed, ui.retries), (0, 0, 1));
        a.finished = true;
        a.attempt = 2;
        ui.start(1, 1, &a.command, None, &[], &a.resources);
        ui.done(&a, b"earlier\nlast error\n");
        assert_eq!((ui.completed, ui.failed, ui.retries), (1, 1, 1));
        assert!(ui.active.is_empty());
        assert_eq!(ui.reasons["exit 2"], 1);
        assert!(ui.error.as_deref().unwrap().ends_with("last error"));
    }

    #[test]
    fn bar_preserves_machine_readable_percentage() {
        let mut ui = Ui::new(false, false, Some("bar"), Some(4), 2);
        ui.completed = 1;
        ui.start(
            2,
            1,
            b"private command",
            None,
            &[b"alpha".to_vec(), "学習".repeat(60).into_bytes()],
            &BTreeMap::new(),
        );
        assert!(ui.newest.starts_with("alpha 学習"));
        let mut bytes = Vec::new();
        ui.text(&mut bytes, false).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("\r25\r"));
        assert!(text.contains("25% 1:3="));
    }
}
