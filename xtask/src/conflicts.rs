//! Committed merge-conflict markers, part of check:debt: a tracked text file
//! with a `<<<<<<<` line, then a `=======` line, then a `>>>>>>>` line, each
//! marker at the start of its line as git writes it. Only the whole block
//! counts: a lone `=======` line is a setext heading in Markdown and RST, and
//! a doc or a test may quote a single marker. Untracked files (a mergetool's
//! `.orig`) and files that are not UTF-8 are not read.

use std::path::Path;
use std::process::Command;

/// git's default `conflict-marker-size`.
const WIDTH: usize = 7;

/// The number of tracked files read, or one error line per conflict block.
pub fn scan(root: &Path) -> Result<usize, Vec<String>> {
    let tracked = tracked(root)?;
    let mut errors = Vec::new();
    for rel in &tracked {
        // Deleted in the checkout, a submodule, or binary: nothing to read.
        let Ok(bytes) = std::fs::read(root.join(rel)) else { continue };
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        errors.extend(blocks(text).into_iter().map(|(start, end)| {
            format!("{rel}:{start}: merge-conflict markers to line {end}  [resolve the conflict]")
        }));
    }
    if errors.is_empty() { Ok(tracked.len()) } else { Err(errors) }
}

/// The files git tracks under `root`, from its index.
fn tracked(root: &Path) -> Result<Vec<String>, Vec<String>> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        // A hook's environment names its own repository; read `root`'s.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|e| vec![format!("cannot run git ls-files: {e}")])?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(vec![format!("git ls-files failed: {why}")]);
    }
    let list = String::from_utf8_lossy(&out.stdout);
    Ok(list.split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect())
}

/// The 1-based first and last line of each conflict block in `text`.
pub fn blocks(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    // The open block's first line, and whether its `=======` has been seen.
    let mut open: Option<(usize, bool)> = None;
    for (i, line) in text.lines().enumerate() {
        if is_marker(line, '<') {
            open = Some((i + 1, false));
        } else if line == "=".repeat(WIDTH) {
            open = open.map(|(start, _)| (start, true));
        } else if is_marker(line, '>') {
            if let Some((start, true)) = open {
                found.push((start, i + 1));
            }
            open = None;
        }
    }
    found
}

/// Exactly `WIDTH` of `c`, then the end of the line or a space and a label.
fn is_marker(line: &str, c: char) -> bool {
    let rest = line.trim_start_matches(c);
    line.len() - rest.len() == WIDTH && (rest.is_empty() || rest.starts_with(' '))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_two_way_and_a_diff3_block() {
        let two = "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> main\nb\n";
        assert_eq!(blocks(two), [(2, 6)]);
        let diff3 = "<<<<<<< HEAD\nx\n||||||| base\ny\n=======\nz\n>>>>>>> main";
        assert_eq!(blocks(diff3), [(1, 7)]);
        let crlf = "<<<<<<<\r\n=======\r\n>>>>>>>\r\n";
        assert_eq!(blocks(crlf), [(1, 3)]);
    }

    #[test]
    fn stays_quiet_on_headings_and_quoted_markers() {
        let quiet = [
            "Title\n=======\n\ntext\n",
            "<<<<<<< HEAD alone\ntext\n",
            "=======\n>>>>>>> main\n",
            "<<<<<<< a\n>>>>>>> b\n",
            "  <<<<<<< a\n=======\n  >>>>>>> b\n",
            "<<<<<<<< a\n=======\n>>>>>>>> b\n",
            "<<<<<<<x\n=======\n>>>>>>>x\n",
        ];
        for text in quiet {
            assert_eq!(blocks(text), [], "{text:?}");
        }
    }

    /// A scratch repository with a block in a tracked file, an untracked
    /// `.orig` and a binary file; only the tracked text file is reported.
    #[test]
    fn scans_tracked_text_files_only() {
        let root = std::env::temp_dir().join(format!("xtask-conflicts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let block = "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> main\n";
        let mut binary = vec![0xff_u8, 0xfe];
        binary.extend_from_slice(block.as_bytes());
        std::fs::write(root.join("clean.md"), "Title\n=======\n").unwrap();
        std::fs::write(root.join("bin.dat"), binary).unwrap();
        let git = |args: &[&str]| {
            let mut cmd = Command::new("git");
            for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
                cmd.env_remove(k);
            }
            let ok = cmd.args(args).current_dir(&root).output().unwrap().status.success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "clean.md", "bin.dat"]);
        assert_eq!(scan(&root), Ok(2));
        std::fs::write(root.join("doc.md.orig"), block).unwrap();
        assert_eq!(scan(&root), Ok(2));
        std::fs::write(root.join("doc.md"), format!("x\n{block}")).unwrap();
        git(&["add", "doc.md"]);
        let errors = scan(&root).unwrap_err();
        assert_eq!(errors, ["doc.md:2: merge-conflict markers to line 6  [resolve the conflict]"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
