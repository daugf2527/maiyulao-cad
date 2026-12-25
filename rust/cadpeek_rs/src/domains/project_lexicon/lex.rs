//! Zero-regex lexers for the project-graph lexicon (#279). Each function documents the
//! regex it replaces and returns the same capture(s).

use crate::domains::text_lex::{
    char_at, decimal_end, find, find_iter, first_lit, is_ascii_letter_ci, is_cjk, is_digit,
    ascii_boundary, lit, lit_ci, run, run_ends, skip_ws, word_ends, word_starts,
};

/// `\s*[:：=]?\s*` (or `\s*[:：=]\s*` when `required`): the end, when the separator rule holds.
fn label_sep(s: &str, i: usize, seps: &[char], required: bool) -> Option<usize> {
    let j = skip_ws(s, i);
    match char_at(s, j) {
        Some(c) if seps.contains(&c) => Some(skip_ws(s, j + c.len_utf8())),
        _ if required => None,
        _ => Some(j),
    }
}

/// `CJK\s*CJK` two-character label such as `图\s*号`.
fn spaced_pair(s: &str, i: usize, first: &str, second: &str) -> Option<usize> {
    lit(s, skip_ws(s, lit(s, i, first)?), second)
}

/// `(?i)^(?:图\s*号|DWG\.?\s*NO\.?|DRAWING\s*NO\.?|SHEET\s*NO\.?)\s*[:：=]?\s*
/// ([A-Za-z0-9\u4e00-\u9fff][A-Za-z0-9\u4e00-\u9fff._-]{0,24})`
pub(super) fn drawing_no(s: &str) -> Option<&str> {
    let no_label = |head: Option<usize>, dotted_head: bool| -> Option<usize> {
        let mut j = head?;
        if dotted_head {
            j = lit(s, j, ".").unwrap_or(j);
        }
        let j = lit_ci(s, skip_ws(s, j), "NO")?;
        Some(lit(s, j, ".").unwrap_or(j))
    };
    let label_end = spaced_pair(s, 0, "图", "号")
        .or_else(|| no_label(lit_ci(s, 0, "DWG"), true))
        .or_else(|| no_label(lit_ci(s, 0, "DRAWING").map(|e| skip_ws(s, e)), false))
        .or_else(|| no_label(lit_ci(s, 0, "SHEET").map(|e| skip_ws(s, e)), false))?;
    let start = label_sep(s, label_end, &[':', '：', '='], false)?;
    let head = |c: char| is_ascii_letter_ci(c) || c.is_ascii_digit() || is_cjk(c);
    let tail = |c: char| head(c) || matches!(c, '.' | '_' | '-');
    let (first_end, n) = run(s, start, head, 1);
    (n == 1).then(|| &s[start..run(s, first_end, tail, 24).0])
}

/// `(?i)^(?:图\s*名|DRAWING\s*TITLE|SHEET\s*TITLE|TITLE)\s*[:：=]\s*(.+)`
pub(super) fn drawing_title(s: &str) -> Option<&str> {
    let titled = |head: Option<usize>| lit_ci(s, skip_ws(s, head?), "TITLE");
    let label_end = spaced_pair(s, 0, "图", "名")
        .or_else(|| titled(lit_ci(s, 0, "DRAWING")))
        .or_else(|| titled(lit_ci(s, 0, "SHEET")))
        .or_else(|| lit_ci(s, 0, "TITLE"))?;
    let sep = skip_ws(s, label_end);
    let after_sep = sep + char_at(s, sep).filter(|c| matches!(c, ':' | '：' | '='))?.len_utf8();
    // `\s*` gives back whitespace until `.+` (one or more non-newline characters) can start.
    let ws_end = skip_ws(s, after_sep);
    let mut start = ws_end;
    loop {
        if char_at(s, start).is_some_and(|c| c != '\n') {
            let end = s[start..].find('\n').map_or(s.len(), |o| start + o);
            return Some(&s[start..end]);
        }
        if start == after_sep {
            return None;
        }
        start -= s[..start].chars().next_back().map_or(1, char::len_utf8);
    }
}

