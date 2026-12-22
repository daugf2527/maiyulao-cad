//! Zero-regex lexers for CRS names and EPSG codes in WKT / XML CRS definitions (#279).
//!
//! Keywords compare case-insensitively (ASCII plus the `ſ` / Kelvin-sign folds); whitespace is Unicode `White_Space`.

/// ASCII keyword at `i`, case-insensitive with the same simple case folding the old `(?i)`
/// patterns used: `s` also matches `ſ` (U+017F) and `k` also matches the Kelvin sign (U+212A).
fn keyword_end(s: &str, i: usize, kw: &str) -> Option<usize> {
    let mut j = i;
    for k in kw.chars() {
        let c = s.get(j..)?.chars().next()?;
        let folds = c.eq_ignore_ascii_case(&k)
            || (k.eq_ignore_ascii_case(&'s') && c == '\u{17F}')
            || (k.eq_ignore_ascii_case(&'k') && c == '\u{212A}');
        if !folds {
            return None;
        }
        j += c.len_utf8();
    }
    Some(j)
}

fn skip_ws(s: &str, i: usize) -> usize {
    s.get(i..).map_or(i, |rest| i + (rest.len() - rest.trim_start().len()))
}

fn expect(s: &str, i: usize, c: char) -> Option<usize> {
    s.get(i..)?.starts_with(c).then_some(i + c.len_utf8())
}

fn ascii_digits_end(s: &str, i: usize) -> usize {
    s.as_bytes().get(i..).map_or(i, |r| i + r.iter().take_while(|b| b.is_ascii_digit()).count())
}

/// `(?:PROJCRS|PROJCS|GEOGCRS|GEOGCS)\s*\[\s*"([^"]+)"` at `i`: the quoted name.
fn crs_name_at(s: &str, i: usize) -> Option<&str> {
    let kw_end = ["PROJCRS", "PROJCS", "GEOGCRS", "GEOGCS"].iter().find_map(|kw| keyword_end(s, i, kw))?;
    let open = expect(s, skip_ws(s, expect(s, skip_ws(s, kw_end), '[')?), '"')?;
    let len = s.get(open..)?.find('"')?;
    (len > 0).then(|| &s[open..open + len])
}

/// First WKT1 (`PROJCS`/`GEOGCS`) or WKT2 (`PROJCRS`/`GEOGCRS`) CRS name.
pub(super) fn crs_name(s: &str) -> Option<&str> {
    s.char_indices().find_map(|(i, _)| crs_name_at(s, i))
}

/// `(?:AUTHORITY|ID)\s*\[\s*"EPSG"\s*,\s*"?([0-9]{4,5})"?\s*\]` at `i`: (code, match end).
fn epsg_authority_at(s: &str, i: usize) -> Option<(u32, usize)> {
    let kw_end = ["AUTHORITY", "ID"].iter().find_map(|kw| keyword_end(s, i, kw))?;
    let mut j = skip_ws(s, expect(s, skip_ws(s, kw_end), '[')?);
    j = skip_ws(s, keyword_end(s, j, "\"EPSG\"")?);
    j = skip_ws(s, expect(s, j, ',')?);
    let digits = expect(s, j, '"').unwrap_or(j);
    let digits_end = ascii_digits_end(s, digits);
    if !(4..=5).contains(&(digits_end - digits)) {
        return None;
    }
    let after_quote = expect(s, digits_end, '"').unwrap_or(digits_end);
    let end = expect(s, skip_ws(s, after_quote), ']')?;
    Some((s[digits..digits_end].parse().ok()?, end))
}

/// WKT1 outer `AUTHORITY["EPSG","xxxx"]` / WKT2 `ID["EPSG",xxxx]`: the last match wins,
/// since the top-level CRS authority closes the definition.
pub(super) fn last_epsg_authority(s: &str) -> Option<u32> {
    let mut code = None;
    let mut i = 0;
    while i < s.len() {
        if let Some((c, end)) = epsg_authority_at(s, i) {
            code = Some(c);
            i = end;
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    code
}

/// Characters allowed between `EPSG` and its code: not ASCII alphanumeric, not `<` (so a
/// MapGuide `<Namespace>EPSG Code</Namespace>` never bleeds into Datum/Ellipsoid), and not
/// the Kelvin sign or long s, which case-fold to ASCII letters.
fn is_epsg_gap_char(c: char) -> bool {
    !(c.is_ascii_alphanumeric() || matches!(c, '<' | '\u{212A}' | '\u{17F}'))
}

/// `EPSG[^0-9A-Za-z<]{0,16}([0-9]{4,5})` at `i`.
fn generic_epsg_at(s: &str, i: usize) -> Option<u32> {
    let mut j = keyword_end(s, i, "EPSG")?;
    for c in s[j..].chars().take(16) {
        if !is_epsg_gap_char(c) {
            break;
        }
        j += c.len_utf8();
    }
    let run = ascii_digits_end(s, j) - j;
    (run >= 4).then(|| s[j..j + run.min(5)].parse().ok()).flatten()
}

/// First `EPSG` code in free text, at most 16 separator characters after the keyword.
pub(super) fn generic_epsg(s: &str) -> Option<u32> {
    s.char_indices().find_map(|(i, _)| generic_epsg_at(s, i))
}
