//! The meta fields from the literal (`core/procedure.md`, "Meta fields"):
//! each key known, each value of its type and range, the defaults applied.
//! Every error is kept, each with its field, line and column.

use std::collections::BTreeMap;

use super::cron;
use super::literal::{Lit, Node, Pos};
use super::meta::{
    FLEET_KINDS, FleetTrigger, Limits, MAX_NAME, Meta, MetaError, Notify, OnLost, Schedule,
    SlackTrigger, Target, Trigger, Vm, is_name,
};
use crate::definition::suggest;
use crate::fleet::AgentName;
use crate::timefmt::Zone;
use crate::units;

const TOP: &[&str] = &["name", "description", "trigger", "limits", "vm", "on_lost", "notify"];
const TRIGGER: &[&str] = &["schedule", "agents", "url", "fleet", "slack"];
const LIMITS: &[&str] =
    &["timeout", "cost", "parallel", "max_calls", "concurrency", "queue_max", "max_passes"];
const VM: &[&str] = &["size"];
const NOTIFY: &[&str] = &["succeeded", "failed", "cancelled"];
const SCHEDULE: &[&str] = &["cron", "tz", "catch_up"];
const FLEET: &[&str] = &["kind", "code", "agent", "procedure"];
const SLACK: &[&str] = &["agent", "channel", "match"];

/// Every dotted field of meta, for "did you mean".
fn all_fields() -> Vec<String> {
    let mut out: Vec<String> = TOP.iter().map(|k| (*k).to_owned()).collect();
    for (table, keys) in [("trigger", TRIGGER), ("limits", LIMITS), ("vm", VM), ("notify", NOTIFY)]
    {
        out.extend(keys.iter().map(|k| format!("{table}.{k}")));
    }
    out
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() { key.to_owned() } else { format!("{prefix}.{key}") }
}

fn kind(node: &Node) -> &'static str {
    match node.lit {
        Lit::Null => "null",
        Lit::Bool(_) => "a bool",
        Lit::Number(_) => "a number",
        Lit::String(_) => "a string",
        Lit::Array(_) => "a list",
        Lit::Object(_) => "an object",
    }
}

/// The meta of a header and where each field's value starts, or every error.
pub(super) fn meta(node: &Node) -> Result<(Meta, BTreeMap<String, Pos>), Vec<MetaError>> {
    let mut w = Walk::default();
    let meta = w.top(node);
    match meta {
        Some(meta) if w.errors.is_empty() => Ok((meta, w.at)),
        _ => Err(w.errors),
    }
}

/// An object's known keys, by name.
struct Obj<'n> {
    field: String,
    pos: Pos,
    keys: BTreeMap<&'n str, &'n Node>,
}

impl<'n> Obj<'n> {
    fn get(&self, key: &str) -> Option<(String, &'n Node)> {
        self.keys.get(key).map(|n| (join(&self.field, key), *n))
    }
}

#[derive(Default)]
struct Walk {
    errors: Vec<MetaError>,
    at: BTreeMap<String, Pos>,
}

impl Walk {
    fn err(&mut self, field: &str, pos: Pos, problem: impl Into<String>, valid: Option<&str>) {
        self.errors.push(MetaError::new(field, pos, problem, valid.map(str::to_owned)));
    }

    fn wrong(&mut self, field: &str, node: &Node, want: &str) {
        self.err(field, node.pos, format!("is {}, not {want}", kind(node)), None);
    }

