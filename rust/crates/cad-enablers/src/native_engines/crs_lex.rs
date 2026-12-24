//! Zero-regex lexers for EPSG codes and CRS metadata in GEODATA definitions (#279).
//!
//! Digits are ASCII and full-width (`０-９`); whitespace is Unicode `White_Space`; ASCII
//! keywords compare case-insensitively with the `ſ` / Kelvin-sign folds the old `(?i)`
//! patterns applied.

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..)?.chars().next()
}

/// End of the run of digits at `i` and its length in characters.
fn digit_run(s: &str, i: usize) -> (usize, usize) {
    let mut j = i;
    let mut n = 0;
    while let Some(c) = char_at(s, j).filter(|&c| is_digit(c)) {
        j += c.len_utf8();
        n += 1;
    }
    (j, n)
}

/// Byte end of the first `n` characters at `i`.
fn advance_chars(s: &str, i: usize, n: usize) -> usize {
    s[i..].chars().take(n).map(char::len_utf8).sum::<usize>() + i
}

fn skip_ws(s: &str, i: usize) -> usize {
    s.get(i..).map_or(i, |rest| i + (rest.len() - rest.trim_start().len()))
}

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

fn any_keyword_end(s: &str, i: usize, kws: &[&str]) -> Option<usize> {
    kws.iter().find_map(|kw| keyword_end(s, i, kw))
}

fn expect(s: &str, i: usize, c: char) -> Option<usize> {
    (char_at(s, i) == Some(c)).then(|| i + c.len_utf8())
}

fn first_match<'a, T>(s: &'a str, at: impl Fn(usize) -> Option<T>) -> Option<T> {
    s.char_indices().find_map(|(i, _)| at(i))
}

/// `EPSG["']?\s*[:,\s]\s*["']?(\d{4,6})`: the first such code, up to its sixth digit.
pub(super) fn epsg_key_value(s: &str) -> Option<&str> {
    first_match(s, |i| {
        let mut j = keyword_end(s, i, "EPSG")?;
        if matches!(char_at(s, j), Some('"' | '\'')) {
            j += 1;
        }
        let ws_end = skip_ws(s, j);
        j = match char_at(s, ws_end) {
            Some(':' | ',') => skip_ws(s, ws_end + 1),
            _ if ws_end > j => ws_end,
            _ => return None,
        };
        if matches!(char_at(s, j), Some('"' | '\'')) {
            j += 1;
        }
        let (_, n) = digit_run(s, j);
        (n >= 4).then(|| &s[j..advance_chars(s, j, n.min(6))])
    })
}

/// `<EPSGCode>\s*(\d{4,6})\s*</EPSGCode>`.
pub(super) fn epsg_xml(s: &str) -> Option<&str> {
    first_match(s, |i| {
        let j = skip_ws(s, keyword_end(s, i, "<EPSGCode>")?);
        let (end, n) = digit_run(s, j);
        keyword_end(s, skip_ws(s, end), "</EPSGCode>")?;
        (4..=6).contains(&n).then(|| &s[j..end])
    })
}

/// `AUTHORITY\s*\[\s*"EPSG"\s*,\s*"(\d{4,6})"\s*\]`.
pub(super) fn epsg_wkt_authority(s: &str) -> Option<&str> {
    first_match(s, |i| {
        let mut j = skip_ws(s, keyword_end(s, i, "AUTHORITY")?);
        j = skip_ws(s, expect(s, j, '[')?);
        j = skip_ws(s, keyword_end(s, j, "\"EPSG\"")?);
        j = expect(s, skip_ws(s, expect(s, j, ',')?), '"')?;
        let (end, n) = digit_run(s, j);
        expect(s, skip_ws(s, expect(s, end, '"')?), ']')?;
        (4..=6).contains(&n).then(|| &s[j..end])
    })
}

/// `<(?:Projected|Geographic)CoordinateSystem\s+[^>]*id="([^"]+)"`: the last non-empty
/// `id="..."` inside the first such opening tag that has one.
pub(super) fn coordinate_system_id(s: &str) -> Option<&str> {
    first_match(s, |i| {
        let kw_end = expect(s, i, '<')
            .and_then(|j| any_keyword_end(s, j, &["Projected", "Geographic"]))
            .and_then(|j| keyword_end(s, j, "CoordinateSystem"))?;
        let first_ws = s[kw_end..].chars().next().filter(|c| c.is_whitespace())?;
        let attrs_start = kw_end + first_ws.len_utf8();
        let attrs_end = s[attrs_start..].find('>').map_or(s.len(), |o| attrs_start + o);
        s[attrs_start..attrs_end].char_indices().rev().find_map(|(o, _)| {
            let value = keyword_end(s, attrs_start + o, "id=\"")?;
            let len = s[value..].find('"')?;
            (len > 0).then(|| &s[value..value + len])
        })
    })
}

/// `<OPEN>\s*([^<]+?)\s*</CLOSE>` for any of the open / close names: the text between the
/// first opening tag whose content is non-empty and runs up to a matching closing tag.
/// The caller trims it, as the regex's lazy group plus trailing `\s*` did.
pub(super) fn tag_text<'a>(s: &'a str, opens: &[&str], closes: &[&str]) -> Option<&'a str> {
    first_match(s, |i| {
        let body = expect(s, i, '<').and_then(|j| any_keyword_end(s, j, opens)).and_then(|j| expect(s, j, '>'))?;
        let lt = s[body..].find('<').map_or(s.len(), |o| body + o);
        if lt == body {
            return None;
        }
        let close = expect(s, lt, '<').and_then(|j| expect(s, j, '/'))?;
        any_keyword_end(s, close, closes).and_then(|j| expect(s, j, '>'))?;
        Some(&s[body..lt])
    })
}

/// `(?:PROJCS|GEOGCS)\s*\[\s*"([^"]+)"`.
pub(super) fn wkt_cs_name(s: &str) -> Option<&str> {
    first_match(s, |i| {
        let mut j = skip_ws(s, any_keyword_end(s, i, &["PROJCS", "GEOGCS"])?);
        j = expect(s, skip_ws(s, expect(s, j, '[')?), '"')?;
        let len = s[j..].find('"')?;
        (len > 0).then(|| &s[j..j + len])
    })
}
