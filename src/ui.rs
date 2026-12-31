//! The optional inline display writes only to stderr. Draw relative to the
//! current line, without querying the cursor (which could consume job input).
use crate::model::Attempt;
use crossterm::{
    cursor::{MoveToColumn, MoveUp},
    queue,
    style::{Print, ResetColor, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use ratatui::{
    backend::IntoCrossterm,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style, Stylize},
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
    rows: u16,
    text_visible: bool,
}

// Never pass terminal control sequences from a command or a child's stderr
// through to the display. The actual job output is left completely untouched.
fn preview(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(1024)])
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(256)
        .collect()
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
            rows: 0,
            text_visible: false,
        }
    }

    pub fn start(
        &mut self,
        seq: usize,
        slot: usize,
        command: &[u8],
        args: &[Vec<u8>],
        resources: &BTreeMap<String, String>,
    ) {
        if !self.tui && self.progress.is_none() {
            return;
        }
        if self.progress.as_deref() == Some("bar") {
            // The bar describes input values, never the shell program.
            let mut label = Vec::new();
            for (index, arg) in args.iter().enumerate() {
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
        let resources = resources
            .iter()
            .map(|(k, v)| format!("{k}={v} "))
            .collect::<String>();
        self.active.insert(
            seq,
            Running {
                started: Instant::now(),
                slot,
                command: if self.tui {
                    preview(command)
                } else {
                    String::new()
                },
                resources: preview(resources.as_bytes()),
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
        let visible = self
            .active
            .len()
            .min(usize::from(height.saturating_sub(fixed)));
        let area = Rect::new(0, 0, width, fixed + visible as u16);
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
        for (seq, job) in self.active.iter().take(visible) {
            Line::from(vec![
                format!("#{seq:<5}").cyan(),
                format!(
                    " slot {:<3} {:>5}s  ",
                    job.slot,
                    job.started.elapsed().as_secs()
                )
                .gray(),
                job.resources.as_str().yellow(),
                job.command.as_str().white(),
            ])
            .render(row(y), &mut screen);
            y += 1;
        }
        if show_error && let Some(error) = &self.error {
            Line::from(vec!["last error  ".red(), error.as_str().yellow()])
                .render(row(y), &mut screen);
        }
        screen
    }

    // Ratatui does the Unicode layout and clipping. Only the relative positions
    // of cells are sent to the terminal, leaving normal scrollback intact.
    fn draw(&mut self, out: &mut impl Write, screen: &Buffer) -> io::Result<()> {
        if self.rows > 0 {
            queue!(
                out,
                MoveUp(self.rows),
                MoveToColumn(0),
                Clear(ClearType::FromCursorDown)
            )?;
        } else {
            // Job output may have ended in the middle of the current line.
            write!(out, "\r\n")?;
        }
        let (mut col, mut row, mut color) = (0, 0, Color::Reset);
        let empty = Buffer::empty(screen.area);
        for (x, y, cell) in empty.diff_iter(screen) {
            while row < y {
                write!(out, "\r\n")?;
                row += 1;
                col = 0;
            }
            if x != col {
                queue!(out, MoveToColumn(x))?;
            }
            if cell.fg != color {
                color = cell.fg;
                queue!(out, SetForegroundColor(color.into_crossterm()))?;
            }
            queue!(out, Print(cell.symbol()))?;
            col = x + 1;
        }
        queue!(out, ResetColor)?;
        write!(out, "\r\n")?;
        self.rows = row + 1;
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
            let mut bytes = Vec::new();
            if self
                .draw(&mut bytes, &buffer)
                .and_then(|_| io::stderr().write_all(&bytes))
                .is_err()
            {
                self.tui = false;
            }
        } else if self.progress.is_some() {
            self.text_visible = self.text(&mut io::stderr().lock(), false).is_ok();
        }
    }

    pub fn clear(&mut self) {
        if self.rows > 0 || self.text_visible {
            let mut out = io::stderr().lock();
            if self.rows > 0 {
                let _ = queue!(
                    out,
                    MoveUp(self.rows),
                    MoveToColumn(0),
                    Clear(ClearType::FromCursorDown)
                );
            } else if out.is_terminal() {
                let _ = write!(out, "\r\x1b[K");
            }
            let _ = out.flush();
            self.rows = 0;
            self.text_visible = false;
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

impl Drop for Ui {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_commands_without_terminal_injection_or_cursor_queries() {
        let mut ui = Ui::new(false, false, None, Some(3), 2);
        ui.tui = true;
        ui.start(
            1,
            2,
            "学習\n\x1b[2J sample".as_bytes(),
            &[],
            &BTreeMap::from([("gpu".into(), "0".into())]),
        );
        ui.error = Some("last error".into());
        for width in [7, 15, 35, 80] {
            for height in 1..=5 {
                let frame = ui.frame(width, height);
                assert!(frame.area.height <= height);
                let mut bytes = Vec::new();
                ui.draw(&mut bytes, &frame).unwrap();
                let rendered = String::from_utf8(bytes).unwrap();
                assert!(!rendered.contains("\x1b[2J"));
                assert!(!rendered.contains("\x1b[6n"));
                if width == 80 && height == 5 {
                    assert!(rendered.contains("学"));
                    assert!(rendered.contains("gpu=0"));
                }
            }
        }
        ui.rows = 0;
    }

    #[test]
    fn retry_counts_and_final_error() {
        let mut ui = Ui::new(false, true, None, None, 1);
        ui.tui = true;
        let mut a = Attempt {
            seq: 1,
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
        ui.start(1, 1, &a.command, &[], &a.resources);
        ui.done(&a, b"retry");
        assert_eq!((ui.completed, ui.failed, ui.retries), (0, 0, 1));
        a.finished = true;
        a.attempt = 2;
        ui.start(1, 1, &a.command, &[], &a.resources);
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