    /// `node` as an object of `keys`. Each other key is an error.
    fn object<'n>(&mut self, field: &str, node: &'n Node, keys: &[&str]) -> Option<Obj<'n>> {
        let Lit::Object(fields) = &node.lit else {
            self.wrong(field, node, "an object");
            return None;
        };
        let mut obj = Obj { field: field.to_owned(), pos: node.pos, keys: BTreeMap::new() };
        for (key, value) in fields {
            let full = join(field, &key.name);
            if keys.contains(&key.name.as_str()) {
                self.at.insert(full, value.pos);
                obj.keys.insert(&key.name, value);
                continue;
            }
            let mut among: Vec<String> = keys.iter().map(|k| join(field, k)).collect();
            among.extend(all_fields());
            let close = suggest(&full, &among);
            let problem = match close.first() {
                Some(c) => format!("is not a key of meta; did you mean {c}?"),
                None => "is not a key of meta".to_owned(),
            };
            let valid = keys.join(", ");
            self.err(&full, key.pos, problem, Some(&valid));
        }
        Some(obj)
    }

    fn required<'n>(
        &mut self,
        obj: &Obj<'n>,
        key: &str,
        valid: &str,
    ) -> Option<(String, &'n Node)> {
        let got = obj.get(key);
        if got.is_none() {
            self.err(&join(&obj.field, key), obj.pos, "is required", Some(valid));
        }
        got
    }

    fn string(&mut self, field: &str, node: &Node) -> Option<String> {
        if let Lit::String(s) = &node.lit {
            Some(s.clone())
        } else {
            self.wrong(field, node, "a string");
            None
        }
    }

    fn boolean(&mut self, field: &str, node: &Node) -> Option<bool> {
        if let Lit::Bool(b) = node.lit {
            Some(b)
        } else {
            self.wrong(field, node, "true or false");
            None
        }
    }

    fn int(&mut self, field: &str, node: &Node, lo: u32, hi: u32) -> Option<u32> {
        let valid = format!("an integer from {lo} to {hi}");
        let Lit::Number(n) = &node.lit else {
            self.wrong(field, node, "a number");
            return None;
        };
        let v = n.as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| (lo..=hi).contains(v));
        if v.is_none() {
            self.err(field, node.pos, format!("{n} is out of range"), Some(&valid));
        }
        v
    }

    fn list<'n>(&mut self, field: &str, node: &'n Node) -> Option<&'n [Node]> {
        let Lit::Array(items) = &node.lit else {
            self.wrong(field, node, "a list");
            return None;
        };
        for (i, item) in items.iter().enumerate() {
            self.at.insert(format!("{field}[{i}]"), item.pos);
        }
        Some(items)
    }

    fn agent(&mut self, field: &str, node: &Node) -> Option<AgentName> {
        let name = self.string(field, node)?;
        let agent = AgentName::parse(&name).ok();
        if agent.is_none() {
            self.err(
                field,
                node.pos,
                format!("{name:?} is not an agent's name"),
                Some("[a-z0-9-]+"),
            );
        }
        agent
    }

    fn top(&mut self, node: &Node) -> Option<Meta> {
        let obj = self.object("", node, TOP)?;
        let name_valid = format!("[a-z0-9-]+, at most {MAX_NAME} characters");
        let name = self.required(&obj, "name", &name_valid).and_then(|(f, n)| {
            let s = self.string(&f, n)?;
            if is_name(&s) {
                return Some(s);
            }
            self.err(&f, n.pos, format!("{s:?} is not a procedure name"), Some(&name_valid));
            None
        });
        let description = obj.get("description").map_or(Some(String::new()), |(f, n)| {
            let s = self.string(&f, n)?;
            if s.contains('\n') {
                self.err(&f, n.pos, "is more than one line", Some("one line"));
            }
            Some(s)
        });
        let trigger =
            obj.get("trigger").map_or(Some(Trigger::default()), |(f, n)| self.trigger(&f, n));
        let limits = obj.get("limits").map_or(Some(Limits::default()), |(f, n)| self.limits(&f, n));
        let vm = obj.get("vm").map_or(Some(Vm::default()), |(f, n)| self.vm(&f, n));
        let on_lost =
            obj.get("on_lost").map_or(Some(OnLost::default()), |(f, n)| self.on_lost(&f, n));
        let notify = obj.get("notify").map_or(Some(Notify::default()), |(f, n)| self.notify(&f, n));
        let meta = Meta {
            name: name?,
            description: description?,
            trigger: trigger?,
            limits: limits?,
            vm: vm?,
            on_lost: on_lost?,
            notify: notify?,
        };
        self.no_self_loop(&meta);
        Some(meta)
    }

    /// A `trigger.fleet` entry that names this procedure's own `run_ended`
    /// would start a run each time one ends.
    fn no_self_loop(&mut self, meta: &Meta) {
        for (i, t) in meta.trigger.fleet.iter().enumerate() {
            if t.kind == "run_ended" && t.procedure.as_deref() == Some(meta.name.as_str()) {
                let field = format!("trigger.fleet[{i}].procedure");
                let pos = self.at.get(&field).copied().unwrap_or_default();
                self.err(
                    &field,
                    pos,
                    format!(
                        "names this procedure's own run_ended ({:?}): each run would start another",
                        meta.name
                    ),
                    Some("another procedure's name"),
                );
            }
        }
    }

    fn trigger(&mut self, field: &str, node: &Node) -> Option<Trigger> {
        let obj = self.object(field, node, TRIGGER)?;
        let mut t = Trigger::default();
        let mut ok = true;
        if let Some((f, n)) = obj.get("url") {
            ok &= self.boolean(&f, n).map(|b| t.url = b).is_some();
        }
        if let Some((f, n)) = obj.get("agents") {
            ok &= self.entries(&f, n, Self::agent).map(|v| t.agents = v).is_some();
        }
        if let Some((f, n)) = obj.get("schedule") {
            ok &= self.entries(&f, n, Self::schedule).map(|v| t.schedule = v).is_some();
        }
        if let Some((f, n)) = obj.get("fleet") {
            ok &= self.entries(&f, n, Self::fleet).map(|v| t.fleet = v).is_some();
        }
        if let Some((f, n)) = obj.get("slack") {
            ok &= self.entries(&f, n, Self::slack).map(|v| t.slack = v).is_some();
        }
        ok.then_some(t)
    }

    /// Each entry of a list through `one`; `None` if any fails.
    fn entries<T>(
        &mut self,
        field: &str,
        node: &Node,
        one: fn(&mut Self, &str, &Node) -> Option<T>,
    ) -> Option<Vec<T>> {
        let items = self.list(field, node)?;
        let all: Vec<Option<T>> =
            items.iter().enumerate().map(|(i, n)| one(self, &format!("{field}[{i}]"), n)).collect();
        all.into_iter().collect()
    }

    fn schedule(&mut self, field: &str, node: &Node) -> Option<Schedule> {
        let obj = self.object(field, node, SCHEDULE)?;
        let cron = self.required(&obj, "cron", cron::VALID).and_then(|(f, n)| {
            let s = self.string(&f, n)?;
            match cron::check(&s) {
                Ok(()) => Some(s),
                Err(e) => {
                    self.err(&f, n.pos, e, Some(cron::VALID));
                    None
                }
            }
        });
        let tz = obj.get("tz").map_or(Some("UTC".to_owned()), |(f, n)| {
            let s = self.string(&f, n)?;
            if Zone::named(&s).is_ok() {
                return Some(s);
            }
            self.err(
                &f,
                n.pos,
                format!("{s:?} is not a time zone"),
                Some("an IANA name, for example \"UTC\" or \"America/Los_Angeles\""),
            );
            None
        });
        let catch_up = obj.get("catch_up").map_or(Some(false), |(f, n)| self.boolean(&f, n));
        Some(Schedule { cron: cron?, tz: tz?, catch_up: catch_up? })
    }

    fn fleet(&mut self, field: &str, node: &Node) -> Option<FleetTrigger> {
        let obj = self.object(field, node, FLEET)?;
        let kinds = FLEET_KINDS.join(", ");
        let kind = self.required(&obj, "kind", &kinds).and_then(|(f, n)| {
            let s = self.string(&f, n)?;
            if FLEET_KINDS.contains(&s.as_str()) {
                return Some(s);
            }
            self.err(&f, n.pos, format!("{s:?} is not a kind a trigger can match"), Some(&kinds));
            None
        });
        let code = obj.get("code").map(|(f, n)| self.string(&f, n));
        let agent = obj.get("agent").map(|(f, n)| self.agent(&f, n));
        let procedure = obj.get("procedure").map(|(f, n)| {
            let s = self.string(&f, n)?;
            if is_name(&s) {
                return Some(s);
            }
            self.err(&f, n.pos, format!("{s:?} is not a procedure name"), Some("[a-z0-9-]+"));
            None
        });
        Some(FleetTrigger {
            kind: kind?,
            code: code.map_or(Some(None), |c| c.map(Some))?,
            agent: agent.map_or(Some(None), |a| a.map(Some))?,
            procedure: procedure.map_or(Some(None), |p| p.map(Some))?,
        })
    }

    fn slack(&mut self, field: &str, node: &Node) -> Option<SlackTrigger> {
        let obj = self.object(field, node, SLACK)?;
        let agent =
            self.required(&obj, "agent", "an agent's name").and_then(|(f, n)| self.agent(&f, n));
        let valid = "a Slack conversation id, for example \"C0123456789\"";
        let channel = self.required(&obj, "channel", valid).and_then(|(f, n)| {
            let s = self.string(&f, n)?;
            let id = s.starts_with(['C', 'G', 'D'])
                && s.len() > 1
                && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            if id {
                return Some(s);
            }
            self.err(&f, n.pos, format!("{s:?} is not a conversation id"), Some(valid));
            None
        });
        let pattern = obj.get("match").map(|(f, n)| self.string(&f, n));
        Some(SlackTrigger {
            agent: agent?,
            channel: channel?,
            pattern: pattern.map_or(Some(None), |p| p.map(Some))?,
        })
    }

    fn limits(&mut self, field: &str, node: &Node) -> Option<Limits> {
        let obj = self.object(field, node, LIMITS)?;
        let mut l = Limits::default();
        let mut ok = true;
        if let Some((f, n)) = obj.get("timeout") {
            ok &= self.duration(&f, n).map(|d| l.timeout = d).is_some();
        }
        if let Some((f, n)) = obj.get("cost") {
            ok &= self.cost(&f, n).map(|c| l.cost = c).is_some();
        }
        let ints: [(&str, &mut u32, u32, u32); 5] = [
            ("parallel", &mut l.parallel, 1, 16),
            ("max_calls", &mut l.max_calls, 1, 10_000),
            ("concurrency", &mut l.concurrency, 1, 16),
            ("queue_max", &mut l.queue_max, 0, 100),
            ("max_passes", &mut l.max_passes, 1, 10),
        ];
        for (key, slot, lo, hi) in ints {
            if let Some((f, n)) = obj.get(key) {
                ok &= self.int(&f, n, lo, hi).map(|v| *slot = v).is_some();
            }
        }
        ok.then_some(l)
    }

    fn duration(&mut self, field: &str, node: &Node) -> Option<std::time::Duration> {
        let s = self.string(field, node)?;
        let valid = "a duration, for example \"90s\", \"10m\" or \"1h\"";
        match units::parse_duration(&s) {
            Ok(d) if !d.is_zero() => Some(d),
            _ => {
                self.err(field, node.pos, format!("{s:?} is not a duration over 0"), Some(valid));
                None
            }
        }
    }

    fn cost(&mut self, field: &str, node: &Node) -> Option<f64> {
        let Lit::Number(n) = &node.lit else {
            self.wrong(field, node, "a number");
            return None;
        };
        let v = n.as_f64().filter(|v| v.is_finite() && *v > 0.0);
        if v.is_none() {
            self.err(
                field,
                node.pos,
                format!("{n} is not over 0"),
                Some("a number of USD over 0, for example 2.5"),
            );
        }
        v
    }

    fn vm(&mut self, field: &str, node: &Node) -> Option<Vm> {
        let obj = self.object(field, node, VM)?;
        let Some((f, n)) = obj.get("size") else { return Some(Vm::default()) };
        let size = self.string(&f, n)?;
        if size.is_empty() {
            self.err(
                &f,
                n.pos,
                "is empty",
                Some("one of daffy.fleet.proc.sizes, for example \"default\""),
            );
            return None;
        }
        Some(Vm { size })
    }

    fn on_lost(&mut self, field: &str, node: &Node) -> Option<OnLost> {
        let s = self.string(field, node)?;
        let v = match s.as_str() {
            "resume" => OnLost::Resume,
            "restart" => OnLost::Restart,
            "fail" => OnLost::Fail,
            _ => {
                self.err(
                    field,
                    node.pos,
                    format!("{s:?} is not a choice"),
                    Some("resume, restart or fail"),
                );
                return None;
            }
        };
        Some(v)
    }

    fn notify(&mut self, field: &str, node: &Node) -> Option<Notify> {
        let obj = self.object(field, node, NOTIFY)?;
        let targets = |w: &mut Self, key: &str| {
            obj.get(key).map_or(Some(Vec::new()), |(f, n)| w.entries(&f, n, Self::target))
        };
        let succeeded = targets(self, "succeeded");
        let failed = targets(self, "failed");
        let cancelled = targets(self, "cancelled");
        Some(Notify { succeeded: succeeded?, failed: failed?, cancelled: cancelled? })
    }

    fn target(&mut self, field: &str, node: &Node) -> Option<Target> {
        let s = self.string(field, node)?;
        match Target::try_from(s) {
            Ok(t) => Some(t),
            Err(e) => {
                self.err(field, node.pos, e, Some("\"operator\" or \"agent:<name>\""));
                None
            }
        }
    }
}
