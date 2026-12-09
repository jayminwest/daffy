//! Definition value formats (`agentd/definition.md`, "Format"): durations
//! (`"1h30m"`), sizes (`51200`, `"50KB"`, 1 KB = 1024 bytes), percents
//! (`"10%"`) and USD amounts (`"12.50"`). A value with no unit where the type needs one is an error that
//! shows the value and an example with a unit.

use std::fmt::{self, Write as _};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

const DURATION_UNITS: [(&str, u64); 5] =
    [("d", 86_400_000), ("h", 3_600_000), ("m", 60_000), ("s", 1_000), ("ms", 1)];
const SIZE_UNITS: [(&str, u64); 3] = [("KB", 1 << 10), ("MB", 1 << 20), ("GB", 1 << 30)];

/// Why a definition value did not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} {value:?}: {reason}. Example: {example}")]
pub struct UnitError {
    /// `duration`, `size`, `percent` or `usd`.
    pub kind: &'static str,
    /// The rejected input.
    pub value: String,
    /// What is wrong with it.
    pub reason: String,
    /// A valid value of the same kind.
    pub example: &'static str,
}

impl From<UnitError> for crate::Error {
    fn from(e: UnitError) -> Self {
        let hint = format!("use a value like {}", e.example);
        Self::Invalid { message: e.to_string(), hint: Some(hint) }
    }
}

fn err(kind: &'static str, value: &str, reason: impl Into<String>) -> UnitError {
    let example = match kind {
        "duration" => "\"10s\" or \"1h30m\"",
        "size" => "51200 or \"50KB\"",
        "usd" => "\"5\" or \"12.50\"",
        _ => "\"10%\"",
    };
    UnitError { kind, value: value.to_owned(), reason: reason.into(), example }
}

/// Splits `s` into (integer, unit) pairs: `"1h30m"` gives `[(1, "h"), (30, "m")]`.
fn pairs<'a>(kind: &'static str, s: &'a str) -> Result<Vec<(u64, &'a str)>, UnitError> {
    if s.is_empty() {
        return Err(err(kind, s, "empty"));
    }
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        if digits == 0 {
            return Err(err(kind, s, "want an integer before each unit"));
        }
        let n: u64 = rest[..digits].parse().map_err(|_| err(kind, s, "number too large"))?;
        rest = &rest[digits..];
        let unit_len = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
        if unit_len == 0 {
            return Err(err(kind, s, "no unit"));
        }
        out.push((n, &rest[..unit_len]));
        rest = &rest[unit_len..];
    }
    Ok(out)
}

fn scale(kind: &'static str, s: &str, units: &[(&str, u64)]) -> Result<u64, UnitError> {
    let mut total: u64 = 0;
    for (n, unit) in pairs(kind, s)? {
        let Some(&(_, factor)) = units.iter().find(|(u, _)| *u == unit) else {
            let valid: Vec<&str> = units.iter().map(|(u, _)| *u).collect();
            return Err(err(
                kind,
                s,
                format!("unknown unit {unit:?}, use one of {}", valid.join(", ")),
            ));
        };
        total = n
            .checked_mul(factor)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(|| err(kind, s, "too large"))?;
    }
    Ok(total)
}

/// Parses a duration: integers with units `ms`, `s`, `m`, `h`, `d`, for example `"1h30m"`.
///
/// # Errors
///
/// [`UnitError`] when the value is empty, has no unit, an unknown unit or overflows.
pub fn parse_duration(s: &str) -> Result<Duration, UnitError> {
    scale("duration", s, &DURATION_UNITS).map(Duration::from_millis)
}

/// Formats a duration in the form [`parse_duration`] reads: `5_400_000` ms gives `"1h30m"`.
#[must_use]
pub fn format_duration(d: Duration) -> String {
    let mut ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    if ms == 0 {
        return "0s".into();
    }
    let mut out = String::new();
    for (unit, factor) in DURATION_UNITS {
        if ms >= factor {
            let _ = write!(out, "{}{unit}", ms / factor);
            ms %= factor;
        }
    }
    out
}

/// Serde adapter for a definition duration field: `#[serde(with = "units::duration")]`.
pub mod duration {
    use super::{
        Deserialize, Deserializer, Duration, Serializer, de, format_duration, parse_duration,
    };

