use super::*;

const NONE: [String; 0] = [];

fn cfg(budgets: &[(&str, u64, &str)]) -> Config {
    Config {
        limit: 450,
        hard_cap: 750,
        test_limit: 600,
        budgets: budgets
            .iter()
            .map(|&(p, l, r)| (p.to_owned(), Budget { limit: l, reason: r.to_owned() }))
            .collect(),
    }
}

fn prod(path: &str, count: u64) -> Measured {
    Measured { path: path.to_owned(), is_test: false, count, inline_test: 0 }
}

fn test_file(path: &str, count: u64) -> Measured {
    Measured { path: path.to_owned(), is_test: true, count, inline_test: 0 }
}

fn measured(sources: &[(&str, &str)]) -> Vec<(String, bool, u64, u64)> {
    let sources: Vec<(String, String)> =
        sources.iter().map(|&(p, s)| (p.to_owned(), s.to_owned())).collect();
    measure(&sources).into_iter().map(|m| (m.path, m.is_test, m.count, m.inline_test)).collect()
}

#[test]
fn a_file_is_test_only_by_its_cfg_test_declaration_not_by_its_name() {
    let two = "// c\nfn a() {}\n";
    let got = measured(&[
        ("crates/a/src/lib.rs", "#[cfg(test)]\nmod tests;\nmod live;\n"),
        ("crates/a/src/live/mod.rs", "mod tests;\n"),
        ("crates/a/src/live/tests/mod.rs", two),
        ("crates/a/src/live/x_tests.rs", two),
        ("crates/a/src/tests/deep/more.rs", two),
        ("crates/a/src/tests/mod.rs", two),
        ("crates/a/src/unit.rs", "#[cfg(test)]\n#[path = \"unit_tests.rs\"]\nmod tests;\n"),
        ("crates/a/src/unit/child.rs", "#[cfg(test)]\nmod tests;\n"),
        ("crates/a/src/unit/child/tests.rs", two),
        ("crates/a/src/unit_tests.rs", two),
        ("crates/a/tests/it.rs", two),
    ]);
    let kinds: Vec<(&str, bool, u64)> = got.iter().map(|(p, t, n, _)| (&p[9..], *t, *n)).collect();
    assert_eq!(
        kinds,
        [
            ("src/lib.rs", false, 3),
            ("src/live/mod.rs", false, 1),
            ("src/live/tests/mod.rs", false, 1),
            ("src/live/x_tests.rs", false, 1),
            ("src/tests/deep/more.rs", true, 2),
            ("src/tests/mod.rs", true, 2),
            ("src/unit.rs", false, 3),
            ("src/unit/child.rs", false, 2),
            ("src/unit/child/tests.rs", true, 2),
            ("src/unit_tests.rs", true, 2),
            ("tests/it.rs", true, 2),
        ]
    );
}

#[test]
fn a_path_attribute_that_leaves_the_directory_marks_nothing() {
    let got = measured(&[
        ("crates/a/src/lib.rs", "#[cfg(test)]\n#[path = \"../other.rs\"]\nmod t;\n"),
        ("crates/a/other.rs", "fn a() {}\n"),
    ]);
    assert!(got.iter().all(|(_, is_test, _, _)| !is_test));
}

#[test]
fn inline_tests_are_measured_apart_from_production_code() {
    let got = measured(&[("xtask/src/a.rs", "fn a() {}\n#[cfg(test)]\nmod tests {\n\n}\n")]);
    assert_eq!(got, [("xtask/src/a.rs".to_owned(), false, 1, 4)]);
}

#[test]
fn holds_production_and_test_files_to_their_defaults() {
    assert_eq!(evaluate(&[prod("a.rs", 450), test_file("t.rs", 600)], &cfg(&[])), NONE);
    let over = evaluate(&[prod("a.rs", 451), test_file("t.rs", 601)], &cfg(&[]));
    assert_eq!(over.len(), 2);
    assert!(over[0].contains("450-SLOC limit"));
    assert!(over[1].contains("600-lines limit"));
}

#[test]
fn holds_inline_tests_to_the_test_limit_whatever_the_budget() {
    let mut f = prod("a.rs", 10);
    f.inline_test = 600;
    assert_eq!(evaluate(std::slice::from_ref(&f), &cfg(&[])), NONE);
    f.inline_test = 601;
    f.count = 500;
    let errors = evaluate(&[f], &cfg(&[("a.rs", 500, "state machine")]));
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("601 lines of inline tests"));
}

#[test]
fn holds_a_budgeted_file_to_its_budget_and_the_budget_to_the_hard_cap() {
    let budget = cfg(&[("a.rs", 600, "state machine")]);
    assert_eq!(evaluate(&[prod("a.rs", 600)], &budget), NONE);
    assert!(evaluate(&[prod("a.rs", 601)], &budget)[0].contains("budget of 600"));
    let too_high = evaluate(&[prod("a.rs", 700)], &cfg(&[("a.rs", 800, "too big")]));
    assert!(too_high.iter().any(|e| e.contains("hard_cap")));
    let test_budget = cfg(&[("t.rs", 800, "one table")]);
    assert_eq!(evaluate(&[test_file("t.rs", 800)], &test_budget), NONE);
    assert!(
        evaluate(&[prod("a.rs", 500)], &cfg(&[("a.rs", 400, "low")]))[0].contains("budget of 400")
    );
}

#[test]
fn fails_stale_budget_entries() {
    let budgets = cfg(&[("a.rs", 600, "old"), ("g.rs", 600, "x"), ("t.rs", 700, "y")]);
    let stale = evaluate(&[prod("a.rs", 450), test_file("t.rs", 600)], &budgets);
    assert_eq!(stale.len(), 3);
    assert!(stale.iter().all(|e| e.contains("stale")));
}

#[test]
fn parses_valid_and_rejects_invalid_configs() {
    let good = serde_json::json!({
        "limit": 450,
        "hard_cap": 750,
        "test_limit": 600,
        "budgets": { "a.rs": { "limit": 500, "reason": "cohesive" } }
    });
    let parsed = parse_config(&good).unwrap();
    assert_eq!(parsed.limit, 450);
    assert_eq!(parsed.budgets["a.rs"].reason, "cohesive");

    let bad = serde_json::json!({
        "limit": 500,
        "hard_cap": 400,
        "test_limit": 0,
        "budgets": {
            "a.rs": { "limit": 550, "reason": "  " },
            "b.rs": { "limit": 0, "reason": "x" }
        }
    });
    let errs = parse_config(&bad).unwrap_err();
    assert!(errs.iter().any(|e| e.contains("hard_cap")));
    assert!(errs.iter().any(|e| e.contains("test_limit")));
    assert!(errs.iter().any(|e| e.contains("reason")));
    assert!(errs.iter().any(|e| e.contains("`b.rs`")));

    let non_obj = serde_json::json!({
        "limit": 450,
        "hard_cap": 750,
        "test_limit": 600,
        "budgets": []
    });
    assert!(parse_config(&non_obj).unwrap_err()[0].contains("must be an object"));
}
