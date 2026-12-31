//! Zero-regex lexers for printed scale notations (#279).
//!
//! Digits are ASCII and full-width (`０-９`); whitespace is Unicode `White_Space`; ASCII
//! keywords compare case-insensitively with the `ſ` / Kelvin-sign folds the old `(?i)`
//! patterns applied.

use std::cell::Cell;

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..)?.chars().next()
}

/// Byte offsets after each of the 1.. leading digits at `i`, shortest first.
fn digit_ends(s: &str, i: usize) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut j = i;
    while let Some(c) = char_at(s, j).filter(|&c| is_digit(c)) {
        j += c.len_utf8();
        ends.push(j);
    }
    ends
}

fn skip_ws(s: &str, i: usize) -> usize {
    s.get(i..).map_or(i, |rest| i + (rest.len() - rest.trim_start().len()))
}

/// Keyword at `i`: ASCII letters case-insensitive (plus `ſ` for `s` and the Kelvin sign for
/// `k`), every other character exact.
fn keyword_end(s: &str, i: usize, kw: &str) -> Option<usize> {
    let mut j = i;
    for k in kw.chars() {
        let c = char_at(s, j)?;
        let same = c == k
            || c.eq_ignore_ascii_case(&k)
            || (k.eq_ignore_ascii_case(&'s') && c == '\u{17F}')
            || (k.eq_ignore_ascii_case(&'k') && c == '\u{212A}');
        if !same {
            return None;
        }
        j += c.len_utf8();
    }
    Some(j)
}

/// Word character for `\b`: Unicode alphanumerics and `_`. Close to the regex `\w` class,
/// which also has combining marks and other connector punctuation but lacks `No` numerals
/// such as `²`; none of those occur next to an NTS cue in drawing text.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `^(\d+(?:\.\d+)?)\s*(UNIT)?$` with `UNIT` one of `units`: (number, unit). The whole
/// remainder must be one unit, so the order of `units` does not matter.
pub(super) fn scale_tick<'a>(s: &'a str, units: &[&str]) -> Option<(&'a str, Option<&'a str>)> {
    let int_end = *digit_ends(s, 0).last()?;
    let num_end = match char_at(s, int_end) {
        Some('.') => digit_ends(s, int_end + 1).last().copied().unwrap_or(int_end),
        _ => int_end,
    };
    let unit_at = skip_ws(s, num_end);
    if unit_at == s.len() {
        return Some((&s[..num_end], None));
    }
    let unit_end = units.iter().find_map(|u| keyword_end(s, unit_at, u).filter(|&e| e == s.len()))?;
    Some((&s[..num_end], Some(&s[unit_at..unit_end])))
}

/// `\b(?:n\.?\s*t\.?\s*s\.?|not\s+to\s+scale)\b`: the English "not to scale" cue.
pub(super) fn has_nts_cue(s: &str) -> bool {
    let ends_word = |e: usize| !char_at(s, e).is_some_and(is_word);
    s.char_indices().any(|(i, _)| {
        if s[..i].chars().next_back().is_some_and(is_word) {
            return false;
        }
        let dotted = || -> Option<usize> {
            let mut j = keyword_end(s, i, "n")?;
            for letter in ["t", "s"] {
                if char_at(s, j) == Some('.') {
                    j += 1;
                }
                j = keyword_end(s, skip_ws(s, j), letter)?;
            }
            Some(j)
        };
        let spelled = || -> Option<usize> {
            let mut j = keyword_end(s, i, "not")?;
            for word in ["to", "scale"] {
                let k = skip_ws(s, j);
                if k == j {
                    return None;
                }
                j = keyword_end(s, k, word)?;
            }
            Some(j)
        };
        dotted().is_some_and(ends_word) || spelled().is_some_and(ends_word)
    })
}

