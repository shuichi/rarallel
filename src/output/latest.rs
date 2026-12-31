//! Keep only the visible prefix of a line. A job may stream arbitrarily much
//! data without ever printing a newline. Neither the screen nor a drain keeps
//! history for completed jobs.
use super::Style;
use ratatui::text::Span;
use std::{
    collections::VecDeque,
    io::{self, IsTerminal, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_PREFIX: usize = 16384;

#[derive(Clone, Default)]
pub(super) struct Screen(Arc<Mutex<Rows>>);

#[derive(Default)]
struct Rows {
    visible: VecDeque<usize>,
    highest: usize,
}

impl Rows {
    // Cursor always rests one line below the newest row. Keep at most one
    // screen of positions even when slower jobs complete out of order.
    fn position(
        &mut self,
        seq: usize,
        ordered: bool,
        height: usize,
        done: bool,
        buf: &mut Vec<u8>,
    ) -> Option<usize> {
        while self.visible.len() > height {
            self.visible.pop_front();
        }
        if let Some(index) = self.visible.iter().rev().position(|&row| row == seq) {
            return Some(index + 1);
        }
        if ordered && seq <= self.highest && !done {
            return None;
        }
        if ordered && seq > self.highest {
            let gap = (seq - self.highest - 1).min(height - 1);
            buf.resize(gap, b'\n');
            self.visible.extend(seq - gap..seq);
        }
        self.highest = self.highest.max(seq);
        self.visible.push_back(seq);
        while self.visible.len() > height {
            self.visible.pop_front();
        }
        Some(0)
    }
}

pub(super) struct Line {
    screen: Screen,
    tty: bool,
    ordered: bool,
    current: Vec<u8>,
    last: Vec<u8>,
    changed: Option<Instant>,
    drawn: Option<Instant>,
    ended_cr: bool,
}

impl Line {
    pub(super) fn new(screen: Screen, ordered: bool) -> Self {
        Self {
            screen,
            ordered,
            tty: io::stdout().is_terminal(),
            current: Vec::new(),
            last: Vec::new(),
            changed: None,
            drawn: None,
            ended_cr: false,
        }
    }

    pub(super) fn push(&mut self, data: &[u8], seq: usize, style: Style<'_>) -> io::Result<()> {
        // Treat a Windows line ending as one boundary, even across reads.
        let data = if self.ended_cr {
            data.strip_prefix(b"\n").unwrap_or(data)
        } else {
            data
        };
        self.ended_cr = data.ends_with(b"\r");
        if data.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        self.changed = Some(now);
        // Skip superseded complete lines without copying them.
        let mut rest = data;
        if let Some(end) = memchr::memrchr2(b'\n', b'\r', data) {
            let mut line = &data[..end];
            if data[end] == b'\n' {
                line = line.strip_suffix(b"\r").unwrap_or(line);
            }
            if let Some(previous) = memchr::memrchr2(b'\n', b'\r', line) {
                self.current.clear();
                line = &line[previous + 1..];
            }
            self.append(line);
            std::mem::swap(&mut self.current, &mut self.last);
            self.current.clear();
            rest = &data[end + 1..];
            if self.tty
                && self
                    .drawn
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40))
            {
                tokio::task::block_in_place(|| self.draw(seq, style, &self.last, false))?;
                self.drawn = Some(now);
            }
        }
        self.append(rest);
        Ok(())
    }

    fn append(&mut self, data: &[u8]) {
        let take = data.len().min(MAX_PREFIX - self.current.len());
        self.current.extend_from_slice(&data[..take]);
    }

    pub(super) fn finish(
        self,
        other: Option<Self>,
        seq: usize,
        style: Style<'_>,
    ) -> io::Result<()> {
        let selected = match other {
            Some(line) if line.changed > self.changed => line,
            _ => self,
        };
        if selected.changed.is_none() {
            return Ok(());
        }
        let text = if selected.current.is_empty() {
            &selected.last
        } else {
            &selected.current
        };
        selected.draw(seq, style, text, true)
    }

    fn draw(&self, seq: usize, style: Style<'_>, text: &[u8], done: bool) -> io::Result<()> {
        let (cols, rows) = if self.tty {
            crossterm::terminal::size()
                .ok()
                .filter(|&(x, y)| x > 0 && y > 0)
                .unwrap_or((80, 24))
        } else {
            let env_size = |key: &str, default| {
                std::env::var(key)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(default)
            };
            (env_size("COLUMNS", 80), env_size("LINES", 24))
        };
        let mut remaining = usize::from(cols.saturating_sub(1));
        let mut buf = Vec::new();
        let mut screen = self
            .screen
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut up = 0;
        if self.tty {
            let height = usize::from(rows.saturating_sub(1)).max(1);
            let Some(offset) = screen.position(seq, self.ordered, height, done, &mut buf) else {
                return Ok(());
            };
            up = offset;
            if up != 0 {
                write!(buf, "\x1b[{up}A")?;
            }
        }
        buf.extend_from_slice(b"\r\x1b[K");
        if let Some(tag) = style.tag {
            field(&mut buf, tag, &mut remaining);
        }
        buf.extend_from_slice(style.color);
        field(&mut buf, text, &mut remaining);
        buf.extend_from_slice(style.reset);
        buf.resize(buf.len() + up.max(1), b'\n');
        let mut output = io::stdout().lock();
        output.write_all(&buf)?;
        output.flush()
    }
}

