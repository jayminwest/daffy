//! Which files compile only under `cfg(test)`: a crate's integration tests
//! (`<crate>/tests/`), the file of a `#[cfg(test)] mod name;` declaration and
//! the modules below it. A file's name or directory alone decides nothing.

use std::collections::BTreeSet;

use super::sloc::TestMod;

#[derive(Debug, Default)]
pub struct TestOnly {
    files: BTreeSet<String>,
    dirs: Vec<String>,
}

impl TestOnly {
    /// Records the file that `decl`, found in `parent`, names, if it is one of `known`.
    pub fn declare(&mut self, parent: &str, decl: &TestMod, known: &BTreeSet<&str>) {
        for file in candidates(parent, decl) {
            if known.contains(file.as_str()) {
                let stem = file.strip_suffix("/mod.rs").or_else(|| file.strip_suffix(".rs"));
                self.dirs.push(format!("{}/", stem.unwrap_or(&file)));
                self.files.insert(file);
            }
        }
    }

    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        is_integration_test(path)
            || self.files.contains(path)
            || self.dirs.iter().any(|d| path.starts_with(d.as_str()))
    }
}

/// True for `crates/<name>/tests/**` and `xtask/tests/**`.
fn is_integration_test(path: &str) -> bool {
    let mut seg = path.split('/');
    matches!(
        (seg.next(), seg.next(), seg.next()),
        (Some("crates"), Some(_), Some("tests")) | (Some("xtask"), Some("tests"), Some(_))
    )
}

/// The files `decl` can name. A `#[path]` that leaves the directory names none.
fn candidates(parent: &str, decl: &TestMod) -> Vec<String> {
    let (dir, file) = parent.rsplit_once('/').unwrap_or(("", parent));
    if let Some(path) = &decl.path {
        let path = path.strip_prefix("./").unwrap_or(path);
        if path.split('/').any(|s| s == "..") {
            return Vec::new();
        }
        return vec![join(dir, path)];
    }
    let base = if matches!(file, "mod.rs" | "lib.rs" | "main.rs") {
        dir.to_owned()
    } else {
        join(dir, file.strip_suffix(".rs").unwrap_or(file))
    };
    vec![join(&base, &format!("{}.rs", decl.name)), join(&base, &format!("{}/mod.rs", decl.name))]
}

fn join(dir: &str, rest: &str) -> String {
    if dir.is_empty() { rest.to_owned() } else { format!("{dir}/{rest}") }
}
