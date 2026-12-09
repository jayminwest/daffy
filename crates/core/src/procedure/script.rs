//! [`check_script`] (`core/procedure.md`, "Functions"): compile a
//! procedure file as an ES module in the sandbox's engine (`QuickJS`) and
//! check its default export, running none of it.
//!
//! The file is compiled whole, the meta header too, so `QuickJS`'s lines
//! are the file's. The default export is found by linking: a second
//! module imports `default` from the file, then a name that a third,
//! empty module never exports. Linking checks the imports in order and
//! stops at the first it cannot find, so it always fails before any
//! module body runs, and its error says which import it was.

use rquickjs::{Coerced, Ctx, Module, Value};

use super::MetaError;
use super::literal::Pos;
use crate::plugin::check::{error_text, sandbox};

/// The field of a script error (`script: <line>:<col>: <problem>.`).
pub const SCRIPT: &str = "script";

/// The procedure file's module name, in `QuickJS`'s stack lines.
const NAME: &str = "script";
/// A module with no exports.
const EMPTY: &str = "daffy:empty";
/// The module whose linking checks the default export.
const PROBE: &str = "import d from 'script';\nimport { never } from 'daffy:empty';\n";

/// Compiles `text`, a whole procedure file, as a module and checks that
/// it has a default export. Runs no JS of it: no top-level statement, no
/// function.
///
/// # Errors
///
/// A [`MetaError`] of field [`SCRIPT`]: the compile error at its line
/// and column, an `import` (the sandbox has no modules), or no default
/// export.
pub fn check_script(text: &str) -> Result<(), MetaError> {
    let error = |pos, problem: String, valid: Option<&str>| {
        MetaError::new(SCRIPT, pos, problem, valid.map(str::to_owned))
    };
    let outcome = sandbox(|ctx| {
        if let Err(e) = Module::declare(ctx.clone(), NAME, text) {
            return Ok(Err(compile_error(&ctx, &e)));
        }
        let declared = Module::declare(ctx.clone(), EMPTY, "")
            .and_then(|_| Module::declare(ctx.clone(), "daffy:probe", PROBE));
        let linked = declared.and_then(|probe| probe.eval().map(drop));
        let e = match linked {
            Ok(()) => return Err("the default-export probe linked".to_owned()),
            Err(e) => error_text(&ctx, e),
        };
        Ok(Ok(!e.contains("'default'")))
    });
    match outcome {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(error(
            end(text),
            "the script has no default export".into(),
            Some("export default async function (input) { ... }"),
        )),
        Ok(Err((pos, problem))) if problem.contains("could not load module") => {
            Err(error(pos, problem, Some("no import: the sandbox has no modules")))
        }
        Ok(Err((pos, problem))) => Err(error(pos, problem, None)),
        Err(problem) => Err(error(Pos { line: 1, col: 1 }, problem, None)),
    }
}

/// The text and the place of a compile error: the line and column of the
/// stack's `script:<line>:<col>`, else line 1.
fn compile_error(ctx: &Ctx<'_>, e: &rquickjs::Error) -> (Pos, String) {
    let at = |stack: &str| {
        let rest = &stack[stack.find("script:")? + NAME.len() + 1..];
        let mut nums = rest.split(':').map(|n| {
            let digits: String = n.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u32>().ok()
        });
        Some(Pos { line: nums.next()??, col: nums.next()?? })
    };
    if !matches!(e, rquickjs::Error::Exception) {
        return (Pos { line: 1, col: 1 }, e.to_string());
    }
    let caught: Value = ctx.catch();
    let text = caught.get::<Coerced<String>>().map_or_else(|e| e.to_string(), |s| s.0);
    let stack = caught
        .as_object()
        .and_then(|o| o.get::<_, Coerced<String>>("stack").ok())
        .map(|s| s.0)
        .unwrap_or_default();
    (at(&stack).unwrap_or(Pos { line: 1, col: 1 }), text)
}

/// The place just after the last character of `text`.
fn end(text: &str) -> Pos {
    let last = text.trim_end();
    let line = last.lines().count().max(1);
    let col = last.lines().last().map_or(0, |l| l.chars().count()) + 1;
    Pos {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        col: u32::try_from(col).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "// review\nexport const meta = { name: \"r\" };\n";

    fn check(script: &str) -> Result<(), String> {
        check_script(&format!("{HEAD}{script}")).map_err(|e| e.to_string())
    }

    #[test]
    fn a_script_with_a_default_export_passes_and_runs_nothing() {
        assert_eq!(check("export default async function (input) { return 1; }\n"), Ok(()));
        // Top-level code that would throw, or loop, never runs.
        let throws = "throw new Error('ran');\nexport default async function (input) {}\n";
        assert_eq!(check(throws), Ok(()));
        let started = std::time::Instant::now();
        assert_eq!(check("while (true) {}\nexport default function (input) {}\n"), Ok(()));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
    }

    #[test]
    fn a_compile_error_names_its_line_and_column_in_the_file() {
        let e = check("export default async function (input) {\n  return {;\n}\n").unwrap_err();
        assert!(e.starts_with("script: 4:11: SyntaxError"), "{e}");
        let e = check("export default function (input) {\n").unwrap_err();
        assert!(e.starts_with("script: 4:1: SyntaxError"), "{e}");
        let twice = "export default function (input) {}\nexport default 2;\n";
        assert!(check(twice).unwrap_err().starts_with("script: 4:"), "a second default export");
    }

    #[test]
    fn no_default_export_or_an_import_is_an_error() {
        let e = check("export const x = 1;\n").unwrap_err();
        assert_eq!(
            e,
            "script: 3:20: the script has no default export. \
             Valid: export default async function (input) { ... }."
        );
        let e = check("import fs from 'fs';\nexport default function (input) {}\n").unwrap_err();
        assert!(e.contains("could not load module 'fs'"), "{e}");
        assert!(e.ends_with("Valid: no import: the sandbox has no modules."), "{e}");
        // The probe's own modules are declared after the file: it cannot import them.
        let e = check("import 'daffy:empty';\nexport default function (input) {}\n").unwrap_err();
        assert!(e.contains("could not load module"), "{e}");
    }
}