// Expand tabs at eight-column stops and clip by display width. Never forward
// terminal control characters from a job to this cursor-addressed display.
fn field(out: &mut Vec<u8>, bytes: &[u8], remaining: &mut usize) {
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_PREFIX)]);
    let text = text.trim_end_matches('\t');
    if text.is_empty() || *remaining == 0 {
        return;
    }
    for part in text.split('\t') {
        let mut width = 0;
        for ch in part.chars() {
            let ch = if ch.is_control() { '\u{fffd}' } else { ch };
            let mut buf = [0; 4];
            let s = &*ch.encode_utf8(&mut buf);
            let w = if ch.is_ascii() {
                1
            } else {
                Span::raw(s).width()
            };
            if w >= *remaining {
                out.push(b'>');
                *remaining = 0;
                return;
            }
            out.extend_from_slice(s.as_bytes());
            *remaining -= w;
            width += w;
        }
        let pad = (8 - width % 8).min(*remaining);
        out.resize(out.len() + pad, b' ');
        *remaining -= pad;
        if *remaining == 0 {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_are_bounded_and_stay_addressable_after_scrolling() {
        let mut rows = Rows::default();
        let mut buf = Vec::new();
        assert_eq!(rows.position(2, true, 3, false, &mut buf), Some(0));
        assert_eq!(buf, b"\n");
        assert_eq!(rows.position(1, true, 3, false, &mut buf), Some(2));
        assert_eq!(rows.position(5, true, 3, false, &mut buf), Some(0));
        assert_eq!(rows.position(1, true, 3, false, &mut buf), None);
        assert_eq!(rows.position(1, true, 3, true, &mut buf), Some(0));
        assert_eq!(rows.position(5, true, 3, false, &mut buf), Some(2));
        assert_eq!(rows.visible.len(), 3);
    }

    #[test]
    fn bounded_last_line_survives_split_writes() {
        let mut line = Line::new(Screen::default(), false);
        line.tty = false;
        for data in [b"old\nne".as_slice(), b"w\rhel", b"lo\nfin"] {
            line.push(data, 1, Style::default()).unwrap();
        }
        assert_eq!(&line.last, b"hello");
        assert_eq!(&line.current, b"fin");
        line.push(&vec![b'a'; MAX_PREFIX * 2], 1, Style::default())
            .unwrap();
        assert_eq!(line.current.len(), MAX_PREFIX);
    }
    #[test]
    fn crlf_is_one_line_boundary_at_every_split() {
        let bytes = b"old\r\nlast\r\n";
        for cut in 1..bytes.len() {
            let mut line = Line::new(Screen::default(), false);
            line.tty = false;
            for part in [&bytes[..cut], &bytes[cut..]] {
                line.push(part, 1, Style::default()).unwrap();
            }
            assert_eq!(line.last, b"last", "cut at {cut}");
            assert!(line.current.is_empty());
        }
    }

    #[test]
    fn tabs_and_wide_text_are_clipped() {
        let mut bytes = Vec::new();
        field(&mut bytes, "漢字\tb\tc".as_bytes(), &mut 10usize);
        assert_eq!(bytes, "漢字    b ".as_bytes());
    }
}