/// `(?i)^(?:比\s*例|SCALE)\s*[:：=]?\s*\b(1\s*:\s*\d+(?:\.\d+)?|\d+\s*:\s*1)\b`
pub(super) fn printed_scale(s: &str) -> Option<&str> {
    let label_end = spaced_pair(s, 0, "比", "例").or_else(|| lit_ci(s, 0, "SCALE"))?;
    let start = label_sep(s, label_end, &[':', '：', '='], false)?;
    if !ascii_boundary(s, start) {
        return None;
    }
    let one_to_n = || -> Option<usize> {
        let colon = skip_ws(s, lit(s, start, "1")?);
        let digits = skip_ws(s, lit(s, colon, ":")?);
        // `\d+` gives digits back until the boundary holds: between an ASCII digit and a
        // full-width one there is an ASCII boundary. A fraction is tried first.
        run_ends(s, digits, is_digit, 1, usize::MAX).find_map(|int_end| {
            let with_frac = lit(s, int_end, ".").and_then(|dot| {
                run_ends(s, dot, is_digit, 1, usize::MAX).find(|&e| ascii_boundary(s, e))
            });
            with_frac.or_else(|| ascii_boundary(s, int_end).then_some(int_end))
        })
    };
    let n_to_one = || -> Option<usize> {
        let (int_end, n) = run(s, start, is_digit, usize::MAX);
        if n == 0 {
            return None;
        }
        let one = skip_ws(s, lit(s, skip_ws(s, int_end), ":")?);
        lit(s, one, "1").filter(|&e| ascii_boundary(s, e))
    };
    let end = one_to_n().or_else(n_to_one)?;
    Some(&s[start..end])
}

/// `\b(C(?:15|20|25|30|35|40|45|50|55|60|65|70|75|80))\b`, every match.
pub(super) fn concrete_grades(s: &str) -> Vec<&str> {
    const GRADES: [&str; 14] =
        ["15", "20", "25", "30", "35", "40", "45", "50", "55", "60", "65", "70", "75", "80"];
    find_iter(s, |i| {
        if !ascii_boundary(s, i) {
            return None;
        }
        let (_, end) = first_lit(s, lit(s, i, "C")?, &GRADES, false)?;
        ascii_boundary(s, end).then(|| (&s[i..end], end))
    })
}

/// `\b(HPB300|HRB335|HRB400E?|HRB500E?|CRB550|CRB600H)\b`, every match.
pub(super) fn rebar_grades(s: &str) -> Vec<&str> {
    const GRADES: [&str; 8] =
        ["HPB300", "HRB335", "HRB400E", "HRB400", "HRB500E", "HRB500", "CRB550", "CRB600H"];
    find_iter(s, |i| {
        if !ascii_boundary(s, i) {
            return None;
        }
        GRADES
            .iter()
            .filter_map(|g| lit(s, i, g))
            .find(|&e| ascii_boundary(s, e))
            .map(|e| (&s[i..e], e))
    })
}

/// `抗震等级[：:\s为]*([特一二三四]级)`
pub(super) fn seismic_grade_zh(s: &str) -> Option<&str> {
    find(s, |i| {
        let gap = lit(s, i, "抗震等级")?;
        let (grade, _) = run(s, gap, |c| matches!(c, '：' | ':' | '为') || c.is_whitespace(), usize::MAX);
        let (level, n) = run(s, grade, |c| matches!(c, '特' | '一' | '二' | '三' | '四'), 1);
        let end = lit(s, level, "级").filter(|_| n == 1)?;
        Some(&s[grade..end])
    })
}

/// `(?i)SEISMIC\s+(?:DESIGN\s+)?(?:GRADE|CATEGORY|CLASS)\s*[:=]?\s*([A-E1-4]+)`
pub(super) fn seismic_grade_en(s: &str) -> Option<&str> {
    find(s, |i| {
        let ws1 = lit_ci(s, i, "SEISMIC")?;
        let after = skip_ws(s, ws1);
        if after == ws1 {
            return None;
        }
        let design = lit_ci(s, after, "DESIGN").and_then(|e| {
            let w = skip_ws(s, e);
            (w > e).then_some(w)
        });
        let kind_at = |j: usize| first_lit(s, j, &["GRADE", "CATEGORY", "CLASS"], true).map(|(_, e)| e);
        let kind_end = design.and_then(kind_at).or_else(|| kind_at(after))?;
        let start = label_sep(s, kind_end, &[':', '='], false)?;
        let (end, n) = run(s, start, |c| matches!(c.to_ascii_uppercase(), 'A'..='E' | '1'..='4'), usize::MAX);
        (n > 0).then(|| &s[start..end])
    })
}

