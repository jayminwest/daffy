//! Stat tiles (`fleetd/dashboard-design.md`, "Components"): a summary as
//! a row of tiles, each one number with its mark. A tile is its label, its
//! value (16 px) and under it a meter (its limit one gray line under it), a
//! segmented bar or one gray line; an action of the number (a form) is
//! closed in `details` until asked for. Each tile's number has the `id` a live patch replaces it by, and
//! its action its own `id`, so a patch of the number leaves an action
//! the operator has opened as it is.

use std::fmt::Write as _;

use super::Html;
use super::chart::parts::{bar, meter, share};
use super::chart::{Series, Unit};
use crate::html::escape;

/// The color of a tile's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::dashboard) enum Tone {
    Plain,
    /// Fine as it is: green (the kill switch off).
    Good,
    /// A delay that needs no operator: amber (an upstream down).
    Warn,
    /// Needs the operator: red, bold.
    Bad,
}

impl Tone {
    fn open(self) -> &'static str {
        match self {
            Self::Plain => "<b>",
            Self::Good => "<b class=\"grn\">",
            Self::Warn => "<b class=\"amb\">",
            Self::Bad => "<b class=\"redb\">",
        }
    }
}

/// What stands under a tile's value.
#[derive(Debug, Clone, PartialEq)]
pub(in crate::features::dashboard) enum Mark {
    /// The value against a limit: amber from 80% of it, red from 100%;
    /// `line`, the limit in words (`of $5.00 budget`), one gray line
    /// under it, so the meter reads without its form.
    Meter { v: f64, limit: f64, unit: Unit, line: String },
    /// A share where more is no warning (a cache hit rate), 0 to 1.
    Share(f64),
    /// The parts of the value as a segmented bar; `fallback`, a gray
    /// line, when fewer than two parts have a value.
    Bar { parts: Vec<Series>, unit: Unit, fallback: String },
    /// One gray line.
    Line(String),
}

/// An action of a tile's number: a form behind `details`, its summary
/// the verb (`set budget`), `form` a form's builders' markup.
#[derive(Debug, Clone, Copy)]
pub(in crate::features::dashboard) struct Action<'a> {
    pub id: &'static str,
    pub summary: &'a str,
    pub form: &'a Html,
    /// Open without being asked (the kill switch while it is on).
    pub open: bool,
}

/// One tile.
#[derive(Debug, Clone)]
pub(in crate::features::dashboard) struct Tile<'a> {
    id: &'static str,
    label: &'a str,
    value: String,
    tone: Tone,
    mark: Mark,
    action: Option<Action<'a>>,
}

