//! Character-level helpers shared by the domain lexers that replace fixed regexes (#279).
//!
//! Character classes, stated exactly (they are not full Unicode `\d` / `\w`):
//! - [`is_digit`]: ASCII `0-9` and full-width `０-９` only. Other Unicode `\p{Nd}` digits
//!   (Arabic-Indic, Devanagari, ...) are not digits here.
//! - [`is_word`]: `char::is_alphanumeric` (Unicode `Alphabetic` or `Numeric`) or `_`. Unlike
//!   regex `\w` it leaves out combining marks (`\p{M}`), join controls and connector
//!   punctuation other than `_` (such as `＿`), and it admits `Nl` / `No` numerics.
//! - [`is_ascii_word`]: `[0-9A-Za-z_]`, the class behind the ASCII boundary `(?-u:\b)`.
//!   CJK ideographs, full-width digits and every other non-ASCII character are non-word, so
//!   a token touching Chinese text still has a boundary (`采用C35混凝土`, `比例1:100`).
//! - `\s` is Unicode `White_Space` (`str::trim_start`).
//! - Under `(?i)`, ASCII letters also fold `ſ` (U+017F) to `s` and the Kelvin sign (U+212A)
//!   to `k`, as the regex crate's simple case folding does.

/// The character starting at byte `i`.
pub(crate) fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..)?.chars().next()
}

/// The character ending at byte `i`.
pub(crate) fn char_before(s: &str, i: usize) -> Option<char> {
    s.get(..i)?.chars().next_back()
}

/// Digit: ASCII `0-9` and full-width `０-９` only (not every Unicode `\p{Nd}`).
pub(crate) fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// Word character for the Unicode boundary `\b`: `char::is_alphanumeric` or `_` (see the
/// module docs for how this differs from regex `\w`).
pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Word character for the ASCII boundary `(?-u:\b)`: `[0-9A-Za-z_]`.
pub(crate) fn is_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Unicode `\b` in front of a word character at `i`.
pub(crate) fn word_starts(s: &str, i: usize) -> bool {
    !char_before(s, i).is_some_and(is_word)
}

/// Unicode `\b` behind a word character ending at `i`.
pub(crate) fn word_ends(s: &str, i: usize) -> bool {
    !char_at(s, i).is_some_and(is_word)
}

/// ASCII `(?-u:\b)` at `i`: exactly one side is an ASCII word character. Positions next to
/// an ASCII byte are always character boundaries, so this matches the byte-level rule.
pub(crate) fn ascii_boundary(s: &str, i: usize) -> bool {
    char_before(s, i).is_some_and(is_ascii_word) != char_at(s, i).is_some_and(is_ascii_word)
}

/// `[A-Za-z]` under `(?i)`: ASCII letters plus `ſ` and the Kelvin sign.
pub(crate) fn is_ascii_letter_ci(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\u{17F}' | '\u{212A}')
}

/// CJK Unified Ideographs (`\u4e00-\u9fff`).
pub(crate) fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// Greedy `\s*`.
pub(crate) fn skip_ws(s: &str, i: usize) -> usize {
    s.get(i..).map_or(i, |rest| i + (rest.len() - rest.trim_start().len()))
}

/// Exact literal at `i`.
pub(crate) fn lit(s: &str, i: usize, text: &str) -> Option<usize> {
    s.get(i..)?.starts_with(text).then(|| i + text.len())
}

/// `(?i)` literal at `i`: ASCII letters fold case (and `ſ` / Kelvin sign), anything else is
/// exact.
pub(crate) fn lit_ci(s: &str, i: usize, text: &str) -> Option<usize> {
    let mut j = i;
    for t in text.chars() {
        let c = char_at(s, j)?;
        let same = c == t
            || c.eq_ignore_ascii_case(&t)
            || (t.eq_ignore_ascii_case(&'s') && c == '\u{17F}')
            || (t.eq_ignore_ascii_case(&'k') && c == '\u{212A}');
        if !same {
            return None;
        }
        j += c.len_utf8();
    }
    Some(j)
}

/// The first of `texts` (in order) at `i`, with its end.
pub(crate) fn first_lit<'t>(
    s: &str,
    i: usize,
    texts: &[&'t str],
    ci: bool,
) -> Option<(&'t str, usize)> {
    texts
        .iter()
        .find_map(|t| if ci { lit_ci(s, i, t) } else { lit(s, i, t) }.map(|e| (*t, e)))
}

/// Run of up to `max` characters matching `pred` at `i`: (end, count).
pub(crate) fn run(s: &str, i: usize, pred: impl Fn(char) -> bool, max: usize) -> (usize, usize) {
    let mut j = i;
    let mut n = 0;
    while n < max {
        match char_at(s, j) {
            Some(c) if pred(c) => {
                j += c.len_utf8();
                n += 1;
            }
            _ => break,
        }
    }
    (j, n)
}

/// End positions of `pred{lo,hi}` at `i`, longest first: the order a greedy regex
/// backtracks through when a later boundary fails. Nothing when fewer than `lo` match.
pub(crate) fn run_ends(
    s: &str,
    i: usize,
    pred: impl Fn(char) -> bool,
    lo: usize,
    hi: usize,
) -> impl Iterator<Item = usize> + '_ {
    let (mut j, mut k) = run(s, i, pred, hi);
    let mut done = k < lo;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let out = j;
        if k == lo {
            done = true;
        } else {
            j -= char_before(s, j).map_or(0, char::len_utf8);
            k -= 1;
        }
        Some(out)
    })
}

