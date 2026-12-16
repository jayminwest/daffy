//! Real table, log and navigation markup, driven entirely through keys.

use crate::app::{App, Effect, Event, Fetched};
use crate::keys::Key;
use crate::page::Request;
use crate::style::{plain, width};

const FLEET: &str = r#"<title>Fleet</title><header><nav class="menu"><span><b>Fleet</b></span><span><a href="/alerts">Alerts</a><span class="count">5</span></span></nav><span class="meta"><span id="live">live: off</span></span></header>
<main><div class="tiles"><div class="tile"><div><span>Budget</span><b>$40</b></div></div></div>
<nav class="tabs"><a href="/log">Log</a></nav><p>Welcome</p>
<h2>Agents</h2><table id="agents"><thead><tr><th>Pick</th><th>Agent</th><th>Status</th><th class="wide">Details</th></tr></thead><tbody>
<tr id="pm"><td><input type="checkbox" form="save" name="pick" value="pm"></td><td><a href="/pm">PM</a></td><td>idle</td><td class="wide">This long value ends with a needle.</td></tr>
<tr id="qa"><td></td><td><a href="/qa">QA</a></td><td>busy</td><td class="wide">Case</td></tr>
<tr id="ops"><td></td><td><a href="/ops">ops</a></td><td>paused</td><td class="wide">case</td></tr>
</tbody></table><form id="save" method="post" action="/save"><button>Save</button></form>
<h2>History</h2><div class="log"><div class="ln gray"><span class="time">TIME</span><span>SEQ</span><span>DETAIL</span></div><div id="log"><div id="event-42" class="ln"><span class="time">09:00</span><span><a href="/42">42</a></span><span>started</span></div></div></div></main>"#;

fn load(app: &mut App, id: u64, url: &str, body: &str) {
    let result = Ok(Fetched { url: url.into(), status: 200, body: body.into() });
    app.handle(Event::Loaded { id, result });
}

fn fleet() -> App {
    let mut app = App::new(16, 140);
    app.open("/");
    load(&mut app, 1, "/", FLEET);
    app
}

fn screen(app: &mut App) -> String {
    app.frame().iter().map(|l| plain(l)).collect::<Vec<_>>().join("\n")
}

fn keys(app: &mut App, text: &str) -> Vec<Effect> {
    text.chars()
        .flat_map(|c| {
            app.handle(Event::Key(match c {
                '\n' => Key::Enter,
                '\x1b' => Key::Esc,
                '\t' => Key::Tab,
                _ => Key::Char(c),
            }))
        })
        .collect()
}

fn get(app: &mut App, text: &str, url: &str) {
    let got = keys(app, text);
    assert!(
        matches!(&got[..], [Effect::Fetch { request: Request::Get(u), .. }] if u == url),
        "{got:?}"
    );
}

#[test]
fn one_record_per_row_with_sticky_columns_and_an_independent_inspector() {
    let mut app = fleet();
    let frame = screen(&mut app);
    for text in ["Budget $40", "› Agents", "Alerts (5)", "Record 1", "Details", "link /pm"] {
        assert!(frame.contains(text), "{text}: {frame}");
    }
    assert!(!frame.contains("Welcome"));
    keys(&mut app, "2j");
    assert!(screen(&mut app).contains("Record 3"));
    keys(&mut app, "J");
    let frame = screen(&mut app);
    assert!(
        frame.contains("TIME") && frame.contains("started") && !frame.contains("paused"),
        "{frame}"
    );
    get(&mut app, "K\n", "/ops");
}

#[test]
fn the_narrow_view_is_not_the_phone_and_inspection_does_not_lose_the_row() {
    let mut app = fleet();
    app.handle(Event::Resize(14, 46));
    keys(&mut app, "M");
    let full = screen(&mut app);
    assert!(full.contains("needle.") && full.contains("INSPECT"), "{full}");
    get(&mut app, "\x1b\n", "/pm");
}

