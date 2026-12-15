//! The browser's state machine, with no terminal and no network: events
//! in, effects and the screen's lines out.

use super::{ALERTS, EDITOR, HOME};
use crate::app::{App, Effect, Event, Fetched};
use crate::keys::Key;
use crate::page::Request;
use crate::style::plain;

fn screen(app: &mut App) -> String {
    app.frame().iter().map(|l| plain(l).trim_end().to_owned()).collect::<Vec<_>>().join("\n")
}

/// The status line.
fn foot(app: &mut App) -> String {
    screen(app).lines().last().unwrap_or_default().to_owned()
}

/// Answers the fetch in `effects` with `body` at `url`.
fn answer(app: &mut App, effects: &[Effect], url: &str, status: u16, body: &str) -> Vec<Effect> {
    let [Effect::Fetch { id, .. }] = effects else { panic!("no fetch in {effects:?}") };
    let result = Ok(Fetched { url: url.into(), status, body: body.into() });
    app.handle(Event::Loaded { id: *id, result })
}

/// An app showing the fixture's home page, 24 rows by 80 columns.
fn home() -> App {
    let mut app = App::new(24, 80);
    let fetch = app.open("/");
    assert_eq!(fetch, [Effect::Fetch { id: 1, request: Request::Get("/".into()) }]);
    assert_eq!(foot(&mut app), "loading /");
    let stream = answer(&mut app, &fetch, "/", 200, HOME);
    assert_eq!(stream, [Effect::Stream { id: 1, url: "/stream?after=7".into() }]);
    app
}

fn press(app: &mut App, keys: &[Key]) -> Vec<Effect> {
    keys.iter().flat_map(|k| app.handle(Event::Key(*k))).collect()
}

fn typed(app: &mut App, text: &str) -> Vec<Effect> {
    text.chars().flat_map(|c| app.handle(Event::Key(Key::Char(c)))).collect()
}

fn get(path: &str, id: u64) -> Vec<Effect> {
    vec![Effect::Fetch { id, request: Request::Get(path.into()) }]
}

#[test]
fn a_page_is_shown_under_its_title_and_over_a_status_line() {
    let mut app = home();
    let text = screen(&mut app);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 24, "{text}");
    assert!(lines[0].starts_with(" DAFFY   Fleet") && lines[0].ends_with(" /"), "{text}");
    assert_eq!(lines[2], " Overview");
    assert!(lines[0].contains("live: off"));
    assert!(text.contains("Two agents.") && text.contains("▸ show more"), "{text}");
    assert!(lines[23].starts_with(" NORMAL ") && lines[23].ends_with("1/9  ? help"), "{text}");
}

#[test]
fn the_explorer_moves_the_focus_and_enter_follows_a_link_into_the_history() {
    let mut app = home();
    assert_eq!(press(&mut app, &[Key::Enter]), []);
    assert_eq!(foot(&mut app), "Tab moves to a link or a control; ? for help");
    typed(&mut app, " eG");
    assert!(foot(&mut app).contains("EXPLORER"));
    let focused =
        app.frame().iter().flatten().any(|s| s.style.reverse && s.text.contains("Alerts"));
    assert!(focused, "the link with the focus is not marked");
    let fetch = press(&mut app, &[Key::Enter]);
    assert_eq!(fetch, get("/alerts", 2));
    let stream = answer(&mut app, &fetch, "/alerts", 200, ALERTS);
    assert_eq!(stream, [Effect::Stream { id: 2, url: "/alerts/stream".into() }]);
    assert!(screen(&mut app).contains("Alerts page"));
}

#[test]
fn back_and_forward_walk_the_history_and_say_where_it_ends() {
    let mut app = home();
    let fetch = app.open("/alerts");
    answer(&mut app, &fetch, "/alerts", 200, ALERTS);
    assert_eq!(press(&mut app, &[Key::Char(']')]), []);
    assert_eq!(foot(&mut app), "no page after this one");
    let back = press(&mut app, &[Key::Backspace]);
    assert_eq!(back, get("/", 3));
    answer(&mut app, &back, "/", 200, HOME);
    assert!(screen(&mut app).contains("Two agents."));
    assert_eq!(press(&mut app, &[Key::Char('[')]), []);
    assert_eq!(foot(&mut app), "no page before this one");
    let forward = press(&mut app, &[Key::Right]);
    assert_eq!(forward, get("/alerts", 4));
    answer(&mut app, &forward, "/alerts", 200, ALERTS);
    assert_eq!(press(&mut app, &[Key::Left]), get("/", 5));
}