/// ASCII `scale` label on a printed-scale line. The keyword must start a word and not run
/// into further letters, so `GRAYSCALE 20:1`, `UPSCALE 2:1` or `SCALED` are not tags while
/// `SCALE:1:50` and `SCALE1:100` are. The CJK label lives with the caller's lexicon.
pub(super) fn has_scale_tag(s: &str) -> bool {
    s.char_indices().any(|(i, _)| {
        !s[..i].chars().next_back().is_some_and(is_word)
            && keyword_end(s, i, "scale")
                .is_some_and(|e| !char_at(s, e).is_some_and(|c| c.is_alphabetic() || c == '_'))
    })
}

/// One `a:b` candidate: the integer digit runs on both sides of a colon. `fragment` marks a
/// candidate that must not vote on its own: a side longer than five digits, a decimal
/// (`2.5:1`, `1:100.5`), a fraction (`1/2:1`, `1:2/3`), a signed number, or one component of
/// a chained ratio (`20:1:50`). Adjacent labels never share a separator.
pub(super) struct PrintedRatio<'a> {
    pub left: &'a str,
    pub right: &'a str,
    pub fragment: bool,
}

pub(super) fn printed_ratios(s: &str) -> impl Iterator<Item = PrintedRatio<'_>> {
    const COLONS: [char; 2] = [':', '\u{ff1a}'];
    const SLASHES: [char; 2] = ['/', '\u{ff0f}'];
    s.match_indices(COLONS).filter_map(move |(at, colon)| {
        let left = s[..at].trim_end();
        let right = s[at + colon.len()..].trim_start();
        let before = left.trim_end_matches(|c: char| c.is_ascii_digit());
        let after = right.trim_start_matches(|c: char| c.is_ascii_digit());
        let numerator = &left[before.len()..];
        let denominator = &right[..right.len() - after.len()];
        if numerator.is_empty() || denominator.is_empty() {
            return None;
        }
        let chained = before
            .trim_end()
            .strip_suffix(COLONS)
            .is_some_and(|prefix| prefix.trim_end().ends_with(is_digit))
            || after.trim_start().starts_with(COLONS);
        let fragment = numerator.len() > 5
            || denominator.len() > 5
            || chained
            || before.ends_with(['.', '-', '+'])
            || before.ends_with(SLASHES)
            || after.starts_with(SLASHES)
            || after.strip_prefix('.').is_some_and(|suffix| suffix.starts_with(is_digit))
            || before.ends_with(is_digit)
            || after.starts_with(is_digit);
        Some(PrintedRatio { left: numerator, right: denominator, fragment })
    })
}

/// Groups of one imperial printed-scale match: `(whole, num, den, feet)`.
pub(super) type ImperialCaps<'a> = (Option<&'a str>, &'a str, Option<&'a str>, &'a str);

/// Every non-overlapping match of the imperial printed-scale grammar
/// `(?:(\d+)\s*[- ]\s*)?(\d+)(?:\s*/\s*(\d+))?\s*INCH\s*=\s*(\d+(?:\.\d+)?)\s*FOOT(?:\s*-\s*0(?:\s*INCH)?)?`
/// with `INCH = "|''|”|″|in\.?` and `FOOT = '|’|′|ft\.?`, matched with the same
/// leftmost-first backtracking order as the regex it replaces.
pub(super) fn imperial_scales(s: &str) -> Vec<ImperialCaps<'_>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < s.len() {
        let found = s[pos..]
            .char_indices()
            .find_map(|(o, _)| imperial_at(s, pos + o));
        let Some((caps, end)) = found else {
            break;
        };
        out.push(caps);
        pos = end;
    }
    out
}

type Next<'k> = &'k dyn Fn(usize) -> bool;

/// `"|''|”|″|in\.?` in priority order.
fn inch_mark(s: &str, i: usize, k: Next<'_>) -> bool {
    ["\"", "''", "\u{201D}", "\u{2033}"].iter().any(|m| keyword_end(s, i, m).is_some_and(k))
        || keyword_end(s, i, "in").is_some_and(|e| (char_at(s, e) == Some('.') && k(e + 1)) || k(e))
}

