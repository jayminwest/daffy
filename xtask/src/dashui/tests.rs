use std::collections::BTreeSet;

use serde_json::json;

use super::budget::Budget;
use super::*;

const PAGE: &str = "crates/fleetd/src/features/dashboard/page.rs";
const UI_MOD: &str = "crates/fleetd/src/features/dashboard/ui/mod.rs";
const SPEC_TEXT: &str = "# x\n\n### Class vocabulary\n\n| class | on |\n|---|---|\n| `g`, `id`, `wide` | table |\n| `h0` to `h2`, `gray` | mark |\n\n### Settings\n\n| `nope` | |\n";
const UI_SRC: &str = "fn table() -> String { format!(\"<table class=\\\"g{}\\\">\", class()) }\nfn class() -> &'static str {\n    if true { \" wide\" } else { \"\" }\n}\nconst ABSENT: &str = \"<span class=\\\"gray\\\">-</span>\";\n";
const CSS_TEXT: &str = ".g { padding: var(--s2) var(--s3); }\n.wide { margin: 0 0 0 var(--indent); }\n.gray { gap: calc(-1 * var(--s1)); }\n";

fn inputs(page: &str, css: &str) -> Inputs {
    Inputs {
        rust: vec![(PAGE.to_owned(), page.to_owned()), (UI_MOD.to_owned(), UI_SRC.to_owned())],
        css: css.to_owned(),
        js: String::new(),
        spec: SPEC_TEXT.to_owned(),
    }
}

fn verdict(page: &str, css: &str, budget: &serde_json::Value) -> budget::Verdict {
    Budget::parse(budget).unwrap().evaluate(&measure(&inputs(page, css)))
}

#[test]
fn a_table_literal_added_to_a_page_fails_with_its_file_line_and_component() {
    let page = "fn a() -> String {\n    // <table> in a comment\n    \"<table>\".into()\n}\n";
    let v = verdict(page, CSS_TEXT, &json!({}));
    assert_eq!(v.errors.len(), 2, "{:?}", v.errors);
    assert!(
        v.errors[0]
            .starts_with(&format!("{PAGE}: 1 markup literals outside ui/, over its budget of 0"))
    );
    assert_eq!(
        v.errors[1],
        format!("{PAGE}:3: `<table`: use ui::table (data table) or ui::kv (key-value list)")
    );
    assert_eq!(verdict(page, CSS_TEXT, &json!({"markup": {PAGE: 1}})).errors, Vec::<String>::new());
}

#[test]
fn counts_below_the_budget_pass_and_say_how_to_tighten() {
    let page = "fn a() -> Html { Html::trusted(\"<pre>\") }\n";
    let raw = json!({"markup": {PAGE: 3, "gone.rs": 2}, "trusted": {PAGE: 1}, "id_rules": ["#x"]});
    let v = verdict(page, CSS_TEXT, &raw);
    assert!(v.errors.is_empty(), "{:?}", v.errors);
    assert_eq!(
        v.tighten,
        [
            format!("markup {PAGE}: 3 -> 1"),
            "markup gone.rs: 2 -> 0".to_owned(),
            "id_rules: `#x` is gone".to_owned()
        ]
    );
    let tight = Budget::parse(&raw).unwrap().tightened(&measure(&inputs(page, CSS_TEXT)));
    let want = json!({"markup": {PAGE: 1}, "trusted": {PAGE: 1}, "id_rules": []});
    assert_eq!(tight, Budget::parse(&want).unwrap());
    assert_eq!(Budget::parse(&serde_json::from_str(&tight.to_json()).unwrap()).unwrap(), tight);
}

#[test]
fn a_ui_class_needs_a_css_rule_and_a_spec_row_and_every_css_class_a_writer() {
    let css = format!("{CSS_TEXT}.dead {{ color: red; }}\n");
    let page = "const C: &str = \"<span class=\\\"wide gray\\\">\";\n";
    let found = measure(&inputs(page, &css));
    let keys = |s: &str| found.lists.get(s).map(|m| m.keys().cloned().collect::<Vec<_>>());
    // `g` and ` wide` (from the ui's `fn class`) are styled and in the spec.
    assert_eq!(keys("unstyled_ui_classes"), None);
    assert_eq!(keys("dead_css_classes"), Some(vec!["dead".to_owned()]));
    assert_eq!(keys("off_spec_classes"), Some(vec!["dead".to_owned()]));
    assert_eq!(found.lists["dead_css_classes"]["dead"], format!("{CSS}:4"));
    let unstyled = measure(&inputs(page, ".g { color: red; }\n.gray {}\n"));
    assert!(unstyled.lists["unstyled_ui_classes"].contains_key("wide"));
}