    /// Writes the duration as a string like `"1h30m"`.
    ///
    /// # Errors
    ///
    /// Only the serializer's own errors.
    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format_duration(*d))
    }

    /// Reads a string like `"1h30m"`.
    ///
    /// # Errors
    ///
    /// When the value is not a string or does not parse.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        parse_duration(&String::deserialize(d)?).map_err(de::Error::custom)
    }
}

/// Writes an optional duration like [`duration`], and `None` as `"off"`.
///
/// # Errors
///
/// Only the serializer's own errors.
pub fn opt_duration<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => s.serialize_str(&format_duration(*d)),
        None => s.serialize_str("off"),
    }
}

/// A byte count. In a definition: integer bytes, or a string like `"50KB"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Size(pub u64);

impl Size {
    /// Parses a size string: an integer and `KB`, `MB` or `GB`.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the value is empty, has no unit, an unknown unit or overflows.
    pub fn parse(s: &str) -> Result<Self, UnitError> {
        if pairs("size", s)?.len() > 1 {
            return Err(err("size", s, "want one integer and one unit"));
        }
        scale("size", s, &SIZE_UNITS).map(Self)
    }

    /// The number of bytes.
    #[must_use]
    pub fn bytes(self) -> u64 {
        self.0
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for Size {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl de::Visitor<'_> for V {
            type Value = Size;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("integer bytes or a string like \"50KB\"")
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Size, E> {
                Ok(Size(n))
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Size, E> {
                u64::try_from(n)
                    .map(Size)
                    .map_err(|_| E::custom(err("size", &n.to_string(), "negative")))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Size, E> {
                Size::parse(s).map_err(E::custom)
            }
        }
        d.deserialize_any(V)
    }
}

/// A percentage from 0 to 100. In a definition: a string like `"10%"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Percent(pub u8);

impl Percent {
    /// Parses a percent string: an integer from 0 to 100 and `%`.
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the value has no `%`, is not an integer or is over 100.
    pub fn parse(s: &str) -> Result<Self, UnitError> {
        let Some(n) = s.strip_suffix('%') else {
            return Err(err("percent", s, "no unit"));
        };
        let n: u8 = n.parse().map_err(|_| err("percent", s, "want an integer from 0 to 100"))?;
        if n > 100 {
            return Err(err("percent", s, "over 100"));
        }
        Ok(Self(n))
    }

    /// The percentage, 0 to 100.
    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

impl fmt::Display for Percent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}%", self.0)
    }
}

impl Serialize for Percent {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Percent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl de::Visitor<'_> for V {
            type Value = Percent;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a string like \"10%\"")
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Percent, E> {
                Err(E::custom(err("percent", &n.to_string(), "no unit")))
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Percent, E> {
                Err(E::custom(err("percent", &n.to_string(), "no unit")))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Percent, E> {
                Percent::parse(s).map_err(E::custom)
            }
        }
        d.deserialize_any(V)
    }
}

/// An amount of US dollars, in millionths (`usage.cost` precision).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Usd(pub u64);

impl Usd {
    /// Parses a USD string: digits, then at most 2 decimals (`"5"`, `"12.50"`).
    ///
    /// # Errors
    ///
    /// [`UnitError`] when the value is not that form.
    pub fn parse(s: &str) -> Result<Self, UnitError> {
        let bad = || err("usd", s, "want dollars with at most 2 decimals");
        let (whole, cents) = s.split_once('.').unwrap_or((s, ""));
        let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty()
            || !digits(whole)
            || cents.len() > 2
            || !digits(cents)
            || s.ends_with('.')
        {
            return Err(bad());
        }
        let whole: u64 = whole.parse().map_err(|_| bad())?;
        let cents: u64 = format!("{cents:0<2}").parse().map_err(|_| bad())?;
        whole
            .checked_mul(1_000_000)
            .and_then(|w| w.checked_add(cents * 10_000))
            .map(Self)
            .ok_or_else(bad)
    }
}

impl fmt::Display for Usd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:02}", self.0 / 1_000_000, self.0 % 1_000_000 / 10_000)
    }
}

impl Serialize for Usd {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

#[cfg(test)]
#[path = "units_tests.rs"]
mod tests;
