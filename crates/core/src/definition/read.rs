//! Typed reads of single fields. A wrong type or unit records a
//! [`FieldError`] and returns the default, so one pass finds every problem.

use std::time::Duration;

use toml::Value;

use super::FieldError;
use crate::units::{self, Percent, Size, UnitError, Usd};

/// Reads typed values from one TOML table, by dotted name or from a value.
pub(super) struct Reader<'a> {
    pub root: &'a toml::Table,
    pub errors: &'a mut Vec<FieldError>,
}

impl Reader<'_> {
    /// The value at a dotted name, if every table on the way exists.
    pub fn get(&self, name: &str) -> Option<&Value> {
        let mut parts = name.split('.');
        let mut v = self.root.get(parts.next()?)?;
        for p in parts {
            v = v.as_table()?.get(p)?;
        }
        Some(v)
    }

    pub fn fail(&mut self, name: &str, v: Option<&Value>, problem: &str, valid: impl Into<String>) {
        self.errors.push(FieldError::new(name, v, problem, Some(valid.into())));
    }

    /// A string. `example` is the valid text shown on a wrong type.
    pub fn string_in(&mut self, name: &str, v: &Value, example: &str) -> Option<String> {
        if let Some(s) = v.as_str() {
            return Some(s.to_owned());
        }
        self.fail(name, Some(v), "must be a string", example);
        None
    }

    pub fn string(&mut self, name: &str, default: &str, example: &str) -> String {
        self.opt_string(name, example).unwrap_or_else(|| default.to_owned())
    }

    pub fn opt_string(&mut self, name: &str, example: &str) -> Option<String> {
        let v = self.get(name)?.clone();
        self.string_in(name, &v, example)
    }

    /// A string that must be set and not empty.
    pub fn required(&mut self, name: &str, example: &str) -> String {
        match self.opt_string(name, example) {
            Some(s) if !s.trim().is_empty() => s,
            Some(_) => {
                let v = self.get(name).cloned();
                self.fail(name, v.as_ref(), "must not be empty", example);
                String::new()
            }
            None => {
                if self.get(name).is_none() {
                    self.fail(name, None, "is required and not set", example);
                }
                String::new()
            }
        }
    }

    /// An integer from 0 to the maximum of `T`.
    pub fn int<T: TryFrom<i64> + Into<u64>>(&mut self, name: &str, default: T) -> T {
        self.opt_int(name).unwrap_or(default)
    }

    pub fn opt_int<T: TryFrom<i64> + Into<u64>>(&mut self, name: &str) -> Option<T> {
        let v = self.get(name)?.clone();
        self.int_in(name, &v)
    }

    pub fn int_in<T: TryFrom<i64> + Into<u64>>(&mut self, name: &str, v: &Value) -> Option<T> {
        if let Some(n) = v.as_integer().and_then(|n| T::try_from(n).ok()) {
            return Some(n);
        }
        let max = max_of::<T>();
        self.fail(name, Some(v), "must be a whole number", format!("0 to {max}"));
        None
    }

    pub fn bool(&mut self, name: &str, default: bool) -> bool {
        let Some(v) = self.get(name).cloned() else { return default };
        v.as_bool().unwrap_or_else(|| {
            self.fail(name, Some(&v), "must be true or false", "true, false");
            default
        })
    }

    /// A list of strings.
    pub fn list(&mut self, name: &str, default: &[&str], example: &str) -> Vec<String> {
        let Some(v) = self.get(name).cloned() else {
            return default.iter().map(|s| (*s).to_owned()).collect();
        };
        self.list_in(name, &v, example).unwrap_or_default()
    }

    pub fn list_in(&mut self, name: &str, v: &Value, example: &str) -> Option<Vec<String>> {
        let items: Option<Vec<String>> =
            v.as_array().and_then(|a| a.iter().map(|i| i.as_str().map(str::to_owned)).collect());
        if items.is_none() {
            self.fail(name, Some(v), "must be a list of strings", example);
        }
        items
    }

    pub fn duration(&mut self, name: &str, default: Duration) -> Duration {
        let Some(v) = self.get(name).cloned() else { return default };
        self.duration_in(name, &v).unwrap_or(default)
    }

    /// A duration, or `"off"` (also the default) for none.
    pub fn opt_duration(&mut self, name: &str) -> Option<Duration> {
        let v = self.get(name).cloned()?;
        if v.as_str() == Some("off") {
            return None;
        }
        self.duration_in(name, &v)
    }

    pub fn duration_in(&mut self, name: &str, v: &Value) -> Option<Duration> {
        match v {
            Value::String(s) => self.unit(name, v, units::parse_duration(s)),
            _ => self.no_unit(name, v, "duration", |n| format!("\"{n}s\"")),
        }
    }

    pub fn size(&mut self, name: &str, default: Size) -> Size {
        let Some(v) = self.get(name).cloned() else { return default };
        let size = match &v {
            Value::Integer(n) => u64::try_from(*n).ok().map(Size).or_else(|| {
                self.fail(name, Some(&v), "must not be negative", "51200 or \"50KB\"");
                None
            }),
            Value::String(s) => self.unit(name, &v, Size::parse(s)),
            _ => self.no_unit(name, &v, "size", |n| format!("{n} or \"{n}KB\"")),
        };
        size.unwrap_or(default)
    }

    pub fn percent(&mut self, name: &str, default: Percent) -> Percent {
        let Some(v) = self.get(name).cloned() else { return default };
        let pct = match &v {
            Value::String(s) => self.unit(name, &v, Percent::parse(s)),
            _ => self.no_unit(name, &v, "percent", |n| format!("\"{n}%\"")),
        };
        pct.unwrap_or(default)
    }

    pub fn opt_usd(&mut self, name: &str) -> Option<Usd> {
        let v = self.get(name).cloned()?;
        match &v {
            Value::String(s) => self.unit(name, &v, Usd::parse(s)),
            _ => self.no_unit(name, &v, "USD amount as a string", |n| format!("\"{n}\"")),
        }
    }

    /// Records a unit parse error. A string of digits only gets an example built from it.
    fn unit<T>(&mut self, name: &str, v: &Value, r: Result<T, UnitError>) -> Option<T> {
        match r {
            Ok(t) => Some(t),
            Err(e)
                if e.kind != "usd"
                    && !e.value.is_empty()
                    && e.value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                let n = e.value.clone();
                let valid = match e.kind {
                    "duration" => format!("\"{n}s\""),
                    "size" => format!("{n} or \"{n}KB\""),
                    _ => format!("\"{n}%\""),
                };
                self.fail(name, Some(v), &format!("a {} needs a unit", e.kind), valid);
                None
            }
            Err(e) => {
                self.fail(name, Some(v), &format!("not a {}: {}", e.kind, e.reason), e.example);
                None
            }
        }
    }

    /// Records a value of the wrong TOML type; an integer gets an example with a unit.
    fn no_unit<T>(
        &mut self,
        name: &str,
        v: &Value,
        kind: &str,
        example: impl Fn(i64) -> String,
    ) -> Option<T> {
        let (problem, valid) = match v.as_integer() {
            Some(n) => (format!("a {kind} needs a unit"), example(n)),
            None => (format!("must be a {kind}"), example(10)),
        };
        self.fail(name, Some(v), &problem, valid);
        None
    }
}

fn max_of<T: TryFrom<i64> + Into<u64>>() -> u64 {
    // The largest n with T::try_from(n) ok, found by halving down from i64::MAX.
    let mut hi = i64::MAX;
    while T::try_from(hi).is_err() {
        hi >>= 1;
    }
    u64::try_from(hi).unwrap_or(0)
}
