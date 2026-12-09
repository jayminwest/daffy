//! `daffy proc logs` (`fleetd/procedures.md`, "Commands"): a run's console
//! lines through fleetd's `proc_logs`, each `<HH:MM:SS>  p<pass>  <line>`
//! in UTC. `--follow` asks again until the run has ended and every line
//! is out; with `--json` it is a stream, one line object per line.

use std::time::Duration;

use daffy_core::Timestamp;
use daffy_core::timefmt::{self, Zone};
use serde_json::{Value, json};

use crate::def::str_of;
use crate::fleet::FleetClient;
use crate::output::{Ctx, Output};

/// How often `--follow` asks for new lines.
const POLL: Duration = Duration::from_millis(500);

fn line(l: &Value) -> String {
    let ts = Timestamp(l["ts"].as_i64().unwrap_or_default());
    format!("{}  p{}  {}", timefmt::clock_secs(ts, &Zone::utc()), l["pass"], str_of(l, "line"))
}

/// The lines of `run`; with `follow`, printed as they come until it ends.
pub fn logs(
    fleet: &FleetClient,
    run: u64,
    follow: bool,
    ctx: &mut Ctx<'_>,
) -> anyhow::Result<Option<Output>> {
    let mut after = 0;
    let mut all = Vec::new();
    loop {
        let v = fleet.call("proc_logs", json!({ "run": run, "after": after }))?;
        let lines = v["lines"].as_array().cloned().unwrap_or_default();
        after = v["next"].as_u64().unwrap_or(after);
        let more = v["more"] == json!(true);
        if follow {
            for l in &lines {
                if ctx.json {
                    ctx.write_json(l)?;
                } else {
                    writeln!(ctx.out, "{}", line(l))?;
                }
            }
            ctx.out.flush()?;
        } else {
            all.extend(lines);
        }
        if more {
            continue;
        }
        if !follow || v["ended"] == json!(true) {
            break;
        }
        std::thread::sleep(POLL);
    }
    if follow {
        return Ok(None);
    }
    let human = all.iter().map(line).collect::<Vec<_>>().join("\n");
    Ok(Some(Output::new(json!({ "run": run, "lines": all }), human)))
}