#[test]
fn a_folded_part_opens_and_closes() {
    let mut app = home();
    press(&mut app, &[Key::Tab]);
    assert!(foot(&mut app).contains("Enter to open"));
    press(&mut app, &[Key::Enter]);
    let opened = screen(&mut app);
    assert!(opened.contains("▾ show more") && opened.contains("Hidden text."));
    assert!(foot(&mut app).contains("Enter to close"));
    press(&mut app, &[Key::Enter, Key::Esc]);
    assert!(!screen(&mut app).contains("Hidden text."));
    typed(&mut app, "o");
    assert!(screen(&mut app).contains("Hidden text."));
    typed(&mut app, "o");
    assert!(!screen(&mut app).contains("Hidden text."));
}

#[test]
fn a_get_form_is_filled_in_and_sent_as_a_query() {
    let mut app = home();
    press(&mut app, &[Key::Tab, Key::Tab]);
    assert!(foot(&mut app).contains("input kind"));
    press(&mut app, &[Key::Enter]);
    assert_eq!(foot(&mut app), "value: █");
    typed(&mut app, "zz");
    press(&mut app, &[Key::Ctrl('u'), Key::Up]);
    typed(&mut app, "st");
    press(&mut app, &[Key::Backspace]);
    typed(&mut app, "ep a");
    assert_eq!(foot(&mut app), "value: sep a█");
    press(&mut app, &[Key::Enter]);
    assert!(screen(&mut app).contains("Kind [c][sep a     ]"), "{}", screen(&mut app));
    // Enter moved on to the checkbox.
    assert!(foot(&mut app).contains("checkbox open"));
    press(&mut app, &[Key::Enter]);
    assert!(screen(&mut app).contains("[x] open"));
    let sent = press(&mut app, &[Key::Tab, Key::Enter]);
    assert_eq!(sent, get("/search?kind=sep+a&open=1", 2));
}

#[test]
fn an_input_left_with_escape_keeps_its_value() {
    let mut app = home();
    press(&mut app, &[Key::Tab, Key::Tab, Key::Enter]);
    typed(&mut app, "dropped");
    press(&mut app, &[Key::Esc]);
    assert!(screen(&mut app).contains("Kind [c][          ]"));
    // The box unchecked sends nothing.
    let sent = press(&mut app, &[Key::Tab, Key::Tab, Key::Enter]);
    assert_eq!(sent, get("/search?kind=", 2));
}

#[test]
fn a_post_form_needs_its_required_field_and_goes_to_the_buttons_address() {
    let mut app = home();
    press(&mut app, &[Key::Tab; 6]);
    assert!(foot(&mut app).contains("button submit"));
    assert_eq!(press(&mut app, &[Key::Enter]), []);
    assert_eq!(foot(&mut app), "reason is required");
    press(&mut app, &[Key::BackTab, Key::Enter]);
    typed(&mut app, "why?");
    press(&mut app, &[Key::Enter]);
    assert!(foot(&mut app).contains("button submit"));
    let field = |n: &str, v: &str| (n.to_owned(), v.to_owned());
    let pause = press(&mut app, &[Key::Enter]);
    let form = vec![field("back", "/"), field("reason", "why?"), field("op", "pause")];
    assert_eq!(
        pause,
        [Effect::Fetch { id: 2, request: Request::Post { url: "/agents/pm/pause".into(), form } }]
    );
    press(&mut app, &[Key::Tab]);
    assert!(foot(&mut app).contains("button /agents/pm/kill"));
    let kill = press(&mut app, &[Key::Enter]);
    let form = vec![field("back", "/"), field("reason", "why?")];
    assert_eq!(
        kill,
        [Effect::Fetch { id: 3, request: Request::Post { url: "/agents/pm/kill".into(), form } }]
    );
    // The answer is the page fleetd sends the browser back to.
    answer(&mut app, &kill, "/", 200, HOME);
    assert!(screen(&mut app).contains("[i][                    ]"), "{}", screen(&mut app));
}

#[test]
fn a_link_to_another_site_is_not_followed() {
    let mut app = home();
    assert_eq!(press(&mut app, &[Key::BackTab, Key::Enter]), []);
    assert_eq!(foot(&mut app), "https://example.com/x is not a page of the dashboard");
}

#[test]
fn the_page_scrolls_and_text_is_found() {
    let mut app = home();
    app.handle(Event::Resize(6, 60));
    let top = |app: &mut App| screen(app).lines().nth(2).unwrap_or_default().to_owned();
    assert_eq!(top(&mut app), "   1 Fleet");
    typed(&mut app, "2j");
    assert!(foot(&mut app).contains("3/"));
    typed(&mut app, "kG");
    assert!(screen(&mut app).contains("elsewhere"));
    assert!(foot(&mut app).ends_with("? help"));
    typed(&mut app, "g");
    assert_eq!(top(&mut app), "   1 Fleet");
    press(
        &mut app,
        &[Key::PageDown, Key::PageDown, Key::PageUp, Key::Down, Key::Up, Key::End, Key::Home],
    );
    press(&mut app, &[Key::Ctrl('d'), Key::Ctrl('u')]);
    assert_eq!(top(&mut app), "   1 Fleet");
}