/// `(?i)\b(GB/T\s*1804-[fmcv]|ISO\s*2768-[fmcv][HKL]?)\b`, every match.
pub(super) fn general_tolerances(s: &str) -> Vec<&str> {
    let class = |j: usize| char_at(s, j).filter(|c| matches!(c.to_ascii_lowercase(), 'f' | 'm' | 'c' | 'v'));
    find_iter(s, |i| {
        if !ascii_boundary(s, i) {
            return None;
        }
        let gb = || -> Option<usize> {
            let j = lit_ci(s, skip_ws(s, lit_ci(s, i, "GB/T")?), "1804-")?;
            let e = j + class(j)?.len_utf8();
            ascii_boundary(s, e).then_some(e)
        };
        let iso = || -> Option<usize> {
            let j = lit_ci(s, skip_ws(s, lit_ci(s, i, "ISO")?), "2768-")?;
            let e = j + class(j)?.len_utf8();
            let hkl = char_at(s, e)
                .filter(|c| matches!(c.to_ascii_uppercase(), 'H' | 'K' | 'L') || *c == '\u{212A}')
                .map(|c| e + c.len_utf8());
            hkl.filter(|&h| ascii_boundary(s, h)).or_else(|| ascii_boundary(s, e).then_some(e))
        };
        let end = gb().or_else(iso)?;
        Some((&s[i..end], end))
    })
}

/// `^(FM|M|C|GM|LM|ML|MC|D-|W-)(\d{2,4}[A-Za-z]?)$`: (prefix, code).
pub(super) fn door_window_code(s: &str) -> Option<(&str, &str)> {
    const PREFIXES: [&str; 9] = ["FM", "M", "C", "GM", "LM", "ML", "MC", "D-", "W-"];
    PREFIXES.iter().find_map(|p| {
        let code = lit(s, 0, p)?;
        let (digits_end, n) = run(s, code, is_digit, usize::MAX);
        let rest = &s[digits_end..];
        let letter_tail = rest.is_empty() || (rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic());
        ((2..=4).contains(&n) && letter_tail).then(|| (&s[..code], &s[code..]))
    })
}

/// The tag alternative shared by the equipment patterns:
/// `(?-u:\b)(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)(?-u:\b)` at `i` (`ci` for
/// `(?i)`): every end the regex can reach, in its backtracking order. A later part of a
/// pattern that fails moves on to the next end.
fn equipment_tag_ends(s: &str, i: usize, ci: bool) -> impl Iterator<Item = usize> + '_ {
    let letter = move |c: char| if ci { is_ascii_letter_ci(c) } else { c.is_ascii_alphabetic() };
    let start_ok = ascii_boundary(s, i);
    let hash = start_ok
        .then(|| {
            let (digits_end, n) = run(s, i, is_digit, usize::MAX);
            lit(s, digits_end, "#").filter(|_| n > 0)
        })
        .flatten();
    let numbered = hash.into_iter().flat_map(move |h| run_ends(s, h, letter, 1, 4));
    let dash = start_ok
        .then(|| {
            let (letters_end, m) = run(s, i, letter, usize::MAX);
            lit(s, letters_end, "-").filter(|_| (1..=4).contains(&m))
        })
        .flatten();
    let dashed = dash
        .into_iter()
        .flat_map(move |d| run_ends(s, d, is_digit, 2, 4))
        .flat_map(move |digits_end| {
            let with_letter = char_at(s, digits_end).filter(|&c| letter(c)).map(|c| digits_end + c.len_utf8());
            with_letter.into_iter().chain(std::iter::once(digits_end))
        });
    numbered.chain(dashed).filter(move |&e| ascii_boundary(s, e))
}

/// `\b(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)\b`
pub(super) fn equipment_tag(s: &str) -> Option<&str> {
    find(s, |i| equipment_tag_ends(s, i, false).next().map(|e| &s[i..e]))
}

/// `\b(\d{3,4})\s*[xX×*]\s*(\d{3,4})\b`: (width, height).
pub(super) fn dimension_pair(s: &str) -> Option<(&str, &str)> {
    find(s, |i| {
        if !ascii_boundary(s, i) {
            return None;
        }
        let (w_end, n) = run(s, i, is_digit, usize::MAX);
        let sep = skip_ws(s, w_end);
        let c = char_at(s, sep).filter(|c| matches!(c, 'x' | 'X' | '×' | '*') && (3..=4).contains(&n))?;
        let h = skip_ws(s, sep + c.len_utf8());
        let h_end = run_ends(s, h, is_digit, 3, 4).find(|&e| ascii_boundary(s, e))?;
        Some((&s[i..w_end], &s[h..h_end]))
    })
}