/// Greedy `\d+(?:\.\d+)?` at `i` when nothing after it can make the regex give digits back.
pub(crate) fn decimal_end(s: &str, i: usize) -> Option<usize> {
    let (int_end, n) = run(s, i, is_digit, usize::MAX);
    if n == 0 {
        return None;
    }
    match lit(s, int_end, ".") {
        Some(dot) => {
            let (frac_end, m) = run(s, dot, is_digit, usize::MAX);
            Some(if m > 0 { frac_end } else { int_end })
        }
        None => Some(int_end),
    }
}

/// Byte offsets of every character start in `s`, then `s.len()`: the start positions a
/// regex search tries.
pub(crate) fn starts(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len()))
}

/// Leftmost match of `at` (tried at every start position).
pub(crate) fn find<T>(s: &str, at: impl Fn(usize) -> Option<T>) -> Option<T> {
    starts(s).find_map(at)
}

/// Every non-overlapping leftmost match of `at`, which returns its value and match end.
/// Each search resumes at the previous match end, so the scan is linear in `s` apart from
/// the work `at` does at each start.
pub(crate) fn find_iter<T>(s: &str, at: impl Fn(usize) -> Option<(T, usize)>) -> Vec<T> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rest) = s.get(pos..) {
        let next = rest
            .char_indices()
            .map(|(k, _)| pos + k)
            .chain(std::iter::once(s.len()))
            .find_map(|i| at(i).map(|(v, e)| (v, e, i)));
        let Some((value, end, start)) = next else {
            break;
        };
        out.push(value);
        // A match is never empty here, but keep the regex rule of stepping past empty ones.
        pos = if end > start { end } else { end + char_at(s, end).map_or(1, char::len_utf8) };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_boundary_treats_cjk_and_full_width_as_non_word() {
        let s = "采用C35混凝土";
        let c = s.find('C').unwrap();
        assert!(ascii_boundary(s, c));
        assert!(ascii_boundary(s, c + 3));
        assert!(!ascii_boundary(s, c + 1));
        // The Unicode boundary sees ideographs as word characters.
        assert!(!word_starts(s, c));
        assert!(!word_ends(s, c + 3));

        let s = "１C35";
        assert!(ascii_boundary(s, '１'.len_utf8()));
        assert!(!ascii_boundary(s, 0), "nothing before, non-word after");
        let s = "1２";
        assert!(ascii_boundary(s, 1), "ASCII digit next to a full-width digit");
        let s = "１２";
        assert!(!ascii_boundary(s, '１'.len_utf8()));
        assert!(ascii_boundary("C", 0) && ascii_boundary("C", 1));
        assert!(!ascii_boundary("", 0));
    }

    #[test]
    fn character_classes_are_exactly_as_documented() {
        assert!(is_digit('0') && is_digit('９'));
        assert!(!is_digit('\u{663}'), "Arabic-Indic digits are not digits here");
        assert!(is_word('中') && is_word('_') && is_word('é'));
        assert!(!is_word('＿') && !is_word('\u{301}'));
        assert!(is_ascii_word('_') && !is_ascii_word('é') && !is_ascii_word('１'));
    }

    #[test]
    fn case_insensitive_literals_fold_long_s_and_kelvin() {
        assert_eq!(lit_ci("\u{17F}CALE", 0, "SCALE"), Some("\u{17F}CALE".len()));
        assert_eq!(lit_ci("\u{212A}VA", 0, "kVA"), Some("\u{212A}VA".len()));
        assert_eq!(lit_ci("kva", 0, "kVA"), Some(3));
        assert_eq!(lit_ci("kV", 0, "kVA"), None);
        assert_eq!(lit("kva", 0, "kVA"), None);
    }

    #[test]
    fn whitespace_skips_cr_lf_and_ideographic_space() {
        assert_eq!(skip_ws(" \r\n\u{3000}x", 0), " \r\n\u{3000}".len());
        assert_eq!(skip_ws("x", 0), 0);
        assert_eq!(skip_ws("x", 5), 5);
    }

    #[test]
    fn run_ends_lists_greedy_backtracking_order() {
        let s = "12３x";
        assert_eq!(run_ends(s, 0, is_digit, 1, 4).collect::<Vec<_>>(), vec![5, 2, 1]);
        assert_eq!(run_ends(s, 0, is_digit, 2, 2).collect::<Vec<_>>(), vec![2]);
        assert_eq!(run_ends(s, 0, is_digit, 4, 4).count(), 0);
        assert_eq!(run_ends("x", 0, is_digit, 0, 3).collect::<Vec<_>>(), vec![0]);
    }

    #[test]
    fn find_iter_resumes_after_each_match() {
        let at = |s: &str, i: usize| lit(s, i, "ab").map(|e| (i, e));
        let s = "abab-ab";
        assert_eq!(find_iter(s, |i| at(s, i)), vec![0, 2, 5]);
        // Many matches in a long line stay linear: each search starts at the last end.
        let long = "ab".repeat(50_000);
        assert_eq!(find_iter(&long, |i| at(&long, i)).len(), 50_000);
        assert!(find_iter("", |i| at("", i)).is_empty());
    }
}