#[test]
fn text_is_found_and_tab_starts_from_the_screen() {
    let mut app = home();
    app.handle(Event::Resize(6, 60));
    typed(&mut app, "/SEVEN");
    assert_eq!(foot(&mut app), "find: SEVEN█");
    press(&mut app, &[Key::Enter]);
    assert_eq!(foot(&mut app), "not found: SEVEN");
    typed(&mut app, "/seven");
    press(&mut app, &[Key::Enter]);
    assert!(screen(&mut app).contains("• seven"));
    typed(&mut app, "n");
    assert!(screen(&mut app).contains("• seven"));
    typed(&mut app, "gn");
    assert!(screen(&mut app).contains("• seven"));
    typed(&mut app, "GN");
    assert!(screen(&mut app).contains("• seven"));
    // Tab moves forward from the cursor, not the top of the viewport.
    typed(&mut app, "g");
    press(&mut app, &[Key::PageDown, Key::Tab]);
    assert!(foot(&mut app).contains("input kind"));
    press(&mut app, &[Key::Tab; 9]);
    press(&mut app, &[Key::BackTab; 4]);
    for line in app.frame() {
        assert!(crate::style::width(&line) <= 60);
    }
}

#[test]
fn help_and_go_to_a_path() {
    let mut app = home();
    typed(&mut app, "?");
    assert!(screen(&mut app).contains("daffy-tui · workspace"));
    typed(&mut app, "x");
    assert!(screen(&mut app).contains("Two agents."));
    typed(&mut app, ":nope");
    press(&mut app, &[Key::Esc]);
    assert_eq!(typed(&mut app, ":alerts"), []);
    assert_eq!(foot(&mut app), "go to: alerts█");
    assert_eq!(press(&mut app, &[Key::Enter]), get("/alerts", 2));
    typed(&mut app, ":/agents/pm");
    assert_eq!(press(&mut app, &[Key::Enter]), get("/agents/pm", 3));
}

#[test]
fn only_the_newest_fetch_is_shown_and_a_failure_is_said() {
    let mut app = home();
    let first = app.open("/alerts");
    let second = app.open("/boom");
    assert_eq!(answer(&mut app, &first, "/alerts", 200, ALERTS), []);
    assert!(screen(&mut app).contains("Two agents."));
    let [Effect::Fetch { id, .. }] = second[..] else { panic!() };
    app.handle(Event::Loaded { id, result: Err("no answer from the dashboard".into()) });
    assert_eq!(foot(&mut app), "no answer from the dashboard");
    assert!(screen(&mut app).contains("Two agents."));
    let third = app.open("/nope");
    answer(&mut app, &third, "/nope", 404, "<h1>No such page</h1>");
    assert_eq!(foot(&mut app), "HTTP 404");
    assert!(screen(&mut app).contains("No such page"));
}

#[test]
fn the_stream_patches_the_page_shown_and_no_other() {
    let mut app = home();
    let patch = r#"{"id":"events","op":"prepend","html":"<li id=\"ev-8\">eight</li>"}"#;
    app.handle(Event::Patch { id: 9, json: patch.into() });
    assert!(!screen(&mut app).contains("eight"));
    app.handle(Event::Patch { id: 1, json: patch.into() });
    let updated = screen(&mut app);
    assert!(updated.contains("• eight") && updated.find("• eight") < updated.find("• seven"));
    app.handle(Event::Live { id: 9, on: true });
    assert!(screen(&mut app).contains("live: off"));
    app.handle(Event::Live { id: 1, on: true });
    assert!(screen(&mut app).lines().next().unwrap().contains(" live "));
    app.handle(Event::Live { id: 1, on: false });
    assert!(screen(&mut app).contains("live: disconnected"));
}

#[test]
fn reload_keeps_the_place_and_what_was_open() {
    let mut app = home();
    app.handle(Event::Resize(8, 60));
    press(&mut app, &[Key::Tab, Key::Enter]);
    typed(&mut app, "jj");
    let before = screen(&mut app);
    let again = typed(&mut app, "r");
    assert_eq!(again, get("/", 2));
    answer(&mut app, &again, "/", 200, HOME);
    assert_eq!(screen(&mut app), before);
    assert!(before.contains("Hidden text."), "{before}");
}