#[test]
fn a_page_id_rule_spacing_off_the_tokens_and_a_page_wrap_rule_are_listed() {
    let css = format!(
        "{CSS_TEXT}/* .no {{ padding: 1px }} */\n@media (max-width: 699px) {{\n  #summary td {{ white-space: normal; padding: 6px var(--s2); }}\n  .g td {{ overflow-wrap: anywhere; }}\n}}\n"
    );
    let found = measure(&inputs("", &css));
    let keys = |s: &str| found.lists[s].keys().cloned().collect::<Vec<_>>();
    let rule = "@media (max-width: 699px) #summary td";
    assert_eq!(keys("id_rules"), [rule]);
    assert_eq!(keys("off_token_spacing"), [format!("{rule} {{ padding }}")]);
    assert_eq!(keys("page_wrap_rules"), [rule]);
    assert_eq!(found.lists["id_rules"][rule], format!("{CSS}:6"));
}

#[test]
fn spacing_on_the_tokens_is_zero_auto_a_token_a_calc_of_tokens_or_the_indent() {
    for ok in [
        "0",
        "var(--s3) auto",
        "calc(-1 * var(--s1))",
        "0 0 0 var(--indent)",
        "var(--s2) !important",
    ] {
        assert!(css::on_tokens(ok), "{ok}");
    }
    for bad in ["4px", "var(--s2) 6px", "calc(var(--s1) + 1px)", "0.5em", "var(--x)", "0 0 0 2ch"] {
        assert!(!css::on_tokens(bad), "{bad}");
    }
}

#[test]
fn a_style_attribute_fails_with_no_budget_and_test_code_is_not_read() {
    let page = "const S: &str = \"<p style=\\\"color:red\\\">\";\n#[cfg(test)]\nmod tests {\n    const T: &str = \"<table class=\\\"zz\\\" style=''>\";\n}\n";
    let found = measure(&inputs(page, CSS_TEXT));
    assert_eq!(found.hard.len(), 1, "{:?}", found.hard);
    assert!(found.hard[0].starts_with(&format!("{PAGE}:1: a style attribute")));
    // The page's own `<p` counts; nothing of the test block does.
    assert_eq!(found.markup[PAGE], [(1, "<p")]);
    assert!(!found.lists.contains_key("off_spec_classes"));
}

#[test]
fn every_element_a_page_writes_counts_as_markup_but_a_placeholder_in_a_hint_does_not() {
    let page = "fn a() -> String {\n    format!(\"<h1>{}</h1>\", 1)\n}\nconst B: &str = \"</p>\";\nconst C: &str = \"daffy proc add <name> <file>\";\nconst D: &str = \"<pre\";\nconst E: &str = \"<a\";\n";
    let found = measure(&inputs(page, CSS_TEXT));
    assert_eq!(found.markup[PAGE], [(2, "<h1"), (4, "<p"), (6, "<pre"), (7, "<a")]);
    let v = verdict(page, CSS_TEXT, &json!({}));
    assert!(
        v.errors.iter().any(|e| e == &format!("{PAGE}:2: `<h1`: use a ui builder: block (title, heading, section, list), notice (para, status, Line), inline (link, tone), fields, control")),
        "{:?}",
        v.errors
    );
    assert_eq!(rust::element("<sub-1001>"), None);
    assert_eq!(rust::element("x <b>y</b>"), Some("<b"));
}

#[test]
fn a_page_that_makes_an_html_counts_but_a_value_of_one_does_not() {
    let page = "fn a(v: Value) -> Html {\n    match v {\n        Value::Html(h) => h,\n        _ => Html(String::new()),\n    }\n}\nfn b() -> Html { Html::trusted(x) }\nfn c() -> MyHtml { MyHtml(1) }\n";
    let found = measure(&inputs(page, CSS_TEXT));
    assert_eq!(found.trusted[PAGE], [(4, "Html("), (7, "Html::trusted(")]);
    let v = verdict(page, CSS_TEXT, &json!({}));
    assert!(
        v.errors[0].starts_with(&format!("{PAGE}: 2 Html constructions outside ui/")),
        "{:?}",
        v.errors
    );
}