#[test]
fn direct_hints_and_row_actions_share_the_form_in_another_buffer() {
    let mut app = fleet();
    keys(&mut app, "B\n");
    assert!(screen(&mut app).contains("[x]"));
    keys(&mut app, "K");
    assert!(screen(&mut app).contains("Welcome"));
    assert_eq!(keys(&mut app, "fa"), []);
    assert!(screen(&mut app).contains("Enter presses this button"));
    assert_eq!(
        keys(&mut app, "\n"),
        [Effect::Fetch {
            id: 2,
            request: Request::Post {
                url: "/save".into(),
                form: vec![("pick".into(), "pm".into())],
            }
        }]
    );
}

#[test]
fn smart_case_search_includes_fields_not_in_the_list_and_wraps() {
    let mut app = fleet();
    app.handle(Event::Resize(14, 40));
    keys(&mut app, "/Case");
    assert!(screen(&mut app).contains("   2  "));
    get(&mut app, "\x1b\n", "/pm");
    get(&mut app, "/Case\nn\n", "/qa");
    get(&mut app, "/case\n\n", "/ops");
    get(&mut app, "N\n", "/qa");
    get(&mut app, "/needle\n\n", "/pm");
}

#[test]
fn the_cursor_survives_a_prepend_a_resize_and_a_history_round_trip() {
    let mut app = fleet();
    keys(&mut app, "j");
    let json = r#"{"id":"agents","op":"prepend","html":"<tr id=\"new\"><td><a href=\"/new\">new</a></td></tr>"}"#;
    app.handle(Event::Patch { id: 1, json: json.into() });
    assert!(screen(&mut app).contains("Record 3"));
    app.handle(Event::Resize(8, 60));
    get(&mut app, "\n", "/qa");
    load(&mut app, 2, "/qa", "<p>inside</p>");
    get(&mut app, "H", "/");
    app.handle(Event::Loaded { id: 3, result: Err("offline".into()) });
    get(&mut app, "H", "/");
    load(&mut app, 4, "/", FLEET);
    get(&mut app, "\n", "/qa");
}

#[test]
fn pickers_explorer_and_history_use_the_actual_destinations() {
    let mut app = fleet();
    get(&mut app, " fAlr\n", "/alerts");
    get(&mut app, " eGl", "/log");
    get(&mut app, " fqa\n", "/qa");
    load(&mut app, 4, "/qa", "<p>agent</p>");
    get(&mut app, " b\n", "/");
}

#[test]
fn pin_compares_values_not_labels_and_tracks_live_changes_to_the_same_record() {
    let mut app = fleet();
    keys(&mut app, "=");
    assert!(screen(&mut app).contains("0  vs  PM"));
    keys(&mut app, "j");
    let frame = screen(&mut app);
    assert!(frame.contains("was idle") && frame.contains("was PM"), "{frame}");
    keys(&mut app, "k");
    let json = r#"{"id":"agents","op":"prepend","html":"<tr id=\"x\"><td><a href=\"/x\">new</a></td></tr>"}"#;
    app.handle(Event::Patch { id: 1, json: json.into() });
    assert!(screen(&mut app).contains("0  vs  PM"));
    let json = r#"{"id":"pm","op":"replace","html":"<tr id=\"pm\"><td></td><td><a href=\"/pm\">PM</a></td><td>working</td><td>This long value ends with a needle.</td></tr>"}"#;
    app.handle(Event::Patch { id: 1, json: json.into() });
    let frame = screen(&mut app);
    assert!(frame.contains("1  vs  PM") && frame.contains("was idle"), "{frame}");
    keys(&mut app, "=");
    assert!(!screen(&mut app).contains("was idle"));
}

#[test]
fn signal_map_finds_marks_beyond_the_viewport_and_yields_to_search() {
    use std::fmt::Write as _;
    let mut rows = String::new();
    for i in 0..100 {
        let class = match i {
            35 => "bad",
            88 => "warn",
            _ => "",
        };
        write!(rows, "<tr class=\"{class}\"><td><a href=\"/n{i}\">row{i}</a></td></tr>").unwrap();
    }
    let mut app = App::new(10, 100);
    app.open("/");
    load(&mut app, 1, "/", &format!("<table><tbody>{rows}</tbody></table>"));
    let top = screen(&mut app);
    assert!(top.contains("2 marked") && !top.contains("row35"), "{top}");
    get(&mut app, "n\n", "/n35");
    get(&mut app, "n\n", "/n88");
    get(&mut app, "N\n", "/n35");
    get(&mut app, "/row55\nn\n", "/n55");
    get(&mut app, "\x1bn\n", "/n88");
}

