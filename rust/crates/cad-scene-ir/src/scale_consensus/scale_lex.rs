//! Zero-regex lexers for printed scale notations (#279).
//!
//! Digits are ASCII and full-width (`０-９`); whitespace is Unicode `White_Space`; ASCII
//! keywords compare case-insensitively with the `ſ` / Kelvin-sign folds the old `(?i)`
//! patterns applied.

use std::borrow::Cow;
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

/// ASCII `scale` label immediately preceding a ratio (ignoring trailing whitespace and
/// optional `:` / `：` / `-`), e.g. `SCALE 1:100 SCALE 20:10` or `SCALE:20:10`.
/// Substrings inside words (`GRAYSCALE 20:1`) and non-adjacent labels (`SCALE 1:50 @ A1 12:30`)
/// return `false`. The CJK label lives with the caller's lexicon.
pub(super) fn ends_with_scale_tag(before: &str) -> bool {
    let head = before.trim_end().trim_end_matches([':', '\u{ff1a}', '-']).trim_end();
    let Some((start, _)) = head.char_indices().rev().nth(4) else {
        return false;
    };
    !head[..start].chars().next_back().is_some_and(is_word)
        && keyword_end(head, start, "scale") == Some(head.len())
}

const COLONS: [char; 2] = [':', '\u{ff1a}'];
const SLASHES: [char; 2] = ['/', '\u{ff0f}'];

/// Parsed `@ A<n>` sheet qualifier immediately following a ratio.
/// `Absent` lets a ratio vote freely; `Unsupported` (`@ A5`, `@ A10`, `@ A1X`, `@ Letter`)
/// MUST abstain instead of silently degrading into a free vote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SheetQualifier {
    Absent,
    Known(u8),
    Unsupported,
}

/// One `a:b` candidate: the integer digit runs on both sides of a colon, with ISO 80000-1
/// non-breaking/thin space thousands groups joined (`1:1\u{202f}000`, `1:1\u{a0}000`,
/// `1:1\u{2009}000`). `.` and `,` are never folded as thousands separators because ISO 80000-1
/// reserves both as decimal markers across locales (`1:2.500` and `1:1,000` are ambiguous).
/// `fragment` marks a candidate that must not vote on its own: a side longer than five digits,
/// a decimal or locale-ambiguous separator (`2.5:1`, `1,2:1`, `1:100.5`, `1:2.500`, `1:1,000`,
/// `1:50.20:10`), a fraction (`1/2:1`, `1:2/3`), a signed number (`-1:50`, but not the
/// hyphenated label `DETAIL A-1:50`), one component of a chained ratio (`20:1:50`), a side
/// written in full-width digits (`１:１００`), or a denominator an ordinary space leaves ambiguous
/// (`1:1 250` reads as `1:1` and as `1:1250`). `sheet` preserves any `@ ...` qualifier.
/// `comma_listed` is true when a `,` or full-width `，` follows a prior whole ratio token, with or
/// without whitespace around it (`1:50,20:10`, `1:50 , 20:10`, `1：50，20：10`,
/// `1:1\u{202f}000 , 20:10`, but not `REV:2 ，12:30`), so a tagged list inherits the line's scale
/// tag. `before` is the slice preceding the numerator.
pub(super) struct PrintedRatio<'a> {
    pub before: &'a str,
    pub left: &'a str,
    pub right: Cow<'a, str>,
    pub fragment: bool,
    pub sheet: SheetQualifier,
    pub comma_listed: bool,
}