#[test]
fn the_editor_takes_the_text_and_the_form_sends_what_it_gave_back() {
    let mut app = App::new(24, 80);
    let fetch = app.open("/definitions/pm");
    answer(&mut app, &fetch, "/definitions/pm", 200, EDITOR);
    press(&mut app, &[Key::Tab]);
    assert!(foot(&mut app).contains("editor toml"));
    let edit = press(&mut app, &[Key::Enter]);
    let [Effect::Edit(doc)] = &edit[..] else { panic!("{edit:?}") };
    let key = &doc.key;
    assert_eq!(doc.name, "agent.toml");
    assert_eq!(doc.text, "name = \"pm\"\n");
    app.handle(Event::Edited { key: key.clone(), text: Ok(None) });
    assert_eq!(foot(&mut app), "the editor changed nothing");
    app.handle(Event::Edited { key: key.clone(), text: Err("vi: not found".into()) });
    assert_eq!(foot(&mut app), "vi: not found");
    app.handle(Event::Edited { key: key.clone(), text: Ok(Some("name = \"qa\"\n".into())) });
    assert_eq!(foot(&mut app), "edited: not saved until you press the form's button");
    assert!(screen(&mut app).contains("│ name = \"qa\""));
    // The editor opens again on the edited text.
    let again = press(&mut app, &[Key::Enter]);
    assert_eq!(
        again,
        [Effect::Edit(crate::app::Document { text: "name = \"qa\"\n".into(), ..doc.clone() })]
    );
    let save = press(&mut app, &[Key::Tab, Key::Enter]);
    let form = vec![("toml".to_owned(), "name = \"qa\"\n".to_owned())];
    assert_eq!(
        save,
        [Effect::Fetch { id: 2, request: Request::Post { url: "/definitions/pm".into(), form } }]
    );
}

#[test]
fn q_and_ctrl_c_quit_and_keys_before_a_page_do_nothing() {
    let mut app = App::new(24, 80);
    assert_eq!(press(&mut app, &[Key::Char('r'), Key::Backspace, Key::Tab, Key::Char('n')]), []);
    assert_eq!(screen(&mut app).lines().next(), Some(" DAFFY   daffy"));
    assert_eq!(typed(&mut app, "q"), [Effect::Quit]);
    assert_eq!(press(&mut app, &[Key::Ctrl('c')]), [Effect::Quit]);
    app.handle(Event::Resize(1, 1));
    assert_eq!(app.frame().len(), 3);
}

#[test]
fn the_letters_beside_a_link_or_a_control_use_it() {
    let mut app = home();
    assert!(foot(&mut app).contains("f hints"));
    // A folded part opens, a checkbox is set, an input asks for its value.
    typed(&mut app, "a");
    assert!(screen(&mut app).contains("▾ show more"), "{}", screen(&mut app));
    typed(&mut app, "o");
    typed(&mut app, "d");
    assert!(screen(&mut app).contains("[d][x] open"), "{}", screen(&mut app));
    typed(&mut app, "c");
    assert_eq!(foot(&mut app), "value: █");
    // A letter typed into the prompt is text, not a hint.
    typed(&mut app, "a");
    press(&mut app, &[Key::Enter]);
    assert!(screen(&mut app).contains("[c][a         ]"), "{}", screen(&mut app));
    // A button gets the focus and waits for Enter.
    assert_eq!(typed(&mut app, "m"), []);
    assert_eq!(foot(&mut app), "Enter presses this button");
    assert_eq!(typed(&mut app, "z"), []);
    assert_eq!(foot(&mut app), "no [z] in this buffer");
}

#[test]
fn a_page_of_many_targets_has_longer_labels_and_a_far_one_is_scrolled_to() {
    let mut app = App::new(8, 60);
    let links = (0..30)
        .map(|n| format!("<p><a href=\"/p{n}\">page {n}</a></p>"))
        .collect::<Vec<_>>()
        .join("\n");
    let fetch = app.open("/");
    answer(&mut app, &fetch, "/", 200, &links);
    assert!(screen(&mut app).contains("[aa]page 0"), "{}", screen(&mut app));
    assert_eq!(typed(&mut app, "c"), []);
    assert_eq!(foot(&mut app), "[c…]  Esc to drop");
    // Another key drops the letters typed.
    press(&mut app, &[Key::Esc]);
    assert_eq!(typed(&mut app, "a"), []);
    assert_eq!(typed(&mut app, "c"), get("/p1", 2));
    assert_eq!(typed(&mut app, "zz"), []);
    assert_eq!(foot(&mut app), "no [zz] in this buffer");
    // The Pause button of a long page: the focus goes to it, and the page with it.
    let long = format!("{links}<form method=\"post\" action=\"/x\"><button>Pause</button></form>");
    let fetch = app.open("/long");
    answer(&mut app, &fetch, "/long", 200, &long);
    assert_eq!(typed(&mut app, "da"), []);
    assert!(screen(&mut app).contains("[da][ Pause ]"), "{}", screen(&mut app));
}
