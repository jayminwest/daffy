//! A run's own log lines on its page (`fleetd/procedures.md`, "Tables":
//! `run_logs`): the newest [`SHOWN`], oldest first, each with its time,
//! pass, the calls answered and its stream; `err` lines in red, the cut
//! marker in bold red. The run page's stream sends the block again. `daffy proc logs <id>` gives every line.

use daffy_core::fleet::procedures::logs::{self, CUT, LogRow};
use daffy_core::timefmt::{self, Zone};
use rusqlite::Connection;

use crate::features::dashboard::ui::Html;
use crate::features::dashboard::ui::log::{LineTone, TextBlock};
use crate::features::dashboard::ui::notice::{Line, Look, para};

/// How many lines the page shows.
pub(super) const SHOWN: usize = 500;

/// `run`'s lines as the page's `run-logs` block; a note without the
/// `run_logs` table.
pub(super) fn block(db: &Connection, run: u64) -> Html {
    if let Ok(rows) = logs::tail(db, run, SHOWN) {
        return render(run, &rows);
    }
    let line = Line::new().text("This fleet keeps no run log lines.");
    para(Some("run-logs"), Look::Hint, &line)
}

fn render(run: u64, rows: &[LogRow]) -> Html {
    let zone = Zone::utc();
    let mut block =
        TextBlock::new("run-logs", "TIME      PASS CALLS  STREAM  LINE").empty("No lines yet.");
    if rows.first().is_some_and(|r| r.seq > 1) {
        block = block.aside(&format!("Earlier lines: daffy proc logs {run}"));
    }
    for r in rows {
        let tone = if r.line == CUT {
            LineTone::RedBold
        } else if r.stream == "err" {
            LineTone::Red
        } else {
            LineTone::Plain
        };
        let text = format!(
            "{}  {:<4} {:<5}  {:<6}  {}",
            timefmt::clock_secs(r.ts, &zone),
            r.pass,
            r.after,
            r.stream,
            r.line
        );
        block =
            block.line(&format!("line-{}", r.seq), &timefmt::absolute(r.ts, &zone), tone, &text);
    }
    block.render()
}
