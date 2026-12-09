//! [`FieldError`]: one problem with one definition field, printed as one line.

use std::fmt;

use serde::{Deserialize, Serialize};

/// One problem with one field. Prints as
/// `<field> = <value>: <problem>. Valid: <valid>.`; the value and valid
/// parts are left out when they are `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldError {
    /// Dotted name, for example `tools.bash.timeout`.
    pub field: String,
    /// The value as written (TOML form).
    pub value: Option<String>,
    /// What is wrong.
    pub problem: String,
    /// The valid values or an example. For an unknown field: up to 3 close names.
    pub valid: Option<String>,
}

impl FieldError {
    pub(crate) fn new(
        field: &str,
        value: Option<&toml::Value>,
        problem: impl Into<String>,
        valid: Option<String>,
    ) -> Self {
        Self { field: field.to_owned(), value: value.map(written), problem: problem.into(), valid }
    }

    /// The error for text that is not TOML.
    pub(crate) fn toml(text: &str, e: &toml::de::Error) -> Self {
        let start = e.span().map_or(0, |s| s.start.min(text.len()));
        let line = 1 + text.get(..start).unwrap_or(text).matches('\n').count();
        let message = e.message().trim_end_matches('.').to_owned();
        Self {
            field: "definition.toml".into(),
            value: None,
            problem: format!("line {line} is not valid TOML: {message}"),
            valid: Some("TOML, for example name = \"pm\"".into()),
        }
    }
}

/// The value as written in the file: strings quoted, tables inline.
pub(crate) fn written(v: &toml::Value) -> String {
    match v {
        toml::Value::Table(t) => {
            let parts: Vec<String> =
                t.iter().map(|(k, v)| format!("{k} = {}", written(v))).collect();
            format!("{{ {} }}", parts.join(", "))
        }
        other => other.to_string(),
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.field)?;
        if let Some(value) = &self.value {
            write!(f, " = {value}")?;
        }
        write!(f, ": {}.", self.problem)?;
        if let Some(valid) = &self.valid {
            write!(f, " Valid: {valid}.")?;
        }
        Ok(())
    }
}

impl std::error::Error for FieldError {}

/// Every error, one line each.
#[must_use]
pub fn render(errors: &[FieldError]) -> String {
    let mut out = String::new();
    for e in errors {
        out.push_str(&e.to_string());
        out.push('\n');
    }
    out
}

impl From<Vec<FieldError>> for crate::Error {
    fn from(errors: Vec<FieldError>) -> Self {
        Self::Invalid {
            message: format!("the definition is not valid:\n{}", render(&errors).trim_end()),
            hint: Some("fix each field above, then load the definition again".into()),
        }
    }
}
