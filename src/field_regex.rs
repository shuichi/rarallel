//! Keep the linear-time byte engine for ordinary patterns. Only expressions
//! such as lookaround and backreferences need the bounded backtracking VM.
use anyhow::Result;
use fancy_regex::BytesMode;
use regex::bytes::{Regex, RegexBuilder};

#[derive(Clone, Debug)]
pub enum FieldRegex {
    Simple(Regex),
    Fancy(fancy_regex::Regex),
}

impl FieldRegex {
    pub fn new(pattern: &str, unicode: bool) -> Result<Self> {
        if let Ok(re) = RegexBuilder::new(pattern).unicode(unicode).build() {
            return Ok(Self::Simple(re));
        }
        // Lookbehind must also work when an earlier column contains invalid
        // UTF-8. The VM needs byte-by-byte advancement in that case.
        Ok(Self::Fancy(
            fancy_regex::RegexBuilder::new(pattern)
                .bytes_mode(BytesMode::Ascii)
                .backtrack_limit(1_000_000)
                .build()?,
        ))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Simple(re) => re.as_str(),
            Self::Fancy(re) => re.as_str(),
        }
    }

    // None means the pattern did not match. A missing capture of a matching
    // pattern expands to the empty string without a warning.
    pub fn capture<'a>(&self, input: &'a [u8], group: usize) -> Result<Option<&'a [u8]>> {
        let range = match self {
            Self::Simple(re) => re.captures(input).map(|c| c.get(group).map(|m| m.range())),
            Self::Fancy(re) => re.captures(input)?.map(|c| c.get(group).map(|m| m.range())),
        };
        Ok(range.map(|r| &input[r.unwrap_or_default()]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_mode_backreferences_and_missing_groups() {
        let re = FieldRegex::new(r"(?<=:)(.)\1", false).unwrap();
        assert_eq!(re.capture(b":\xff\xff", 1).unwrap(), Some(&b"\xff"[..]));
        assert_eq!(re.capture(b":aa", 2).unwrap(), Some(&b""[..]));
        assert_eq!(re.capture(b":ab", 1).unwrap(), None);
    }
}