#[test]
fn list_prioritizes_the_red_field_and_search_finds_its_explanation() {
    let mut app = App::new(14, 40);
    let page = r#"<table><thead><tr><th>Name</th><th>Unavailable</th><th>Notes</th><th>Faults</th></tr></thead>
    <tbody><tr><td><a href="/ok">ok</a></td><td>-</td><td>very long description</td><td><span class="redb"></span></td></tr>
    <tr><td><a href="/lag">lag</a></td><td>-</td><td>another long description</td><td><span class="redb" title="replication_lag">1</span></td></tr></tbody></table>"#;
    app.open("/");
    load(&mut app, 1, "/", page);
    let list = screen(&mut app);
    assert!(list.contains("Faults") && !list.contains("Unavailable"), "{list}");
    keys(&mut app, "/replication\nM");
    let detail = screen(&mut app);
    assert!(detail.contains("replication_lag") && detail.contains("Unavailable"), "{detail}");
}

fn document(app: &mut App, sequence: &str) -> crate::app::Document {
    let effects = keys(app, sequence);
    let [Effect::Edit(doc)] = &effects[..] else { panic!("{effects:?}") };
    assert!(doc.nvim);
    doc.clone()
}

#[test]
fn nvim_uses_unwrapped_file_text_and_starts_at_the_selected_line() {
    let mut app = App::new(10, 40);
    app.open("/");
    load(
        &mut app,
        1,
        "/",
        r#"<dl id="file-meta"><dt>Path</dt><dd class="code">/work/state.md</dd></dl>
    <p id="truncated">File truncated</p><div id="file-text" class="log" aria-label="File content">
    <div class="ln"><span class="gray"> 1 </span># Project &amp; notes</div>
    <div class="ln"><span class="gray"> 2 </span></div>
    <div class="ln"><span class="gray"> 3 </span>  &lt;long&gt; indented text past the edge of the screen</div></div>"#,
    );
    let doc = document(&mut app, "2jV");
    assert_eq!(doc.key, None);
    assert_eq!(doc.name, "TRUNCATED-state.md");
    assert_eq!(doc.line, 3);
    assert_eq!(
        doc.text,
        "# Project & notes\n\n  <long> indented text past the edge of the screen\n"
    );
    app.handle(Event::Edited { key: None, text: Ok(Some("ignored".into())) });
    assert_eq!(document(&mut app, "V"), doc);
}

#[test]
fn context_uses_the_full_replica_not_the_preview_or_the_first_pre() {
    let mut app = App::new(10, 60);
    app.open("/");
    load(
        &mut app,
        1,
        "/",
        r#"<pre>unrelated</pre><div id="state"><pre>short</pre>
    <details class="more"><summary>show all</summary><pre>short and complete</pre></details></div>"#,
    );
    let doc = document(&mut app, "V");
    assert_eq!(
        (doc.name.as_str(), doc.key, doc.text.as_str()),
        ("state.md", None, "short and complete")
    );
}

