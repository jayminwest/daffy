//! fleetd's own feature: the tables of `fleetd/supervision.md`, "Data"
//! (`fleet_events`, `fleet_state`, `holds`, `commands`; their ops come
//! with supervision) and the socket op `version`.

use daffy_core::fleet::BASE;
use serde_json::json;

use crate::{BINARY, Feature, Fleet, Parts, no_recover};

pub const FEATURE: Feature = Feature { schema: BASE, recover: no_recover, mount };

fn mount(_: &Fleet) -> Parts {
    Parts::new().op("version", |_| async { Ok(json!({ "binary": BINARY })) })
}