fn with_ui(ui: &str) -> Measured {
    let mut i = inputs("", CSS_TEXT);
    i.rust.push(("crates/fleetd/src/features/dashboard/ui/x.rs".to_owned(), ui.to_owned()));
    measure(&i)
}

#[test]
fn a_ui_builder_that_takes_markup_as_a_string_fails_with_no_budget() {
    let bad = [
        (
            "pub(in super::super) fn wrap(id: Option<&str>, body: &str) -> Html {\n    Html(format!(\"<div>{}</div>\", escape(body)))\n}\n",
            "`wrap` takes markup as a string (`body: &str`, named for markup)",
        ),
        (
            "pub fn b(label: &str) -> Html {\n    Html(format!(\"<b>{label}</b>\"))\n}\n",
            "`b` takes markup as a string (`label: &str`, put in the output unescaped)",
        ),
        (
            "pub fn c<'a>(n: u8, label: &'a str) -> Html {\n    Html(format!(\"<b>{}{}</b>\", n, label))\n}\n",
            "(`label: &'a str`, put in the output unescaped)",
        ),
        (
            "impl T {\n    pub fn d(mut self, s: impl Into<String>) -> Self {\n        self.0.push_str(s);\n        self\n    }\n}\n",
            "(`s: impl Into<String>`, put in the output unescaped)",
        ),
    ];
    for (src, want) in bad {
        let found = with_ui(src);
        assert_eq!(found.hard.len(), 1, "{src}: {:?}", found.hard);
        assert!(found.hard[0].contains(want), "{src}: {:?}", found.hard);
        assert!(
            found.hard[0].starts_with("crates/fleetd/src/features/dashboard/ui/x.rs:"),
            "{:?}",
            found.hard
        );
    }
    let good = [
        "pub fn a(label: &str) -> Html {\n    Html(format!(\"<b>{}</b>\", escape(label)))\n}\n",
        "pub fn b(id: &str) -> Html {\n    let id = escape(id);\n    Html(format!(\"<span id=\\\"{id}\\\"></span>\"))\n}\n",
        "pub fn c(name: &str, v: f64) -> Html {\n    title(&format!(\"{name}: {v}\"))\n}\n",
        "pub fn d(body: &Html) -> Html {\n    Html(format!(\"<div>{body}</div>\"))\n}\n",
        "fn e(body: &str) -> Html {\n    Html(body.to_owned())\n}\n",
        "pub fn f(main: &str) -> String {\n    format!(\"<main>{main}</main>\")\n}\n",
        "pub fn g(action: &str, body: &Html) -> Html {\n    form(\"post\", action, body)\n}\n",
    ];
    for src in good {
        assert_eq!(with_ui(src).hard, Vec::<String>::new(), "{src}");
    }
}

#[test]
fn the_vocabulary_is_the_class_column_with_its_ranges() {
    let want: BTreeSet<String> =
        ["g", "id", "wide", "h0", "h1", "h2", "gray"].map(str::to_owned).into();
    assert_eq!(spec::vocabulary(SPEC_TEXT), want);
    let found = measure(&Inputs { spec: String::new(), ..inputs("", CSS_TEXT) });
    assert!(found.hard.iter().any(|e| e.contains("Class vocabulary")), "{:?}", found.hard);
}

#[test]
fn the_budget_file_refuses_unknown_keys_spent_counts_and_lists_of_non_strings() {
    let err =
        Budget::parse(&json!({"markups": {}, "markup": {"a.rs": 0}, "id_rules": [1]})).unwrap_err();
    assert_eq!(err.len(), 3, "{err:?}");
}

#[test]
fn literals_unescape_and_class_names_come_from_attributes_and_bare_literals() {
    assert_eq!(
        rust::unescape(
            r#"a\"b\\c\
        d"#
        ),
        "a\"b\\cd"
    );
    assert_eq!(
        rust::attr_classes("<td class=\"num {x} wide\"><p class='a'>"),
        ["num", "wide", "a"]
    );
    assert_eq!(rust::class_tokens("ln {t}"), ["ln"]);
    assert_eq!(rust::class_tokens("show all (4 KB)"), Vec::<String>::new());
    let js: Vec<String> =
        rust::js_classes("x.className = s ? \"grn\" : 'red';").into_iter().collect();
    assert_eq!(js, ["grn", "red"]);
}