/// `'|’|′|ft\.?` in priority order.
fn foot_mark(s: &str, i: usize, k: Next<'_>) -> bool {
    ["'", "\u{2019}", "\u{2032}"].iter().any(|m| keyword_end(s, i, m).is_some_and(k))
        || keyword_end(s, i, "ft").is_some_and(|e| (char_at(s, e) == Some('.') && k(e + 1)) || k(e))
}

/// Greedy `\d+` at `i`.
fn digits(s: &str, i: usize, k: &dyn Fn(usize, usize) -> bool) -> bool {
    digit_ends(s, i).into_iter().rev().any(|e| k(i, e))
}

fn imperial_at(s: &str, start: usize) -> Option<(ImperialCaps<'_>, usize)> {
    let whole: Cell<Option<(usize, usize)>> = Cell::new(None);
    let num = Cell::new((0, 0));
    let den: Cell<Option<(usize, usize)>> = Cell::new(None);
    let feet = Cell::new((0, 0));
    let end = Cell::new(0);

    // `(?:\s*-\s*0(?:\s*INCH)?)?` then accept.
    let tail = |i: usize| -> bool {
        let accept = |e: usize| {
            end.set(e);
            true
        };
        let dash = skip_ws(s, i);
        if char_at(s, dash) == Some('-') {
            let zero = skip_ws(s, dash + 1);
            if char_at(s, zero) == Some('0') {
                let z = zero + 1;
                if inch_mark(s, skip_ws(s, z), &accept) || accept(z) {
                    return true;
                }
            }
        }
        accept(i)
    };
    // `\s*=\s*(\d+(?:\.\d+)?)\s*FOOT` then tail.
    let rhs = |i: usize| -> bool {
        let eq = skip_ws(s, i);
        if char_at(s, eq) != Some('=') {
            return false;
        }
        digits(s, skip_ws(s, eq + 1), &|a, int_end| {
            let with_frac = char_at(s, int_end) == Some('.')
                && digits(s, int_end + 1, &|_, frac_end| {
                    feet.set((a, frac_end));
                    foot_mark(s, skip_ws(s, frac_end), &tail)
                });
            with_frac || {
                feet.set((a, int_end));
                foot_mark(s, skip_ws(s, int_end), &tail)
            }
        })
    };
    // `(\d+)(?:\s*/\s*(\d+))?\s*INCH` then rhs.
    let lhs = |i: usize| -> bool {
        digits(s, i, &|a, num_end| {
            num.set((a, num_end));
            let slash = skip_ws(s, num_end);
            let with_den = char_at(s, slash) == Some('/')
                && digits(s, skip_ws(s, slash + 1), &|d, den_end| {
                    den.set(Some((d, den_end)));
                    inch_mark(s, skip_ws(s, den_end), &rhs)
                });
            with_den || {
                den.set(None);
                inch_mark(s, skip_ws(s, num_end), &rhs)
            }
        })
    };
    // `(?:(\d+)\s*[- ]\s*)?` then lhs.
    let with_whole = digits(s, start, &|a, whole_end| {
        whole.set(Some((a, whole_end)));
        let sep = skip_ws(s, whole_end);
        // `\s*` is greedy, so the separator may also be the last space it gave back.
        let mut seps = Vec::new();
        if matches!(char_at(s, sep), Some('-' | ' ')) {
            seps.push(sep + 1);
        }
        let mut back = sep;
        while back > whole_end {
            let Some(c) = s[whole_end..back].chars().next_back() else {
                break;
            };
            back -= c.len_utf8();
            if c == ' ' {
                seps.push(back + 1);
            }
        }
        seps.into_iter().any(|after| lhs(skip_ws(s, after)))
    });
    let matched = with_whole || {
        whole.set(None);
        lhs(start)
    };
    if !matched {
        return None;
    }
    let span = |(a, b): (usize, usize)| &s[a..b];
    let caps = (whole.get().map(span), span(num.get()), den.get().map(span), span(feet.get()));
    Some((caps, end.get()))
}