#[test]
fn nvim_from_a_list_opens_the_source_and_never_saves_without_the_form() {
    let mut app = fleet();
    get(&mut app, "V", "/pm");
    let body = r#"<form action="/save" method="post"><input type="hidden" name="base" value="12">
    <textarea id="text" class="editor" name="text">
export const v = 1 &lt; 2;
</textarea><button formaction="/validate">Validate</button><button>Save</button></form>
    <table><tr><td>Versions</td></tr></table>"#;
    let result = Ok(Fetched { url: "/pm".into(), status: 200, body: body.into() });
    let effects = app.handle(Event::Loaded { id: 2, result });
    let [Effect::Stream { .. }, Effect::Edit(doc)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(doc.name, "procedure.js");
    assert_eq!(doc.text, "export const v = 1 < 2;\n");
    assert_eq!(doc.key.as_deref(), Some("#text"));
    let edited = "export const v = true;\n";
    assert_eq!(
        app.handle(Event::Edited { key: doc.key.clone(), text: Ok(Some(edited.into())) }),
        []
    );
    assert!(screen(&mut app).contains("export const v = true;"));
    assert!(screen(&mut app).contains("+ draft"));
    // A newer server response does not silently advance the draft's base.
    get(&mut app, "r", "/pm");
    load(&mut app, 3, "/pm", &body.replace("value=\"12\"", "value=\"13\""));
    let snapshot = document(&mut app, " v");
    assert_eq!(snapshot.key, None);
    assert_eq!(snapshot.text, edited);
    let submit = keys(&mut app, "\t\n");
    assert_eq!(
        submit,
        [Effect::Fetch {
            id: 4,
            request: Request::Post {
                url: "/validate".into(),
                form: vec![("base".into(), "12".into()), ("text".into(), edited.into())]
            }
        }]
    );
}

#[test]
fn an_overview_uses_the_context_tab_without_chaining_further_requests() {
    let mut app = App::new(10, 90);
    let body = r#"<nav class="tabs"><a href="/context">Context</a></nav><p>Agent</p>"#;
    app.open("/");
    load(&mut app, 1, "/", body);
    get(&mut app, "V", "/context");
    let result = Ok(Fetched { url: "/context".into(), status: 200, body: body.into() });
    let effects = app.handle(Event::Loaded { id: 2, result });
    assert!(matches!(&effects[..], [Effect::Stream { .. }]));
}

#[test]
fn disabled_editors_and_binary_files_do_not_create_drafts() {
    let mut app = App::new(10, 60);
    app.open("/");
    load(
        &mut app,
        1,
        "/",
        r#"<textarea id="toml" name="text" class="editor" disabled>v=1</textarea>"#,
    );
    let doc = document(&mut app, "V");
    assert_eq!(doc.name, "agent.toml");
    assert_eq!(doc.key, None);
    app.open("/data");
    load(&mut app, 2, "/data", r#"<p id="file-text">A binary file: no text.</p>"#);
    assert_eq!(keys(&mut app, "V"), []);
    assert!(screen(&mut app).contains("Binary file"));
}

const SEND: &str = r#"<form id="send" method="post" action="/agents/pm/send" class="narrow"><fieldset>
<legend>Message pm</legend><input type="hidden" name="msg_id" value="generated-id">
<textarea id="msg" name="text"></textarea><button>Send</button></fieldset></form>"#;

#[test]
fn feedback_is_addressed_and_only_an_explicit_enter_posts_the_existing_form() {
    let mut app = fleet();
    get(&mut app, "F", "/pm");
    // Keys while fetching belong to the composer, never to normal mode.
    assert_eq!(keys(&mut app, "quick\n"), []);
    load(&mut app, 2, "/pm", SEND);
    assert!(screen(&mut app).contains("Feedback → pm: quick█"));
    assert_eq!(
        keys(&mut app, " check\n"),
        [Effect::Fetch {
            id: 3,
            request: Request::Post {
                url: "/agents/pm/send".into(),
                form: vec![
                    ("msg_id".into(), "generated-id".into()),
                    ("text".into(), "quick check".into())
                ],
            }
        }]
    );
}

#[test]
fn canceling_feedback_keeps_the_cursor_and_ignores_late_answers() {
    let mut app = fleet();
    get(&mut app, "jF", "/qa");
    keys(&mut app, "never send\x1b");
    load(&mut app, 2, "/qa", SEND);
    get(&mut app, "\n", "/qa");
    load(&mut app, 3, "/qa", SEND);
    assert_eq!(keys(&mut app, "F  \n"), []);
    assert!(screen(&mut app).contains("Feedback → pm:"));
    assert_eq!(keys(&mut app, "stop\x1b"), []);
    assert!(screen(&mut app).contains("NORMAL"));
}

#[test]
fn feedback_uses_the_agent_trigger_tab_and_respects_disabled_messaging() {
    let mut app = App::new(16, 100);
    app.open("/");
    load(
        &mut app,
        1,
        "/",
        r#"<nav class="tabs"><a href="/trigger">Trigger<span class="count">3</span></a></nav>"#,
    );
    get(&mut app, "F", "/trigger");
    load(&mut app, 2, "/trigger", &SEND.replace("<textarea", "<textarea disabled"));
    assert!(screen(&mut app).contains("Feedback unavailable"));
}

const PLOTS: &str = r#"<div class="row"><figure class="chart mini"><figcaption>Spend trend</figcaption>
<div class="plot vbars"><div class="yax"><span>1</span><span>0</span></div>
<svg><rect x="0%" y="0%" width="25%" height="100%"></rect></svg>
<div class="xax"><span>Monday</span></div></div>
<details><summary>show table</summary><p>raw values</p></details></figure></div>"#;

#[test]
fn a_complete_plot_uses_spare_rows_and_the_chart_deck_preserves_record_position() {
    let mut app = App::new(32, 145);
    app.open("/");
    load(&mut app, 1, "/", &format!("{PLOTS}{FLEET}"));
    keys(&mut app, "j");
    let preview = screen(&mut app);
    assert_eq!(preview.matches("Spend trend").count(), 1);
    assert!(preview.contains("Monday") && !preview.contains("show table"), "{preview}");
    assert_eq!(preview.lines().filter(|line| line.contains('█')).count(), 8);
    keys(&mut app, "C");
    let deck = screen(&mut app);
    assert!(deck.contains("show table") && !deck.contains("Record 2"));
    assert_eq!(deck.lines().filter(|line| line.contains('█')).count(), 16);
    keys(&mut app, "a");
    assert!(screen(&mut app).contains("raw values"));
    keys(&mut app, "C");
    app.handle(Event::Resize(10, 80));
    let small = screen(&mut app);
    assert!(!small.contains("Spend trend") && small.contains("link /qa"), "{small}");
    get(&mut app, "\n", "/qa");
}

#[test]
fn the_event_chart_counts_loaded_kinds_and_updates_on_a_stream_prepend() {
    let mut app = App::new(24, 100);
    app.open("/");
    load(
        &mut app,
        1,
        "/",
        r#"<div class="log"><div class="ln">Head</div><div id="events">
    <div class="ln" id="line-1"><span class="time">00:01</span><span>1</span><span class="id">started</span></div></div></div>"#,
    );
    assert!(screen(&mut app).contains("Events by kind · 1 loaded"));
    keys(&mut app, "C");
    let json = r#"{"id":"events","op":"prepend","html":"<div class=\"ln\" id=\"line-2\"><span class=\"time\">00:02</span><span>2</span><span class=\"id\">done</span></div>"}"#;
    app.handle(Event::Patch { id: 1, json: json.into() });
    let frame = screen(&mut app);
    assert!(
        frame.contains("2 loaded") && frame.contains("started") && frame.contains("done"),
        "{frame}"
    );
    keys(&mut app, "\x1b");
    assert!(screen(&mut app).contains("00:02"));
}

#[test]
fn fleet_backlog_uses_counts_not_the_number_of_inbox_rows() {
    let mut app = App::new(25, 130);
    app.open("/");
    let table = r#"<table><thead><tr><th>Agent</th><th class="num">Inbox</th></tr></thead>
        <tbody><tr><td>qa</td><td></td></tr><tr><td>pm</td><td>123</td></tr></tbody></table>"#;
    load(&mut app, 1, "/", table);
    assert!(screen(&mut app).contains("Inbox by agent · 123 waiting"));
    keys(&mut app, "C");
    let deck = screen(&mut app);
    assert!(deck.contains("123 waiting") && deck.contains("pm") && deck.contains("qa"));
    assert!(deck.find("pm") < deck.find("qa"));
}

#[test]
fn every_mode_stays_inside_a_resized_terminal() {
    let mut app = fleet();
    for (rows, cols) in [(3, 20), (6, 32), (9, 80), (12, 95), (20, 115), (24, 160)] {
        app.handle(Event::Resize(rows, cols));
        for input in ["", " e", "\x1b f", "\x1b?", "\x1bM", "\x1bK", "J"] {
            keys(&mut app, input);
            let frame = app.frame();
            assert_eq!(frame.len(), rows);
            assert!(frame.iter().all(|l| width(l) <= cols));
        }
    }
}