pub(super) fn printed_ratios(s: &str) -> impl Iterator<Item = PrintedRatio<'_>> {
    s.match_indices(COLONS).filter_map(move |(at, colon)| {
        let left = s[..at].trim_end();
        let right = s[at + colon.len()..].trim_start();
        // Full-width digits belong to the run, so `比例 １:１００` is a candidate that cannot
        // vote rather than no candidate at all.
        let before = left.trim_end_matches(is_digit);
        let after = right.trim_start_matches(is_digit);
        let numerator = &left[before.len()..];
        let lead = &right[..right.len() - after.len()];
        if numerator.is_empty() || lead.is_empty() {
            return None;
        }
        let wide = !numerator.is_ascii() || !lead.is_ascii();
        let joined = if wide { None } else { thousands_groups(lead, after) };
        let spaced = joined.is_none()
            && !wide
            && lead.len() <= 3
            && !lead.starts_with('0')
            && spaced_group(after);
        let (denominator, after) = match joined {
            Some((joined, rest)) => (Cow::Owned(joined), rest),
            None => (Cow::Borrowed(lead), after),
        };
        let chained = before
            .trim_end()
            .strip_suffix(COLONS)
            .is_some_and(|prefix| prefix.trim_end().ends_with(is_digit))
            || after.trim_start().starts_with(COLONS);
        let comma_listed = after_comma_ratio(before);
        let fragment = wide
            || spaced
            || numerator.len() > 5
            || denominator.len() > 5
            || chained
            || decimal_or_grouped_numerator(before)
            || signed(before)
            || fraction_numerator(before)
            || after.starts_with(SLASHES)
            || decimal_or_grouped_tail(after)
            // A joined group runs into a full-width digit (`1:1\u{a0}000０`).
            || after.starts_with(is_digit);
        Some(PrintedRatio {
            before,
            left: numerator,
            right: denominator,
            fragment,
            sheet: iso_sheet(after),
            comma_listed,
        })
    })
}

/// ISO 80000-1:2022 §7.2.1 thousands groups using thin / non-breaking spaces only:
/// `1\u{a0}000`, `1\u{202f}000`, `1\u{2009}000`. `.` and `,` are both decimal signs under
/// §7.2.2 and must abstain instead of folding. Three digits starting the next ratio (`1:5 100:1`)
/// are not a group, and ordinary ASCII spaces are handled by [`spaced_group`].
fn thousands_groups<'a>(lead: &str, after: &'a str) -> Option<(String, &'a str)> {
    const SEPARATORS: [char; 3] = ['\u{a0}', '\u{2009}', '\u{202f}'];
    if lead.len() > 3 || lead.starts_with('0') {
        return None;
    }
    let mut joined = lead.to_owned();
    let mut sep: Option<char> = None;
    let mut rest = after;
    while let Some(c) = rest
        .chars()
        .next()
        .filter(|c| SEPARATORS.contains(c) && (sep.is_none() || sep == Some(*c)))
    {
        let tail = &rest[c.len_utf8()..];
        let group = tail.len() - tail.trim_start_matches(|d: char| d.is_ascii_digit()).len();
        let next = &tail[group..];
        if group != 3 || next.trim_start().starts_with(COLONS) {
            break;
        }
        joined.push_str(&tail[..group]);
        sep = Some(c);
        rest = next;
    }
    sep.map(|_| (joined, rest))
}

/// Reject decimal or locale-grouped denominators (`1:100.5`, `1:2.500`, `1:1,000`, `1:1,5`,
/// `1:50.20:10`). A `,` followed by the next ratio separates a compact list (`1:50,1:50`,
/// `1:50,20:10`); full-width `，` is never a decimal mark, so it is always a list separator
/// (`1：50，20：10`). `.` before digits is never treated as a list separator.
fn decimal_or_grouped_tail(after: &str) -> bool {
    if let Some(suffix) = after.strip_prefix('.') {
        return suffix.starts_with(is_digit);
    }
    let Some(suffix) = after.strip_prefix(',') else {
        return false;
    };
    let next_digits = suffix.trim_start_matches(is_digit);
    next_digits.len() < suffix.len() && !next_digits.trim_start().starts_with(COLONS)
}

/// Reject decimal or locale-grouped numerators (`1,2:1`, `1.2:1`, `1,000:1`, `.5:1`, `,5:1`,
/// `1:50.20:10`) without discarding abbreviations/labels (`No.1:50`, `SCALE,1:50`) or the next
/// item of a ratio list (`1:50,1:50`, `1:50 , 20:10`, `1：50，20：10`): a comma right after a
/// complete ratio is a list separator, never a decimal or thousands mark, so this function
/// settles that case itself and callers need no separate exemption.
fn decimal_or_grouped_numerator(before: &str) -> bool {
    if after_comma_ratio(before) {
        return false;
    }
    if let Some(head) = before.strip_suffix('.') {
        let prev_digits = head.trim_end_matches(is_digit);
        return prev_digits.len() < head.len()
            || !head.chars().next_back().is_some_and(char::is_alphabetic);
    }
    let Some(head) = before.strip_suffix(',') else {
        return false;
    };
    let prev_digits = head.trim_end_matches(is_digit);
    if prev_digits.len() < head.len() {
        // Digits that follow a colon (`REV:2,1:50`, `12:30,1:50`) end a label value or a time,
        // not the integer part of a decimal numerator; only [`after_comma_ratio`] decides
        // whether they also start a tagged list.
        return !prev_digits.trim_end().ends_with(COLONS);
    }
    !head.chars().next_back().is_some_and(char::is_alphabetic)
}

