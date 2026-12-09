//! Tests that read the spec files: every "Config" table field is a row in
//! `agentd/definition.md`, "Fields", and that table is this module's schema.

use std::path::{Path, PathBuf};

use super::field_names;

fn spec_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec")
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            markdown_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "md") {
            out.push(p);
        }
    }
}

/// The first-column names of the table rows in section `## <heading>` or `### <heading>`.
fn table_fields(text: &str, heading: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with('#') {
            let title = line.trim_start_matches('#').trim();
            inside = title == heading;
            continue;
        }
        let Some(row) = line.strip_prefix("| `") else { continue };
        if inside && let Some(end) = row.find('`') {
            out.push(row[..end].to_owned());
        }
    }
    out
}

#[test]
fn every_config_field_of_every_spec_file_is_in_fields() {
    let mut files = Vec::new();
    markdown_files(&spec_dir(), &mut files);
    let mut seen = 0;
    let mut missing = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        for field in table_fields(&text, "Config") {
            seen += 1;
            if !field_names().contains(&field.as_str()) {
                missing.push(format!("{}: {field}", path.display()));
            }
        }
    }
    assert!(seen > 50, "found only {seen} Config fields: is the spec dir right?");
    assert!(missing.is_empty(), "Config fields missing from Fields: {missing:#?}");
}

#[test]
fn the_fields_table_is_the_schema() {
    let text = std::fs::read_to_string(spec_dir().join("agentd/definition.md")).unwrap();
    let rows = table_fields(&text, "Fields");
    assert_eq!(rows, field_names(), "agentd/definition.md \"Fields\" and schema.rs FIELDS differ");
}
