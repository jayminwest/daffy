//! `plugin::check` (`core/harness.md`, "Functions"): compile a plug-in's
//! source with the sandbox's engine (`QuickJS`) and run none of it. It
//! runs in the caller's process, agentd's at load or fleetd's at a save,
//! under a 64 MB limit and a 1 s interrupt, so source that breaks out of
//! the function body cannot hold the caller.

use std::time::{Duration, Instant};

use rquickjs::{Coerced, Context, Ctx, Function, Runtime};

use crate::definition::{Definition, FieldError};

/// The memory of one check.
const MEMORY: usize = 64 << 20;
/// The longest one check runs JavaScript.
const INTERRUPT: Duration = Duration::from_secs(1);

/// Gives the compile error as `<error> at line <n>:<col>`, or `null`. The
/// constructor's wrapper puts the body 2 lines down, and an error past its
/// last line is at the end of the source.
const COMPILE: &str = r"(function (source) {
  try { new Function('input', source); return null; } catch (e) {
    const at = /:(\d+):(\d+)/.exec(String(e.stack || ''));
    if (!at) { return String(e); }
    const line = Math.max(1, at[1] - 2);
    if (line > source.split('\n').length) { return String(e) + ' at the end of the source'; }
    return String(e) + ' at line ' + line + ':' + at[2];
  }
})";

/// Compiles `source` as the body of a function of `input` and runs none
/// of it.
///
/// # Errors
///
/// The syntax error, with its line in the source when `QuickJS` gives one.
pub fn check(source: &str) -> Result<(), String> {
    sandbox(|ctx| {
        let compile: Function = ctx.eval(COMPILE).map_err(|e| e.to_string())?;
        match compile.call::<_, Option<String>>((source,)) {
            Ok(None) => Ok(()),
            Ok(Some(error)) => Err(error),
            Err(e) => Err(error_text(&ctx, e)),
        }
    })
}

/// Runs `f` in a fresh `QuickJS` context under the check's memory limit
/// and interrupt, with no host functions and no module loader.
pub(crate) fn sandbox<T>(f: impl FnOnce(Ctx<'_>) -> Result<T, String>) -> Result<T, String> {
    let failed = |e: rquickjs::Error| format!("cannot start QuickJS: {e}");
    let rt = Runtime::new().map_err(failed)?;
    rt.set_memory_limit(MEMORY);
    let deadline = Instant::now() + INTERRUPT;
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() > deadline)));
    let ctx = Context::full(&rt).map_err(failed)?;
    ctx.with(f)
}

/// The text of `e`: the pending exception's, as `String(e)`, for an
/// exception.
pub(crate) fn error_text(ctx: &Ctx<'_>, e: rquickjs::Error) -> String {
    match e {
        rquickjs::Error::Exception => ctx
            .catch()
            .get::<Coerced<String>>()
            .map_or_else(|e| format!("an exception that has no text: {e}"), |s| s.0),
        e => e.to_string(),
    }
}

/// The compile error of each plug-in of `def`, a JS hook's or
/// `context.js`: `<field>: the JS does not compile: <error at line:col>.`
#[must_use]
pub fn check_definition(def: &Definition) -> Vec<FieldError> {
    let failed = |field: &str, e: String| {
        FieldError::new(field, None, format!("the JS does not compile: {e}"), None)
    };
    let mut errors = Vec::new();
    for (point, hooks) in &def.hooks.points {
        for (i, hook) in hooks.iter().enumerate() {
            if let Some(Err(e)) = hook.js.as_deref().map(check) {
                errors.push(failed(&format!("hooks.{}[{i}].js", point.as_str()), e));
            }
        }
    }
    if let Some(Err(e)) = def.context.js.as_deref().map(check) {
        errors.push(failed("context.js", e));
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_compiles_and_runs_nothing() {
        assert_eq!(check("return { verdict: 'allow' };"), Ok(()));
        assert_eq!(check("while (true) {}"), Ok(()), "a loop compiles; it never runs");
        let e = check("const a = 1;\nreturn {;").unwrap_err();
        assert!(e.starts_with("SyntaxError"), "{e}");
        assert!(e.contains("at line 2:"), "{e}");
        assert!(check("return {").unwrap_err().ends_with("at the end of the source"));
        // Text that closes the function body early cannot hold the caller.
        let started = Instant::now();
        let _ = check("}); while (true) {} (function () {");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }

    #[test]
    fn a_definition_whose_plugin_does_not_compile_names_the_field_and_line() {
        let text = "name = \"pm\"\nidentity = \"x\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n\
                    [context]\njs = 'return { system: input.default };'\n\
                    [[hooks.pre_step]]\nname = \"ok\"\njs = 'return { verdict: \"allow\" };'\n\
                    [[hooks.pre_step]]\nname = \"broken\"\njs = '''\nconst a = 1;\nreturn {;'''\n";
        let def = crate::definition::parse(text).unwrap();
        let errors = check_definition(&def);
        assert_eq!(errors.len(), 1, "{errors:?}");
        let line = errors[0].to_string();
        assert!(
            line.starts_with("hooks.pre_step[1].js: the JS does not compile: SyntaxError"),
            "{line}"
        );
        assert!(line.ends_with("at line 2:9."), "{line}");
    }
}