/// A comma between ratios carries the scale tag across both compact and spaced lists
/// (`1:50,20:10`, `1:50 , 20:10`, `1：50，20：10`, `1:1\u{202f}000 , 20:10`). The text before the
/// comma must end with a whole ratio token ([`ends_with_ratio`]), so a label value
/// (`REV:2 ，12:30`) does not pull a following time into the list.
fn after_comma_ratio(before: &str) -> bool {
    let Some(head) = before.trim_end().strip_suffix([',', '，']) else {
        return false;
    };
    ends_with_ratio(head.trim_end())
}

/// True when `head` ends with a whole `a:b` token as [`printed_ratios`] lexes it: digit runs on
/// both sides of the last colon, the denominator's ISO 80000-1 thousands groups joined by
/// [`thousands_groups`], and nothing after it. `REV:2` has no numerator digits and `1:50.5` or
/// `1:1 000` leave a tail, so neither is a ratio a list can continue.
fn ends_with_ratio(head: &str) -> bool {
    let Some((at, colon)) = head.rmatch_indices(COLONS).next() else {
        return false;
    };
    let left = head[..at].trim_end();
    let right = head[at + colon.len()..].trim_start();
    let numerator = &left[left.trim_end_matches(is_digit).len()..];
    let after = right.trim_start_matches(is_digit);
    let lead = &right[..right.len() - after.len()];
    if numerator.is_empty() || lead.is_empty() {
        return false;
    }
    let joined = if numerator.is_ascii() && lead.is_ascii() {
        thousands_groups(lead, after).map(|(_, rest)| rest)
    } else {
        None
    };
    joined.unwrap_or(after).is_empty()
}

/// `1:1 000`, `1:1 250`, `1:50 100`: after a one-to-three-digit denominator, whitespace and then
/// exactly three digits that end the number (line end or a non-word character) read both as a
/// space-grouped denominator and as the ratio followed by another number. Digits that open the
/// next ratio (`1:5 100:1`), run on into a unit or word (`1:100 250mm`, `1:100 2F`), or have
/// another digit count are not a group.
fn spaced_group(after: &str) -> bool {
    let tail = after.trim_start();
    if tail.len() == after.len() {
        return false;
    }
    let run: usize = tail.chars().take_while(|&c| is_digit(c)).map(char::len_utf8).sum();
    let next = &tail[run..];
    tail[..run].chars().count() == 3
        && !next.chars().next().is_some_and(is_word)
        && !next.trim_start().starts_with(COLONS)
}

/// `-1:50` / `+1:50` is a signed number; in `DETAIL A-1:50` or `SCALE-1:50` the hyphen only
/// joins a label to the ratio.
fn signed(before: &str) -> bool {
    before
        .strip_suffix(['-', '+'])
        .is_some_and(|head| !head.chars().next_back().is_some_and(char::is_alphabetic))
}

/// `1/2:1`: a slash right before the numerator. The one exception separates sheet-bound
/// alternatives, `1:100 @A1/1:200 @A3`, where the slash follows the sheet name `@A1`.
fn fraction_numerator(before: &str) -> bool {
    before.strip_suffix(SLASHES).is_some_and(|head| {
        !head
            .strip_suffix(|c: char| c.is_ascii_digit())
            .and_then(|name| name.strip_suffix(['A', 'a']))
            .is_some_and(|at| at.trim_end().ends_with(['@', '\u{ff20}']))
    })
}

