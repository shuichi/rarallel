//! A small declarative subset of --filter. Parse before substituting so
//! arguments never become operators, regex patterns, or executable code.
use crate::{cli::Options, field_regex::FieldRegex, model::Job, raw, template};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{cmp::Ordering, ffi::OsString, sync::OnceLock};

#[derive(Debug)]
struct Operand {
    pattern: OsString,
    quoted: bool,
}

#[derive(Debug)]
pub struct Predicate {
    left: Operand,
    modulus: Option<i64>,
    operator: String,
    right: Operand,
    regex: Option<FieldRegex>,
}
impl Predicate {
    pub fn parse(text: &str) -> Result<Self> {
        static SYNTAX: OnceLock<Regex> = OnceLock::new();
        let syntax = SYNTAX.get_or_init(|| {
            let operand = concat!(
                r#"'[^']*'|"[^"]*"|\{[^{}]*\}|"#,
                r"[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?"
            );
            let op = "==|!=|<=|>=|<|>|eq|ne|le|ge|lt|gt|=~|!~";
            Regex::new(&format!(
                r"^\s*({operand})(?:\s*%\s*([+-]?[0-9]+))?(?:\s*({op})\s*({operand}|/.*/i?))?\s*$"
            ))
            .unwrap()
        });
        let cap = syntax
            .captures(text)
            .context("unsupported --filter expression (arbitrary Perl is disabled)")?;
        let operand = |word: &str| -> Result<Operand> {
            let inner = if word.starts_with(['\'', '"']) {
                &word[1..word.len() - 1]
            } else {
                word
            };
            template::validate_pattern(inner.as_ref())?;
            Ok(Operand {
                pattern: inner.into(),
                quoted: word != inner,
            })
        };
        let modulus = cap
            .get(2)
            .map(|n| {
                let text = n.as_str();
                i64::from_str_radix(text, template::integer_radix(text))
            })
            .transpose()?;
        ensure!(modulus != Some(0), "--filter cannot divide by zero");
        let operator = cap.get(3).map_or("", |op| op.as_str());
        let right = cap.get(4).map_or("", |v| v.as_str());
        let regex = if matches!(operator, "=~" | "!~") {
            let pattern = right
                .strip_prefix('/')
                .and_then(|r| r.rsplit_once('/'))
                .context("expected /regex/ in --filter")?;
            let prefix = if pattern.1 == "i" { "(?i)" } else { "" };
            Some(FieldRegex::new(&format!("{prefix}{}", pattern.0), false)?)
        } else {
            None
        };
        Ok(Self {
            left: operand(&cap[1])?,
            modulus,
            operator: operator.into(),
            right: operand(right)?,
            regex,
        })
    }
    pub(crate) fn operands(&self) -> impl Iterator<Item = &OsString> {
        std::iter::once(&self.left.pattern)
            .chain(self.regex.is_none().then_some(&self.right.pattern))
    }

    pub fn matches(&self, o: &Options, job: &Job, slot: usize) -> Result<bool> {
        let numeric = matches!(
            self.operator.as_str(),
            "==" | "!=" | "<=" | ">=" | "<" | ">"
        );
        let expand = |word: &Operand, stringify: bool| -> Result<Option<Vec<u8>>> {
            let value = raw(&template::expand(
                &o.template,
                job,
                slot,
                &Default::default(),
                &word.pattern,
            )?);
            if word.quoted {
                return Ok(Some(value));
            }
            let Ok(text) = std::str::from_utf8(value.trim_ascii()) else {
                return Ok(Some(value));
            };
            if template::integer_radix(text) == 8 {
                return Ok(i128::from_str_radix(text, 8)
                    .ok()
                    .map(|n| n.to_string().into_bytes()));
            }
            // For string comparisons, regexes and truth tests a bare 2e0
            // becomes "2". Numeric comparisons retain the full precision.
            if stringify {
                if let Ok(n) = text.parse::<i128>() {
                    return Ok(Some(n.to_string().into_bytes()));
                }
                if let Ok(n) = text.parse::<f64>()
                    && n.is_finite()
                {
                    return Ok(Some(template::number_string(n).into_bytes()));
                }
            }
            Ok(Some(value))
        };
        let Some(mut left) = expand(&self.left, !numeric && self.modulus.is_none())? else {
            return Ok(false);
        };
        if let Some(divisor) = self.modulus {
            let text = String::from_utf8_lossy(&left);
            let text = text.trim();
            let n = text
                .parse::<i128>()
                .unwrap_or_else(|_| number(text) as i128);
            let d = i128::from(divisor);
            // Perl's remainder has the sign of the divisor. Handle MIN % -1.
            let r = n.checked_rem_euclid(d).unwrap_or(0);
            let r = if d < 0 && r != 0 { r + d } else { r };
            left = r.to_string().into_bytes();
        }
        if let Some(regex) = &self.regex {
            return Ok(regex.capture(&left, 0)?.is_some() == (self.operator == "=~"));
        }
        let Some(right) = expand(&self.right, !numeric)? else {
            return Ok(false);
        };
        let compare = || {
            let a = String::from_utf8_lossy(&left);
            let b = String::from_utf8_lossy(&right);
            let (a, b) = (a.trim(), b.trim());
            match (a.parse::<i128>(), b.parse::<i128>()) {
                (Ok(a), Ok(b)) => Some(a.cmp(&b)),
                _ => number(a).partial_cmp(&number(b)),
            }
        };
        Ok(match self.operator.as_str() {
            "" => !left.is_empty() && left != b"0",
            "eq" => left == right,
            "ne" => left != right,
            "lt" => left < right,
            "le" => left <= right,
            "gt" => left > right,
            "ge" => left >= right,
            "==" => compare() == Some(Ordering::Equal),
            "!=" => compare() != Some(Ordering::Equal),
            "<" => compare() == Some(Ordering::Less),
            "<=" => compare().is_some_and(Ordering::is_le),
            ">" => compare() == Some(Ordering::Greater),
            ">=" => compare().is_some_and(Ordering::is_ge),
            _ => unreachable!(),
        })
    }
}

fn number(word: &str) -> f64 {
    word.parse().unwrap_or(0.)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_comparisons_but_not_code() {
        for expression in [
            "{} % 2 == 0",
            r#""{1}" eq "abc""#,
            "'{}' =~ /^a/i",
            "{#} > 1",
        ] {
            Predicate::parse(expression).unwrap();
        }
        for expression in [
            "{} % 0",
            "{} == 2e-",
            "{} > +.",
            "{} > 1e0; exit 1",
            "{= $_ =}",
            "system(1)",
            "{}; exit 1",
        ] {
            assert!(Predicate::parse(expression).is_err());
        }
    }
}