/// `(甲级|乙级|丙级|\d+(?:\.\d+)?\s*(?:HR|H|MIN))`
pub(super) fn fire_rating(s: &str) -> Option<&str> {
    find(s, |i| {
        let end = first_lit(s, i, &["甲级", "乙级", "丙级"], false).map(|(_, e)| e).or_else(|| {
            let unit = skip_ws(s, decimal_end(s, i)?);
            first_lit(s, unit, &["HR", "H", "MIN"], false).map(|(_, e)| e)
        })?;
        Some(&s[i..end])
    })
}

/// `\d+(?:\.\d+)?\s*(?:UNIT)` with the first unit (in order) that `accept`s its end.
fn rated_value_end(s: &str, i: usize, units: &[&str], accept: impl Fn(usize) -> bool) -> Option<usize> {
    let unit = skip_ws(s, decimal_end(s, i)?);
    units.iter().find_map(|u| {
        if *u == "DN" {
            run_ends(s, lit_ci(s, unit, "DN")?, is_digit, 1, usize::MAX).find(|&e| accept(e))
        } else {
            lit_ci(s, unit, u).filter(|&e| accept(e))
        }
    })
}

/// `(?i)\b(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|A|kV|V|m3/h|kPa|HP|RT|DN\d+))\b`
pub(super) fn equipment_rating(s: &str) -> Option<&str> {
    const UNITS: [&str; 12] = ["kVA", "kW", "MVA", "MW", "A", "kV", "V", "m3/h", "kPa", "HP", "RT", "DN"];
    find(s, |i| {
        if !ascii_boundary(s, i) {
            return None;
        }
        rated_value_end(s, i, &UNITS, |e| ascii_boundary(s, e)).map(|e| &s[i..e])
    })
}

/// `(?i)(?:数量|QTY|COUNT|TOTAL|共)\s*[:：=]?\s*(\d+)`
pub(super) fn labeled_quantity(s: &str) -> Option<&str> {
    find(s, |i| {
        let (_, label_end) = first_lit(s, i, &["数量", "QTY", "COUNT", "TOTAL", "共"], true)?;
        let start = label_sep(s, label_end, &[':', '：', '='], false)?;
        let (end, n) = run(s, start, is_digit, usize::MAX);
        (n > 0).then(|| &s[start..end])
    })
}

/// `(?i)\b(TAG)\b[^0-9A-Za-z\n]{0,12}(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|kV|A|HP|RT|m3/h|kPa))`
/// with `TAG` the equipment tag alternative, every match: (tag, spec).
pub(super) fn equipment_specs(s: &str) -> Vec<(&str, &str)> {
    const UNITS: [&str; 10] = ["kVA", "kW", "MVA", "MW", "kV", "A", "HP", "RT", "m3/h", "kPa"];
    let gap = |c: char| !(c.is_ascii_alphanumeric() || is_ascii_letter_ci(c) || c == '\n');
    find_iter(s, |i| {
        equipment_tag_ends(s, i, true).find_map(|tag_end| {
            // `{0,12}` is greedy and the gap class admits full-width digits, so the value may
            // start inside the gap: try the longest gap first.
            run_ends(s, tag_end, gap, 0, 12).find_map(|spec| {
                let end = rated_value_end(s, spec, &UNITS, |_| true)?;
                Some(((&s[i..tag_end], &s[spec..end]), end))
            })
        })
    })
}

/// `[A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?` at `i` (`ci` for `(?i)`); the end after the
/// greedy optional letter.
fn sheet_no_end(s: &str, i: usize, ci: bool) -> Option<(usize, usize)> {
    let letter = |c: char| if ci { is_ascii_letter_ci(c) } else { c.is_ascii_alphabetic() };
    let (head_end, m) = run(s, i, |c| letter(c) || is_cjk(c), usize::MAX);
    let dash = lit(s, head_end, "-").filter(|_| (1..=4).contains(&m))?;
    let (digits_end, n) = run(s, dash, is_digit, 4);
    if n == 0 {
        return None;
    }
    let with_letter = char_at(s, digits_end).filter(|&c| letter(c)).map(|c| digits_end + c.len_utf8());
    Some((digits_end, with_letter.unwrap_or(digits_end)))
}

