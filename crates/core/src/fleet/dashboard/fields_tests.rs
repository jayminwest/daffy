//! The field -> primitive map against the spec tables, and the rows of
//! "Definition fields".

use std::collections::BTreeMap;
use std::path::Path;

use super::*;

fn spec(file: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec");
    std::fs::read_to_string(dir.join(file)).unwrap()
}

/// The table rows of the section whose heading is `heading`: the field
/// in the first cell, and the second cell.
fn table(text: &str, heading: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with('#') {
            inside = line.trim_start_matches('#').trim() == heading;
            continue;
        }
        let Some(row) = line.strip_prefix("| `").filter(|_| inside) else { continue };
        let Some((field, rest)) = row.split_once('`') else { continue };
        let second = rest.trim_start_matches(" |").split('|').next().unwrap_or("").trim();
        out.push((field.to_owned(), second.to_owned()));
    }
    out
}

#[test]
fn every_field_of_the_fields_table_has_exactly_one_primitive_and_the_map_no_other() {
    let fields: Vec<String> =
        table(&spec("agentd/definition.md"), "Fields").into_iter().map(|(f, _)| f).collect();
    assert!(fields.len() > 80, "found only {} fields: is the spec dir right?", fields.len());
    let none: Vec<&String> = fields.iter().filter(|f| primitive_of(f).is_none()).collect();
    assert!(none.is_empty(), "fields with no primitive: {none:?}");
    let map: Vec<&str> = MAP.iter().map(|(f, ..)| *f).collect();
    assert_eq!(map, fields, "the map and agentd/definition.md \"Fields\" differ");
}

#[test]
fn each_row_has_the_owner_of_the_fields_table_as_text() {
    let mut owners = Vec::new();
    let mut inside = false;
    for line in spec("agentd/definition.md").lines() {
        if line.starts_with('#') {
            inside = line.trim_start_matches('#').trim() == "Fields";
        } else if inside && line.starts_with("| `") {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            owners.push((cells[1].replace('`', ""), cells[4].replace('`', "")));
        }
    }
    let map: Vec<(String, String)> =
        MAP.iter().map(|(f, _, o)| ((*f).to_owned(), (*o).to_owned())).collect();
    assert_eq!(map, owners, "the owners and agentd/definition.md \"Fields\" differ");
}

#[test]
fn the_map_is_the_table_of_dashboard_md() {
    let rows = table(&spec("fleetd/dashboard.md"), "Definition fields");
    let spec: BTreeMap<String, String> = rows.into_iter().collect();
    let map: BTreeMap<String, String> =
        MAP.iter().map(|(f, p, _)| ((*f).to_owned(), p.title().to_owned())).collect();
    assert_eq!(map, spec, "the map and fleetd/dashboard.md \"Definition fields\" differ");
}

#[test]
fn a_concrete_name_has_the_primitive_of_its_pattern_row() {
    assert_eq!(primitive_of("hooks.pre_step"), Some(Primitive::Harness));
    assert_eq!(primitive_of("channels.agent.allow_from"), Some(Primitive::Trigger));
    assert_eq!(primitive_of("channels.agent.token"), Some(Primitive::Trigger));
    assert_eq!(primitive_of("compaction.compact_at"), Some(Primitive::Context));
    assert_eq!(primitive_of("children.models"), Some(Primitive::Model));
    assert_eq!(primitive_of("children.worktree"), Some(Primitive::Harness));
    assert_eq!(primitive_of("hooks.pre_stop"), None);
    assert_eq!(primitive_of("channels.cli.allow_from"), None);
    assert_eq!(primitive_of("nope"), None);
}

const RUNNING: &str = "version = 3\nname = \"pm\"\nidentity = \"i\"\nmodel = \"m\"\n\
    provider.upstream = \"x\"\nmax_tokens = 2000\nchannels.enabled = [\"agent\"]\n\
    channels.agent.allow_from = [\"operator\"]\noperator.address = \"agent:pm\"\n";

fn row<'a>(rows: &'a [FieldRow], field: &str) -> &'a FieldRow {
    rows.iter().find(|r| r.field == field).unwrap_or_else(|| panic!("no row {field}: {rows:#?}"))
}

#[test]
fn a_row_is_the_running_value_with_its_default_flag_and_a_differing_saved_value() {
    let latest = RUNNING.replace("version = 3", "version = 4").replace("\"m\"", "\"m2\"");
    let rows = fields(RUNNING, Some((4, &latest)), Primitive::Model);
    assert!(rows.iter().all(|r| primitive_of(&r.field) == Some(Primitive::Model)));
    let model = row(&rows, "model");
    assert_eq!(model.value.as_deref(), Some("\"m\""));
    assert!(!model.default);
    assert_eq!(model.latest, Some((4, Some("\"m2\"".to_owned()))));
    assert_eq!(model.owner, "core/context.md");
    // The owner cell `fleetd/model-proxy.md (M3)` shows its path only.
    assert_eq!(row(&rows, "limits.daily_cost").owner, "fleetd/model-proxy.md");
    let max = row(&rows, "max_tokens");
    assert_eq!((max.value.as_deref(), max.default, &max.latest), (Some("2000"), false, &None));
    let ttl = row(&rows, "cache_ttl");
    assert!(ttl.default && ttl.value.is_some() && ttl.latest.is_none(), "{ttl:?}");
    let thinking = row(&rows, "thinking");
    assert_eq!((thinking.value.as_deref(), thinking.default), (None, true));
}

#[test]
fn a_pattern_row_is_one_row_per_table_or_the_pattern_with_none() {
    let trigger = fields(RUNNING, None, Primitive::Trigger);
    let allow = row(&trigger, "channels.agent.allow_from");
    assert_eq!(allow.value.as_deref(), Some("[\"operator\"]"));
    assert!(!trigger.iter().any(|r| r.field == "channels.<family>.allow_from"));
    let other = row(&trigger, "channels.<family>.*");
    assert_eq!((other.value.as_deref(), other.default), (None, true));
    let harness = fields(RUNNING, None, Primitive::Harness);
    assert_eq!(row(&harness, "hooks.<point>").value, None);
    assert_eq!(row(&harness, "version").value.as_deref(), Some("3"));
}

#[test]
fn every_field_is_on_exactly_one_page() {
    let mut seen: BTreeMap<String, Primitive> = BTreeMap::new();
    for p in Primitive::ALL {
        for r in fields(RUNNING, None, p) {
            assert_eq!(seen.insert(r.field.clone(), p), None, "{} is on two pages", r.field);
        }
    }
    assert_eq!(seen.len(), MAP.len());
    assert_eq!(fields("not toml", None, Primitive::Model), []);
}