impl<'a> Tile<'a> {
    /// The tile `label` with `value` and its mark; its number's `id`.
    pub fn new(id: &'static str, label: &'a str, value: impl Into<String>, mark: Mark) -> Self {
        Self { id, label, value: value.into(), tone: Tone::Plain, mark, action: None }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// The action of the number, a form behind `details`. A read-only
    /// operator has none: it is left out (`fleetd/auth.md`, "Writes").
    pub fn action(mut self, action: Action<'a>) -> Self {
        if super::limits::writes() {
            self.action = Some(action);
        }
        self
    }

    fn mark(&self) -> Html {
        let line = |s: &str| Html::trusted(format!("<span class=\"gray\">{}</span>", escape(s)));
        match &self.mark {
            Mark::Meter { v, limit, unit, line: l } => {
                meter(self.label, *v, *limit, *unit).then(&line(l))
            }
            Mark::Share(rate) => share(self.label, *rate),
            Mark::Bar { parts, unit, fallback } => {
                let b = bar(parts.clone(), *unit);
                if b.is_empty() { line(fallback) } else { b }
            }
            Mark::Line(s) => line(s),
        }
    }

    fn render(&self, out: &mut String) {
        let _ = write!(
            out,
            "<div class=\"tile\"><div id=\"{}\"><span>{}</span>{}{}</b>{}</div>",
            self.id,
            escape(self.label),
            self.tone.open(),
            escape(&self.value),
            self.mark()
        );
        if let Some(a) = self.action {
            let _ = write!(
                out,
                "<details id=\"{}\"{}><summary>{}</summary>{}</details>",
                a.id,
                if a.open { " open" } else { "" },
                escape(a.summary),
                a.form
            );
        }
        out.push_str("</div>\n");
    }
}

/// The row of tiles, named `label` for a screen reader.
pub(in crate::features::dashboard) fn tiles(label: &str, tiles: &[Tile<'_>]) -> Html {
    let mut out =
        format!("<div class=\"tiles\" role=\"group\" aria-label=\"{}\">\n", escape(label));
    for t in tiles {
        t.render(&mut out);
    }
    out.push_str("</div>\n");
    Html::trusted(out)
}

#[cfg(test)]
mod tests {
    use super::super::chart::Ent;
    use super::*;

    /// One tile as the row of tiles it is in.
    fn one(t: Tile<'_>) -> String {
        tiles("s", &[t]).into_string()
    }

    #[test]
    fn a_tile_is_its_label_its_value_and_one_mark_all_escaped() {
        let t = tiles(
            "Fleet <summary>",
            &[Tile::new("tile-x", "Calls <24h>", "3,904", Mark::Line("12k in <x>".into()))],
        );
        assert_eq!(
            t.as_str(),
            "<div class=\"tiles\" role=\"group\" aria-label=\"Fleet &lt;summary&gt;\">\n\
             <div class=\"tile\"><div id=\"tile-x\"><span>Calls &lt;24h&gt;</span><b>3,904</b>\
             <span class=\"gray\">12k in &lt;x&gt;</span></div></div>\n</div>\n"
        );
    }

    #[test]
    fn a_value_has_its_tone_and_an_action_is_closed_unless_asked_open() {
        let form = Html::text("<form>");
        let a = Action { id: "kill-form", summary: "turn on", form: &form, open: false };
        let off = tiles(
            "s",
            &[Tile::new("k", "Kill switch", "OFF", Mark::Line("ok".into()))
                .tone(Tone::Good)
                .action(a)],
        );
        assert!(off.as_str().contains("<b class=\"grn\">OFF</b>"), "{off}");
        assert!(off.as_str().contains(
            "<details id=\"kill-form\"><summary>turn on</summary>&lt;form&gt;</details>"
        ));
        let on = Action { open: true, summary: "turn off", ..a };
        let on = tiles(
            "s",
            &[Tile::new("k", "Kill switch", "ON", Mark::Line("x".into()))
                .tone(Tone::Bad)
                .action(on)],
        );
        assert!(on.as_str().contains("<b class=\"redb\">ON</b>"), "{on}");
        assert!(on.as_str().contains("<details id=\"kill-form\" open><summary>turn off</summary>"));
    }

    #[tokio::test]
    async fn a_read_only_operator_gets_no_action_behind_the_number() {
        use crate::features::dashboard::ui::limits::{Limits, scope};

        let form = Html::text("<form>");
        let a = Action { id: "kill-form", summary: "turn on", form: &form, open: false };
        let read_only = Limits::default().read_only(true);
        let off = Tile::new("k", "Kill switch", "OFF", Mark::Line("ok".into()));
        let html = scope(read_only, async { one(off.action(a)) }).await;
        assert!(!html.contains("<details") && !html.contains("turn on"), "{html}");
        assert!(html.contains("OFF"), "{html}");
        // An operator who may write still gets it.
        let html = one(Tile::new("k", "Kill switch", "OFF", Mark::Line("ok".into())).action(a));
        assert!(html.contains("<details id=\"kill-form\">"), "{html}");
    }

    #[test]
    fn a_meter_a_share_and_a_bar_stand_under_the_value_and_one_part_is_its_fallback() {
        let m = Mark::Meter { v: 0.9, limit: 1.0, unit: Unit::Usd, line: "of <$1.00>".into() };
        let cost = tiles("s", &[Tile::new("c", "Cost", "$0.90", m)]);
        assert!(
            cost.as_str().contains("<b>$0.90</b><svg class=\"plot meter\">")
                && cost.as_str().contains("class=\"mw\""),
            "{cost}"
        );
        assert!(
            cost.as_str().contains("</svg><span class=\"gray\">of &lt;$1.00&gt;</span></div>"),
            "the limit under the meter: {cost}"
        );
        let cache = tiles("s", &[Tile::new("h", "Cache hit", "95%", Mark::Share(0.95))]);
        assert!(
            cache.as_str().contains("class=\"blu\" width=\"95.00%\""),
            "a high rate is no warning: {cache}"
        );
        assert!(cache.as_str().contains("<title>Cache hit: 95%</title>"));
        let parts = vec![
            Series::counts("working", Ent::Measure, &[1]),
            Series::counts("held", Ent::Paused, &[3]),
        ];
        let two = Mark::Bar { parts: parts.clone(), unit: Unit::Count, fallback: "all".into() };
        let agents = tiles("s", &[Tile::new("a", "Agents", "4", two)]);
        assert!(
            agents.as_str().contains("<div class=\"legend\">")
                && agents.as_str().contains("<div class=\"plot seg\">"),
            "{agents}"
        );
        assert!(agents.as_str().contains("<title>held: 3 (75%)</title>"), "{agents}");
        let one = Mark::Bar {
            parts: parts[..1].to_vec(),
            unit: Unit::Count,
            fallback: "all working".into(),
        };
        let agents = tiles("s", &[Tile::new("a", "Agents", "1", one)]);
        assert!(
            agents.as_str().contains("<span class=\"gray\">all working</span>")
                && !agents.as_str().contains("seg"),
            "{agents}"
        );
    }
}