/// `(?i)(?:DETAIL|详图|节点|大样)\s*([A-Za-z0-9]+)\s*/\s*(SHEET_NO)`: (label, sheet).
pub(super) fn inline_detail_callout(s: &str) -> Option<(&str, &str)> {
    find(s, |i| {
        let (_, label_end) = first_lit(s, i, &["DETAIL", "详图", "节点", "大样"], true)?;
        let num = skip_ws(s, label_end);
        let (num_end, n) = run(s, num, |c| c.is_ascii_alphanumeric() || is_ascii_letter_ci(c), usize::MAX);
        let slash = skip_ws(s, num_end);
        let sheet = skip_ws(s, lit(s, slash, "/").filter(|_| n > 0)?);
        let (_, end) = sheet_no_end(s, sheet, true)?;
        Some((&s[num..num_end], &s[sheet..end]))
    })
}

/// `^\s*([A-Za-z0-9]{1,3})\s*/\s*(SHEET_NO)\s*$`: (label, sheet).
pub(super) fn bare_detail_callout(s: &str) -> Option<(&str, &str)> {
    let num = skip_ws(s, 0);
    let (num_end, n) = run(s, num, |c| c.is_ascii_alphanumeric(), usize::MAX);
    let slash = skip_ws(s, num_end);
    let sheet = skip_ws(s, lit(s, slash, "/").filter(|_| (1..=3).contains(&n))?);
    let (bare_end, lettered_end) = sheet_no_end(s, sheet, false)?;
    [lettered_end, bare_end]
        .into_iter()
        .find(|&e| skip_ws(s, e) == s.len())
        .map(|e| (&s[num..num_end], &s[sheet..e]))
}

/// `^[A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?$`
pub(super) fn is_sheet_no(s: &str) -> bool {
    sheet_no_end(s, 0, false).is_some_and(|(bare, lettered)| bare == s.len() || lettered == s.len())
}

