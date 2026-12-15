//! The key hints: a short label beside every link and control, typed to
//! use it. The letters are those no other key of the browser uses, and
//! every label of a page has the same length, so none starts another.

/// The letters a label is made of.
pub const KEYS: &str = "acdeimpstuvwxyz";

/// The length the labels of `count` targets need.
pub fn length(count: usize) -> usize {
    let mut len = 1;
    let mut room = KEYS.len();
    while room < count {
        len += 1;
        room *= KEYS.len();
    }
    len
}

/// The label of target `at`, `len` letters.
pub fn label(at: usize, len: usize) -> String {
    let keys = KEYS.as_bytes();
    let mut out = vec![b'a'; len];
    let mut rest = at;
    for slot in out.iter_mut().rev() {
        *slot = keys[rest % keys.len()];
        rest /= keys.len();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The target a typed label names.
pub fn index(label: &str) -> Option<usize> {
    label.chars().try_fold(0, |at, c| Some(at * KEYS.len() + KEYS.find(c)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_as_long_as_the_page_needs_and_name_one_target_each() {
        assert_eq!((length(0), length(15), length(16), length(225), length(226)), (1, 1, 2, 2, 3));
        assert_eq!(
            (label(0, 1), label(14, 1), label(15, 2), label(224, 2)),
            ("a".into(), "z".into(), "ca".into(), "zz".into())
        );
        for at in [0, 1, 14, 15, 200, 224] {
            assert_eq!(index(&label(at, 2)), Some(at));
        }
        assert_eq!(index("aj"), None);
    }
}