/// `@ A1` right after a ratio: preserves whether a qualifier is absent, a known ISO 216 A size
/// (`A0`..`A4`), or present but unsupported (`@ A5`, `@ A10`, `@ A1X`, `@ Letter`).
fn iso_sheet(after: &str) -> SheetQualifier {
    let Some(rest) = after.trim_start().strip_prefix(['@', '\u{ff20}']) else {
        return SheetQualifier::Absent;
    };
    let rest = rest.trim_start();
    let Some(tail) = rest.strip_prefix(['A', 'a']) else {
        return SheetQualifier::Unsupported;
    };
    let mut chars = tail.chars();
    let Some(size) = chars.next().and_then(|c| c.to_digit(10)).filter(|&n| n <= 4) else {
        return SheetQualifier::Unsupported;
    };
    // Allowlist exact trailing delimiters after `@ A0..A4` so malformed suffixes
    // (`@ A1.5`, `@ A1..5`, `@ A1+`, `@ A1-ext`, `@ A1X`) fail closed as `Unsupported`.
    let valid_tail = match chars.next() {
        None => true,
        Some(c) if c.is_whitespace() => true,
        Some('/' | '\u{ff0f}' | ',' | '\u{ff0c}' | ';' | '\u{ff1b}' | ')' | '\u{ff09}' | ']') => {
            true
        }
        Some('.' | '。') => chars.next().is_none_or(char::is_whitespace),
        Some(_) => false,
    };
    if !valid_tail {
        return SheetQualifier::Unsupported;
    }
    u8::try_from(size).map_or(SheetQualifier::Unsupported, SheetQualifier::Known)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_or_grouped_numerator_exempts_ratio_list_items_on_its_own() {
        // The slice before the next list item: a comma (ASCII or full-width, spaced or not)
        // right after a complete ratio separates the list.
        let listed = [
            "1:50,",
            "1:50 ,",
            "1:50, ",
            "SCALE 1:50,",
            "1\u{ff1a}50\u{ff0c}",
            "1:50 \u{ff0c} ",
            "SCALE 1:1\u{202f}000 , ",
            "SCALE 1:1\u{a0}000\u{a0},\u{a0}",
        ];
        for before in listed {
            assert!(after_comma_ratio(before), "{before:?}");
            assert!(!decimal_or_grouped_numerator(before), "{before:?}");
        }
        // A label value or an unfinished ratio before the comma is no list: `REV:2` has no
        // numerator, `1:50.5` and `1:1 000` leave a tail, and a bare number has no colon.
        let unlisted =
            ["SCALE 1:50 REV:2 \u{ff0c}", "REV:2,", "REV: 2 , ", "1:50.5, ", "1:1 000 , ", "12,", ":50,"];
        for before in unlisted {
            assert!(!after_comma_ratio(before), "{before:?}");
        }
        // Digits after a colon still end a label value or a time rather than a decimal's integer
        // part, so the next ratio stays votable (`REV:2,1:50`) though it is not listed.
        assert!(!decimal_or_grouped_numerator("REV:2,"));
        // Decimal or locale-grouped numerators still reject (`1,2:1`, `,5:1`, `1.2:1`, `.5:1`,
        // `1:50.20:10`).
        for before in ["SCALE 1,", "SCALE ,", "1.", "SCALE .", "1:50."] {
            assert!(decimal_or_grouped_numerator(before), "{before:?}");
        }
        // Labels and abbreviations are not numbers (`No.1:50`, `SCALE,1:50`).
        for before in ["No.", "SCALE,", "SCALE ", ""] {
            assert!(!decimal_or_grouped_numerator(before), "{before:?}");
        }
    }

    #[test]
    fn printed_ratios_mark_list_items_listed_and_votable() {
        let flags = |s: &str| printed_ratios(s).map(|r| (r.fragment, r.comma_listed)).collect::<Vec<_>>();
        assert_eq!(flags("SCALE 1:50,1:50"), vec![(false, false), (false, true)]);
        assert_eq!(flags("SCALE 1:50 \u{ff0c} 20:10"), vec![(false, false), (false, true)]);
        assert_eq!(flags("SCALE 1,2:1"), vec![(true, false)]);
        assert_eq!(flags("SCALE 1:1\u{202f}000 , 20:10"), vec![(false, false), (false, true)]);
        assert_eq!(flags("SCALE 1:50 REV:2 \u{ff0c}12:30"), vec![(false, false), (false, false)]);
        assert_eq!(flags("REV:2,1:50"), vec![(false, false)]);
    }
}