/// `^[A-Za-z0-9]{1,3}$`
pub(super) fn is_detail_number(s: &str) -> bool {
    (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `(?i)(?:DETAIL|详图|节点|大样)\s*#?\s*([A-Za-z0-9]{1,3})\b|\b([A-Za-z0-9]{1,3})\s*号(?:详图|节点|大样)`,
/// every match: the label from whichever alternative matched.
pub(super) fn defined_detail_labels(s: &str) -> Vec<&str> {
    const LABELS: [&str; 4] = ["DETAIL", "详图", "节点", "大样"];
    let alnum = |c: char| c.is_ascii_alphanumeric() || is_ascii_letter_ci(c);
    find_iter(s, |i| {
        let titled = || -> Option<(&str, usize)> {
            let (_, label_end) = first_lit(s, i, &LABELS, true)?;
            let hash = skip_ws(s, label_end);
            let num = skip_ws(s, lit(s, hash, "#").unwrap_or(hash));
            let (end, n) = run(s, num, alnum, usize::MAX);
            ((1..=3).contains(&n) && word_ends(s, end)).then(|| (&s[num..end], end))
        };
        let numbered = || -> Option<(&str, usize)> {
            if !word_starts(s, i) {
                return None;
            }
            let (num_end, n) = run(s, i, alnum, usize::MAX);
            let hao = lit(s, skip_ws(s, num_end), "号").filter(|_| (1..=3).contains(&n))?;
            let (_, end) = first_lit(s, hao, &LABELS[1..], false)?;
            Some((&s[i..num_end], end))
        };
        titled().or_else(numbered)
    })
}

/// `\b(FM\d{4}[A-Za-z]?|M\d{4}[A-Za-z]?|C\d{4}[A-Za-z]?|GM\d{4}[A-Za-z]?|D-\d{2,4}[A-Za-z]?|W-\d{2,4}[A-Za-z]?)\b`,
/// every match.
pub(super) fn plan_door_window_tags(s: &str) -> Vec<&str> {
    find_iter(s, |i| plan_tag_at(s, i).map(|e| (&s[i..e], e)))
}

/// The first [`plan_door_window_tags`] match.
pub(super) fn plan_door_window_tag(s: &str) -> Option<&str> {
    find(s, |i| plan_tag_at(s, i).map(|e| &s[i..e]))
}

fn plan_tag_at(s: &str, i: usize) -> Option<usize> {
    if !ascii_boundary(s, i) {
        return None;
    }
    const PREFIXES: [(&str, usize, usize); 6] =
        [("FM", 4, 4), ("M", 4, 4), ("C", 4, 4), ("GM", 4, 4), ("D-", 2, 4), ("W-", 2, 4)];
    PREFIXES.iter().find_map(|&(p, lo, hi)| {
        let digits = lit(s, i, p)?;
        run_ends(s, digits, is_digit, lo, hi)
            .find_map(|digits_end| optional_letter_end(s, digits_end, |c| c.is_ascii_alphabetic()))
    })
}

/// `[A-Za-z]?(?-u:\b)` at `i` (letter class from `letter`): with the letter first, then
/// without it.
fn optional_letter_end(s: &str, i: usize, letter: impl Fn(char) -> bool) -> Option<usize> {
    char_at(s, i)
        .filter(|&c| letter(c))
        .map(|c| i + c.len_utf8())
        .filter(|&e| ascii_boundary(s, e))
        .or_else(|| ascii_boundary(s, i).then_some(i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_next_to_cjk_text_match_with_ascii_boundaries() {
        assert_eq!(printed_scale("比例1:100"), Some("1:100"));
        assert_eq!(concrete_grades("采用C35混凝土，垫层为C20"), vec!["C35", "C20"]);
        assert_eq!(rebar_grades("钢筋HRB400E级"), vec!["HRB400E"]);
        assert_eq!(general_tolerances("未注公差按GB/T 1804-m执行"), vec!["GB/T 1804-m"]);
        assert_eq!(equipment_tag("设1#TR变压器"), Some("1#TR"));
        assert_eq!(equipment_specs("设1#TR变压器630kVA一台"), vec![("1#TR", "630kVA")]);
        assert_eq!(dimension_pair("洞口900x2100高"), Some(("900", "2100")));
        assert_eq!(equipment_rating("功率50kVA台"), Some("50kVA"));
        assert_eq!(plan_door_window_tags("设M1021门和C1515窗"), vec!["M1021", "C1515"]);
    }

    #[test]
    fn detail_labels_keep_the_unicode_boundary() {
        assert_eq!(defined_detail_labels("详图1"), vec!["1"]);
        assert!(defined_detail_labels("详图1中").is_empty(), "ideograph after the label is a word char");
        assert_eq!(defined_detail_labels("2号大样"), vec!["2"]);
        assert!(defined_detail_labels("中2号大样").is_empty());
    }

    #[test]
    fn longer_identifiers_are_not_tokens() {
        assert!(concrete_grades("XC35 C350 C35_").is_empty());
        assert!(rebar_grades("HRB4000 AHRB400").is_empty());
        assert_eq!(plan_door_window_tag("M10210 AM1021 M1021A"), Some("M1021A"));
        assert_eq!(equipment_tag("ABCDE-12"), None);
        assert_eq!(dimension_pair("12345x2100"), None);
        assert_eq!(equipment_rating("50kVAX"), None);
        assert!(general_tolerances("GB/T 1804-mx").is_empty());
    }

    #[test]
    fn long_s_and_kelvin_fold_under_case_insensitive_patterns() {
        assert_eq!(printed_scale("\u{17F}CALE 1:50"), Some("1:50"));
        assert_eq!(equipment_rating("10 \u{212A}VA"), Some("10 \u{212A}VA"));
        // The Kelvin sign is not an ASCII word character, so the boundary falls before it.
        assert_eq!(general_tolerances("ISO 2768-m\u{212A}"), vec!["ISO 2768-m"]);
        assert_eq!(general_tolerances("ISO 2768-mK"), vec!["ISO 2768-mK"]);
    }

    #[test]
    fn full_width_digits_are_digits_but_not_ascii_word_characters() {
        assert_eq!(concrete_grades("１C35"), vec!["C35"]);
        // No ASCII word character on either side of a full-width run: no boundary inside it.
        assert_eq!(printed_scale("比例 1:１００"), None);
        assert_eq!(printed_scale("比例1:5０"), Some("1:5"));
        // `\d{2,4}` gives digits back to reach a boundary between ASCII and full-width digits.
        assert_eq!(plan_door_window_tag("W-900９xf"), Some("W-900９"));
        assert_eq!(equipment_tag("C-１６kV"), Some("C-１６"));
        assert_eq!(dimension_pair("900x1021１630"), Some(("900", "1021")));
        assert_eq!(equipment_specs("MC-900１kV"), vec![("MC-900", "１kV")]);
    }

    #[test]
    fn line_breaks_end_labels_and_gaps() {
        assert_eq!(printed_scale("比例1:100\r\n"), Some("1:100"));
        assert_eq!(defined_detail_labels("详图1\r\n2号大样"), vec!["1", "2"]);
        assert!(equipment_specs("1#TR\n630kVA").is_empty(), "the gap class excludes \\n");
        assert_eq!(equipment_specs("1#TR\r630kVA"), vec![("1#TR", "630kVA")]);
        assert_eq!(drawing_title("图名：首层平面图\r"), Some("首层平面图\r"));
        assert_eq!(labeled_quantity("数量：\n3"), Some("3"));
    }

    /// Every lexer against the regex it replaced, over a deterministic corpus built from
    /// the fragments that steer each pattern (CJK, full-width digits, `ſ`, Kelvin, breaks).
    #[test]
    fn lexers_match_the_regexes_they_replace() {
        use regex::Regex;
        let re = |p: &str| Regex::new(p).expect("valid regex");
        let first = |r: &Regex, s: &str| r.captures(s).and_then(|c| c.get(1)).map(|m| m.as_str().to_owned());
        let all = |r: &Regex, s: &str| -> Vec<String> {
            r.captures_iter(s).filter_map(|c| c.get(1)).map(|m| m.as_str().to_owned()).collect()
        };
        let pair = |r: &Regex, s: &str| {
            r.captures(s).map(|c| (c[1].to_owned(), c[2].to_owned()))
        };
        let re_no = re(r"(?i)^(?:图\s*号|DWG\.?\s*NO\.?|DRAWING\s*NO\.?|SHEET\s*NO\.?)\s*[:：=]?\s*([A-Za-z0-9\u4e00-\u9fff][A-Za-z0-9\u4e00-\u9fff._-]{0,24})");
        let re_title = re(r"(?i)^(?:图\s*名|DRAWING\s*TITLE|SHEET\s*TITLE|TITLE)\s*[:：=]\s*(.+)");
        let re_scale = re(r"(?i)^(?:比\s*例|SCALE)\s*[:：=]?\s*(?-u:\b)(1\s*:\s*\d+(?:\.\d+)?|\d+\s*:\s*1)(?-u:\b)");
        let re_conc = re(r"(?-u:\b)(C(?:15|20|25|30|35|40|45|50|55|60|65|70|75|80))(?-u:\b)");
        let re_rebar = re(r"(?-u:\b)(HPB300|HRB335|HRB400E?|HRB500E?|CRB550|CRB600H)(?-u:\b)");
        let re_szh = re(r"抗震等级[：:\s为]*([特一二三四]级)");
        let re_sen = re(r"(?i)SEISMIC\s+(?:DESIGN\s+)?(?:GRADE|CATEGORY|CLASS)\s*[:=]?\s*([A-E1-4]+)");
        let re_tol = re(r"(?i)(?-u:\b)(GB/T\s*1804-[fmcv]|ISO\s*2768-[fmcv][HKL]?)(?-u:\b)");
        let re_dw = re(r"^(FM|M|C|GM|LM|ML|MC|D-|W-)(\d{2,4}[A-Za-z]?)$");
        let re_eq = re(r"(?-u:\b)(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)(?-u:\b)");
        let re_dim = re(r"(?-u:\b)(\d{3,4})\s*[xX×*]\s*(\d{3,4})(?-u:\b)");
        let re_fire = re(r"(甲级|乙级|丙级|\d+(?:\.\d+)?\s*(?:HR|H|MIN))");
        let re_rat = re(r"(?i)(?-u:\b)(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|A|kV|V|m3/h|kPa|HP|RT|DN\d+))(?-u:\b)");
        let re_qty = re(r"(?i)(?:数量|QTY|COUNT|TOTAL|共)\s*[:：=]?\s*(\d+)");
        let re_spec = re(r"(?i)(?-u:\b)(\d+#[A-Za-z]{1,4}|[A-Za-z]{1,4}-\d{2,4}[A-Za-z]?)(?-u:\b)[^0-9A-Za-z\n]{0,12}(\d+(?:\.\d+)?\s*(?:kVA|kW|MVA|MW|kV|A|HP|RT|m3/h|kPa))");
        let re_inl = re(r"(?i)(?:DETAIL|详图|节点|大样)\s*([A-Za-z0-9]+)\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)");
        let re_bare = re(r"^\s*([A-Za-z0-9]{1,3})\s*/\s*([A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?)\s*$");
        let re_sn = re(r"^[A-Za-z\u4e00-\u9fff]{1,4}-\d{1,4}[A-Za-z]?$");
        let re_num = re(r"^[A-Za-z0-9]{1,3}$");
        let re_def = re(r"(?i)(?:DETAIL|详图|节点|大样)\s*#?\s*([A-Za-z0-9]{1,3})\b|\b([A-Za-z0-9]{1,3})\s*号(?:详图|节点|大样)");
        let re_tag = re(r"(?-u:\b)(FM\d{4}[A-Za-z]?|M\d{4}[A-Za-z]?|C\d{4}[A-Za-z]?|GM\d{4}[A-Za-z]?|D-\d{2,4}[A-Za-z]?|W-\d{2,4}[A-Za-z]?)(?-u:\b)");

        const FRAGS: &[&str] = &[
            "1", ":", "：", "=", "0", "5", "9", "3", "4", "2", "６", "１", "C", "H", "R", "B", "E",
            "GB/T", "ISO", "1804", "2768", "-", "f", "m", "L", "K", "\u{212A}", "\u{17F}", "s",
            "x", "×", "*", " ", "\n", "\r\n", "比例", "SCALE", "采用", "混凝土", "级", "为", "#",
            "TR", "kVA", "kW", "A", "V", "DN", "m3/h", "kPa", "HP", "RT", "M", "FM", "W-", "D-",
            "GM", "MC", "DETAIL", "详图", "大样", "号", "/", "图号", "图名", "TITLE", "DWG", "NO",
            ".", "_", "a", "é", "HRB400", "C35", "抗震等级", "二级", "SEISMIC", "GRADE", "数量",
            "QTY", "甲级", "MIN", "\u{3000}", "1021", "900", "630",
        ];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = |k: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % k as u64) as usize
        };
        for _ in 0..40_000 {
            let n = 1 + next(8);
            let s: String = (0..n).map(|_| FRAGS[next(FRAGS.len())]).collect();
            let s = s.as_str();
            let own = |v: Option<&str>| v.map(str::to_owned);
            let owns = |v: Vec<&str>| v.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let own2 = |v: Option<(&str, &str)>| v.map(|(a, b)| (a.to_owned(), b.to_owned()));
            assert_eq!(first(&re_no, s), own(drawing_no(s)), "drawing_no {s:?}");
            assert_eq!(first(&re_title, s), own(drawing_title(s)), "drawing_title {s:?}");
            assert_eq!(first(&re_scale, s), own(printed_scale(s)), "printed_scale {s:?}");
            assert_eq!(all(&re_conc, s), owns(concrete_grades(s)), "concrete_grades {s:?}");
            assert_eq!(all(&re_rebar, s), owns(rebar_grades(s)), "rebar_grades {s:?}");
            assert_eq!(first(&re_szh, s), own(seismic_grade_zh(s)), "seismic_grade_zh {s:?}");
            assert_eq!(first(&re_sen, s), own(seismic_grade_en(s)), "seismic_grade_en {s:?}");
            assert_eq!(all(&re_tol, s), owns(general_tolerances(s)), "general_tolerances {s:?}");
            assert_eq!(pair(&re_dw, s), own2(door_window_code(s)), "door_window_code {s:?}");
            assert_eq!(first(&re_eq, s), own(equipment_tag(s)), "equipment_tag {s:?}");
            assert_eq!(pair(&re_dim, s), own2(dimension_pair(s)), "dimension_pair {s:?}");
            assert_eq!(first(&re_fire, s), own(fire_rating(s)), "fire_rating {s:?}");
            assert_eq!(first(&re_rat, s), own(equipment_rating(s)), "equipment_rating {s:?}");
            assert_eq!(first(&re_qty, s), own(labeled_quantity(s)), "labeled_quantity {s:?}");
            let specs: Vec<(String, String)> =
                re_spec.captures_iter(s).map(|c| (c[1].to_owned(), c[2].to_owned())).collect();
            let got: Vec<(String, String)> =
                equipment_specs(s).into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
            assert_eq!(specs, got, "equipment_specs {s:?}");
            assert_eq!(pair(&re_inl, s), own2(inline_detail_callout(s)), "inline_detail_callout {s:?}");
            assert_eq!(pair(&re_bare, s), own2(bare_detail_callout(s)), "bare_detail_callout {s:?}");
            assert_eq!(re_sn.is_match(s), is_sheet_no(s), "is_sheet_no {s:?}");
            assert_eq!(re_num.is_match(s), is_detail_number(s), "is_detail_number {s:?}");
            let labels: Vec<String> = re_def
                .captures_iter(s)
                .filter_map(|c| c.get(1).or_else(|| c.get(2)))
                .map(|m| m.as_str().to_owned())
                .collect();
            assert_eq!(labels, owns(defined_detail_labels(s)), "defined_detail_labels {s:?}");
            assert_eq!(all(&re_tag, s), owns(plan_door_window_tags(s)), "plan_door_window_tags {s:?}");
            assert_eq!(first(&re_tag, s), own(plan_door_window_tag(s)), "plan_door_window_tag {s:?}");
        }
    }
}
