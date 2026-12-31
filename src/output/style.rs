//! GNU uses a sequence-indexed 256-color palette even on redirected streams.
use std::{
    cmp::Reverse,
    io::{self, Write},
    sync::OnceLock,
};

static PALETTE: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

fn palette() -> Vec<Vec<u8>> {
    let dark_text = [
        6..=7,
        9..=11,
        13..=15,
        40..=51,
        75..=87,
        113..=123,
        147..=159,
        171..=182,
        185..=231,
        249..=254,
    ];
    let light_text = [
        1..=9,
        12..=13,
        16..=45,
        52..=81,
        88..=114,
        124..=149,
        160..=178,
        180..=180,
        182..=184,
        196..=214,
        232..=250,
    ];
    let mut codes = dark_text
        .into_iter()
        .flatten()
        .map(|bg| (bg, 0))
        .chain(light_text.into_iter().flatten().map(|bg| (bg, 231)))
        .enumerate()
        .collect::<Vec<_>>();
    // The final index tie-break reverses GNU's stable sort.
    codes.sort_unstable_by_key(|&(i, _)| (Reverse(i % 23), i % 7, Reverse(i)));
    codes.rotate_left(54);
    codes
        .into_iter()
        .map(|(_, (bg, fg))| format!("\x1b[48;5;{bg:03};38;5;{fg:03}m\x1b[K").into_bytes())
        .collect()
}

#[derive(Clone, Copy, Default)]
pub(super) struct Style<'a> {
    pub(super) tag: Option<&'a [u8]>,
    pub(super) color: &'static [u8],
    pub(super) reset: &'static [u8],
}

impl<'a> Style<'a> {
    pub(super) fn new(seq: usize, tag: Option<&'a [u8]>, color: bool, failed: bool) -> Self {
        let code: &[u8] = if failed {
            b"\x1b[48;5;196;38;5;231m\x1b[K"
        } else if color {
            let palette = PALETTE.get_or_init(palette);
            &palette[seq % palette.len()]
        } else {
            b""
        };
        Self {
            tag,
            color: code,
            reset: if code.is_empty() { b"" } else { b"\x1b[m" },
        }
    }

    pub(super) fn write(
        &self,
        mut dest: impl Write,
        data: &[u8],
        last: &mut Option<u8>,
    ) -> io::Result<()> {
        if self.tag.is_none() && self.color.is_empty() {
            dest.write_all(data)?;
            if let Some(&byte) = data.last() {
                *last = Some(byte);
            }
            return Ok(());
        }
        for piece in data.split_inclusive(|c| matches!(c, b'\n' | b'\r')) {
            // CR has already closed the line, even if LF arrives in a later read.
            if *last == Some(b'\r') && piece == b"\n" {
                dest.write_all(piece)?;
                *last = Some(b'\n');
                continue;
            }
            if matches!(*last, None | Some(b'\n' | b'\r')) {
                dest.write_all(self.color)?;
                if let Some(tag) = self.tag {
                    dest.write_all(tag)?;
                    dest.write_all(b"\t")?;
                }
            }
            *last = piece.last().copied();
            if matches!(*last, Some(b'\n' | b'\r')) && !self.reset.is_empty() {
                let (body, delimiter) = piece.split_at(piece.len() - 1);
                dest.write_all(body)?;
                dest.write_all(self.reset)?;
                dest.write_all(delimiter)?;
            } else {
                dest.write_all(piece)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_colors_never_split_crlf() {
        let input = b"a\r\n\r\nb\rc\n";
        for color in [false, true] {
            let style = Style::new(1, Some(b"job"), color, false);
            let mut expected = Vec::new();
            for (body, end) in [("a", "\r\n"), ("", "\r\n"), ("b", "\r"), ("c", "\n")] {
                expected.extend_from_slice(style.color);
                expected.extend_from_slice(b"job\t");
                expected.extend_from_slice(body.as_bytes());
                expected.extend_from_slice(style.reset);
                expected.extend_from_slice(end.as_bytes());
            }
            for split in 0..=input.len() {
                let mut out = vec![];
                let mut last = None;
                for data in [&input[..split], &input[split..]] {
                    style.write(&mut out, data, &mut last).unwrap();
                }
                assert_eq!(out, expected, "color={color}, split={split}");
            }
        }
    }

    #[test]
    fn gnu_colors_and_split_lines() {
        let style = Style::new(1, Some(b"arg"), true, false);
        let mut out = vec![];
        let mut last = None;
        for data in [b"abc".as_slice(), b"def\r", b"x\n"] {
            style.write(&mut out, data, &mut last).unwrap();
        }
        assert_eq!(out, b"\x1b[48;5;178;38;5;000m\x1b[Karg\tabcdef\x1b[m\r\x1b[48;5;178;38;5;000m\x1b[Karg\tx\x1b[m\n");
        assert_eq!(
            Style::new(2, None, true, false).color,
            b"\x1b[48;5;039;38;5;231m\x1b[K"
        );
    }
}
