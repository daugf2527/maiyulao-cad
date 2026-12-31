//! Zero-regex lexers for the MCAD annotation parsers (#279). Each function documents the
//! regex it replaces and returns the same match span and capture(s). Character classes
//! follow `domains::text_lex` (`\d` is ASCII plus full-width digits).

use crate::domains::text_lex::{
    char_at, decimal_end, find, find_iter, first_lit, is_ascii_letter_ci, is_digit, lit, lit_ci, run, skip_ws,
};

/// `\d+(?:[SEP]\d+)?|[SEP]\d+` at `i`, greedy, with `SEP` the characters in `seps`.
fn number_end(s: &str, i: usize, seps: &[char]) -> Option<usize> {
    let is_sep = |j: usize| char_at(s, j).filter(|c| seps.contains(c)).map(char::len_utf8);
    let (int_end, n) = run(s, i, is_digit, usize::MAX);
    if n > 0 {
        let frac = is_sep(int_end).and_then(|w| {
            let (end, m) = run(s, int_end + w, is_digit, usize::MAX);
            (m > 0).then_some(end)
        });
        return Some(frac.unwrap_or(int_end));
    }
    let w = is_sep(i)?;
    let (end, m) = run(s, i + w, is_digit, usize::MAX);
    (m > 0).then_some(end)
}

/// `\d+(?:\.\d+)?|\.\d+` at `i`.
fn dot_number_end(s: &str, i: usize) -> Option<usize> {
    number_end(s, i, &['.'])
}

/// `\d+` at `i`.
fn digits_end(s: &str, i: usize) -> Option<usize> {
    let (end, n) = run(s, i, is_digit, usize::MAX);
    (n > 0).then_some(end)
}

/// One character of `chars` at `i`.
fn one_of(s: &str, i: usize, chars: &[char]) -> Option<usize> {
    char_at(s, i).filter(|c| chars.contains(c)).map(|c| i + c.len_utf8())
}

/// `\s*$`.
fn only_ws_after(s: &str, i: usize) -> bool {
    skip_ws(s, i) == s.len()
}

/// One ISO 286 fit token: the full match span and its captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FitToken<'a> {
    pub start: usize,
    pub end: usize,
    pub nominal: &'a str,
    pub zone: (&'a str, &'a str),
    pub mate: Option<(&'a str, &'a str)>,
}

/// `(JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2})` at `i`: the letters and the grade.
fn fit_zone(s: &str, i: usize) -> Option<(&str, &str, usize)> {
    let single = |c: char| {
        let u = c.to_ascii_uppercase();
        c.is_ascii_alphabetic() && u <= 'U' && !matches!(u, 'I' | 'O')
    };
    let pair = first_lit(s, i, &["JS", "js"], false).map(|(_, e)| e);
    let one = char_at(s, i).filter(|&c| single(c)).map(|c| i + c.len_utf8());
    pair.into_iter().chain(one).find_map(|letters_end| {
        let (grade_end, n) = run(s, letters_end, is_digit, 2);
        (n > 0).then(|| (&s[i..letters_end], &s[letters_end..grade_end], grade_end))
    })
}

/// `(?x) (?:(?:[ØΦøφ∅⌀\u{FF26}]|%%[cC])\s*)? ((?:\d+(?:[.,]\d+)?|[.,]\d+)) \s*
/// (ZONE)(\d{1,2}) (?:\s*/\s*(ZONE)(\d{1,2}))?`, every match.
pub(super) fn fit_tokens(s: &str) -> Vec<FitToken<'_>> {
    const DIA: [char; 7] = ['Ø', 'Φ', 'ø', 'φ', '∅', '⌀', '\u{FF26}'];
    let body = |start: usize, j: usize| -> Option<(FitToken<'_>, usize)> {
        let nominal_end = number_end(s, j, &['.', ','])?;
        let (letters, grade, end) = fit_zone(s, skip_ws(s, nominal_end))?;
        let mate = lit(s, skip_ws(s, end), "/").and_then(|slash| fit_zone(s, skip_ws(s, slash)));
        let end = mate.map_or(end, |(_, _, e)| e);
        let token = FitToken {
            start,
            end,
            nominal: &s[j..nominal_end],
            zone: (letters, grade),
            mate: mate.map(|(l, g, _)| (l, g)),
        };
        Some((token, end))
    };
    find_iter(s, |i| {
        let prefix = one_of(s, i, &DIA).or_else(|| first_lit(s, i, &["%%c", "%%C"], false).map(|(_, e)| e));
        prefix.and_then(|p| body(i, skip_ws(s, p))).or_else(|| body(i, i))
    })
}

/// `(?i)` `[^A-Za-z]|$` at `i`: the end of the string or a character that is no letter
/// (under `(?i)` the class also holds `ſ` and the Kelvin sign).
fn no_letter_at(s: &str, i: usize) -> bool {
    !char_at(s, i).is_some_and(is_ascii_letter_ci)
}

/// `\s*[-—\s]\s*` at `i`.
fn class_sep_end(s: &str, i: usize) -> Option<usize> {
    let j = skip_ws(s, i);
    match one_of(s, j, &['-', '—']) {
        Some(k) => Some(skip_ws(s, k)),
        None => (j > i).then_some(j),
    }
}

/// `(?i)[fmcv]` at `i`.
fn tolerance_class(s: &str, i: usize) -> Option<usize> {
    char_at(s, i)
        .filter(|c| matches!(c.to_ascii_lowercase(), 'f' | 'm' | 'c' | 'v'))
        .map(|c| i + c.len_utf8())
}

/// `(?i)GB\s*/?\s*T?\s*1804(?:\s*[-—]\s*2000)?\s*[-—\s]\s*([fmcv])(?:[^A-Za-z]|$)`: the class.
pub(super) fn gbt_1804_class(s: &str) -> Option<&str> {
    find(s, |i| {
        let j = skip_ws(s, lit_ci(s, i, "GB")?);
        let j = skip_ws(s, lit(s, j, "/").unwrap_or(j));
        let j = skip_ws(s, lit_ci(s, j, "T").unwrap_or(j));
        let after_no = lit(s, j, "1804")?;
        let edition = one_of(s, skip_ws(s, after_no), &['-', '—'])
            .and_then(|d| lit(s, skip_ws(s, d), "2000"));
        edition.into_iter().chain(std::iter::once(after_no)).find_map(|k| {
            let cls = class_sep_end(s, k)?;
            let end = tolerance_class(s, cls)?;
            no_letter_at(s, end).then(|| &s[cls..end])
        })
    })
}

/// `(?i)ISO\s*2768(?:\s*-\s*[12])?\s*[-—\s]\s*([fmcv])([HKL])?(?:[^A-Za-z]|$)`: the linear
/// class and the optional geometric class.
pub(super) fn iso_2768_classes(s: &str) -> Option<(&str, Option<&str>)> {
    find(s, |i| {
        let after_no = lit(s, skip_ws(s, lit_ci(s, i, "ISO")?), "2768")?;
        let part = lit(s, skip_ws(s, after_no), "-").and_then(|d| one_of(s, skip_ws(s, d), &['1', '2']));
        part.into_iter().chain(std::iter::once(after_no)).find_map(|k| {
            let cls = class_sep_end(s, k)?;
            let end = tolerance_class(s, cls)?;
            let geo = char_at(s, end)
                .filter(|&c| matches!(c.to_ascii_uppercase(), 'H' | 'K' | 'L') || c == '\u{212A}')
                .map(|c| end + c.len_utf8());
            match geo {
                Some(g) if no_letter_at(s, g) => Some((&s[cls..end], Some(&s[end..g]))),
                _ => no_letter_at(s, end).then(|| (&s[cls..end], None)),
            }
        })
    })
}

/// `\s*[x×]\s*45\s*[°度]?` at `i` (`ci` lets `X` stand for `x`).
fn x45_end(s: &str, i: usize, ci: bool) -> Option<usize> {
    let times: &[char] = if ci { &['x', 'X', '×'] } else { &['x', '×'] };
    let j = skip_ws(s, lit(s, skip_ws(s, one_of(s, skip_ws(s, i), times)?), "45")?);
    Some(one_of(s, j, &['°', '度']).unwrap_or(j))
}

/// `(?i)^\s*(?:\d+\s*[-x×]\s*)?C(\d+(?:\.\d+)?)(?:\s*[x×]\s*45\s*[°度]?)?\s*$`: the size.
pub(super) fn chamfer_override_size(s: &str) -> Option<&str> {
    let j = skip_ws(s, 0);
    let c = digits_end(s, j)
        .and_then(|d| one_of(s, skip_ws(s, d), &['-', 'x', 'X', '×']))
        .map_or(j, |t| skip_ws(s, t));
    let size = lit_ci(s, c, "C")?;
    let size_end = decimal_end(s, size)?;
    let tail = x45_end(s, size_end, true).unwrap_or(size_end);
    only_ws_after(s, tail).then(|| &s[size..size_end])
}

/// The thread designation alternative at `i`, greedy:
/// `M\d+(?:\.\d+)?(?:[xX×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?|(?i:Tr)\d+[xX×]\d+(?:\.\d+)?|
/// (?i:G)\s*\d+/\d+|(?i:NPT)\s*\d+/\d+`.
fn thread_end(s: &str, i: usize) -> Option<usize> {
    const TIMES: [char; 3] = ['x', 'X', '×'];
    let metric = || -> Option<usize> {
        let d = decimal_end(s, lit(s, i, "M")?)?;
        let d = one_of(s, d, &TIMES).and_then(|x| decimal_end(s, x)).unwrap_or(d);
        let class = lit(s, d, "-")
            .and_then(|h| one_of(s, h, &['4', '5', '6', '7', '8']))
            .and_then(|g| char_at(s, g).filter(char::is_ascii_alphabetic).map(|c| g + c.len_utf8()));
        Some(class.unwrap_or(d))
    };
    let trapezoidal = || decimal_end(s, one_of(s, digits_end(s, lit_ci(s, i, "TR")?)?, &TIMES)?);
    let pipe = |name: &str| -> Option<usize> {
        let d = digits_end(s, skip_ws(s, lit_ci(s, i, name)?))?;
        digits_end(s, lit(s, d, "/")?)
    };
    metric().or_else(trapezoidal).or_else(|| pipe("G")).or_else(|| pipe("NPT"))
}

/// `^\s*(?:\d+\s*[-xX×]\s*)?(?:THREAD)\s*$`
pub(super) fn is_thread_designation(s: &str) -> bool {
    let j = skip_ws(s, 0);
    let start = digits_end(s, j)
        .and_then(|d| one_of(s, skip_ws(s, d), &['-', 'x', 'X', '×']))
        .map_or(j, |t| skip_ws(s, t));
    thread_end(s, start).is_some_and(|e| only_ws_after(s, e))
}

/// `(THREAD)`, every match: its span.
pub(super) fn thread_callouts(s: &str) -> Vec<(usize, usize)> {
    find_iter(s, |i| thread_end(s, i).map(|e| ((i, e), e)))
}

/// `(?i)(Ra|Rz|Ry)` at `i`.
fn roughness_param(s: &str, i: usize) -> Option<usize> {
    first_lit(s, i, &["Ra", "Rz", "Ry"], true).map(|(_, e)| e)
}

/// `\s*[=:]?\s*` at `i`.
fn assign_end(s: &str, i: usize) -> usize {
    let j = skip_ws(s, i);
    skip_ws(s, one_of(s, j, &['=', ':']).unwrap_or(j))
}

/// `(?i)^\s*(Ra|Rz|Ry)?\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))\s*$`: (parameter, value).
pub(super) fn roughness_label(s: &str) -> Option<(Option<&str>, &str)> {
    let j = skip_ws(s, 0);
    let param = roughness_param(s, j);
    let value = assign_end(s, param.unwrap_or(j));
    let value_end = number_end(s, value, &['.', ','])?;
    only_ws_after(s, value_end).then(|| (param.map(|p| &s[j..p]), &s[value..value_end]))
}

/// `(?i)(Ra|Rz|Ry)\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))`, every match:
/// (span, parameter, value).
pub(super) fn roughness_callouts(s: &str) -> Vec<((usize, usize), &str, &str)> {
    find_iter(s, |i| {
        let p = roughness_param(s, i)?;
        let value = assign_end(s, p);
        let end = number_end(s, value, &['.', ','])?;
        Some((((i, end), &s[i..p], &s[value..end]), end))
    })
}

/// `(?:±|\+/-|\+-|%%p|%%P)\s*((?:\d+(?:\.\d+)?|\.\d+))`: the value.
pub(super) fn symmetric_tolerance(s: &str) -> Option<&str> {
    find(s, |i| {
        let (_, sign) = first_lit(s, i, &["±", "+/-", "+-", "%%p", "%%P"], false)?;
        let value = skip_ws(s, sign);
        Some(&s[value..dot_number_end(s, value)?])
    })
}

/// `[+-]\s*(?:\d+(?:\.\d+)?|\.\d+)` at `i`.
fn signed_end(s: &str, i: usize) -> Option<usize> {
    dot_number_end(s, skip_ws(s, one_of(s, i, &['+', '-'])?))
}

/// `([+-]\s*N|0)\s*[/\^]\s*([+-]\s*N|0)|([+-]\s*N)\s+([+-]\s*N)` with
/// `N = \d+(?:\.\d+)?|\.\d+`: the two deviations, as written.
pub(super) fn asymmetric_tolerance(s: &str) -> Option<(&str, &str)> {
    let signed_or_zero = |j: usize| signed_end(s, j).or_else(|| lit(s, j, "0"));
    find(s, |i| {
        let slashed = || -> Option<(&str, &str)> {
            let a = signed_or_zero(i)?;
            let b = skip_ws(s, one_of(s, skip_ws(s, a), &['/', '^'])?);
            Some((&s[i..a], &s[b..signed_or_zero(b)?]))
        };
        let spaced = || -> Option<(&str, &str)> {
            let a = signed_end(s, i)?;
            let b = skip_ws(s, a);
            (b > a).then_some(())?;
            Some((&s[i..a], &s[b..signed_end(s, b)?]))
        };
        slashed().or_else(spaced)
    })
}

/// One chamfer callout: the match span and the size from whichever alternative matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ChamferToken<'a> {
    pub start: usize,
    pub end: usize,
    /// `C<size>` form.
    pub c_size: Option<&'a str>,
    /// `<size> x 45°` form.
    pub x45_size: Option<&'a str>,
}

/// `(?i)(?:C(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*[x×]\s*45\s*[°度]?)`, every match.
pub(super) fn chamfer_callouts(s: &str) -> Vec<ChamferToken<'_>> {
    find_iter(s, |i| {
        let c_form = || -> Option<(ChamferToken<'_>, usize)> {
            let size = lit_ci(s, i, "C")?;
            let end = decimal_end(s, size)?;
            Some((ChamferToken { start: i, end, c_size: Some(&s[size..end]), x45_size: None }, end))
        };
        let x45_form = || -> Option<(ChamferToken<'_>, usize)> {
            let size_end = decimal_end(s, i)?;
            let end = x45_end(s, size_end, true)?;
            Some((ChamferToken { start: i, end, c_size: None, x45_size: Some(&s[i..size_end]) }, end))
        };
        c_form().or_else(x45_form)
    })
}

/// `(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?` at `i` (case-sensitive).
fn standalone_chamfer_end(s: &str, i: usize) -> Option<usize> {
    let c = digits_end(s, i)
        .and_then(|d| one_of(s, skip_ws(s, d), &['x', '×']))
        .map_or(i, |t| skip_ws(s, t));
    let size_end = decimal_end(s, lit(s, c, "C")?)?;
    Some(x45_end(s, size_end, false).unwrap_or(size_end))
}

/// `^\s*(?:CHAMFER)(?:\s*[/,]\s*(?:CHAMFER))*\s*$`
pub(super) fn is_standalone_chamfer(s: &str) -> bool {
    let Some(mut end) = standalone_chamfer_end(s, skip_ws(s, 0)) else {
        return false;
    };
    while let Some(next) =
        one_of(s, skip_ws(s, end), &['/', ',']).and_then(|sep| standalone_chamfer_end(s, skip_ws(s, sep)))
    {
        end = next;
    }
    only_ws_after(s, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_tokens_capture_nominal_zone_and_mate() {
        let toks = fit_tokens("Ø25 H7/g6, 10js6 and %%c8 JS7");
        let got: Vec<_> = toks.iter().map(|t| (t.nominal, t.zone, t.mate)).collect();
        assert_eq!(
            got,
            vec![
                ("25", ("H", "7"), Some(("g", "6"))),
                ("10", ("js", "6"), None),
                ("8", ("JS", "7"), None),
            ]
        );
        assert_eq!(&"Ø25 H7/g6"[toks[0].start..toks[0].end], "Ø25 H7/g6");
        assert!(fit_tokens("25I7 25o6").is_empty(), "I and O are not fundamental deviations");
        assert_eq!(fit_tokens("JSx7").len(), 0);
    }

    #[test]
    fn general_tolerance_classes() {
        assert_eq!(gbt_1804_class("未注公差按 GB/T 1804-m"), Some("m"));
        assert_eq!(gbt_1804_class("GB/T1804-2000-f"), Some("f"));
        assert_eq!(gbt_1804_class("gb 1804 c."), Some("c"));
        assert_eq!(gbt_1804_class("GB/T 1804-mm"), None);
        assert_eq!(iso_2768_classes("ISO 2768-mK"), Some(("m", Some("K"))));
        assert_eq!(iso_2768_classes("ISO 2768-1 c"), Some(("c", None)));
        // The Kelvin sign folds to `K` under `(?i)`; `ſ` counts as a letter after the class.
        assert_eq!(iso_2768_classes("ISO 2768-m\u{212A}"), Some(("m", Some("\u{212A}"))));
        assert_eq!(iso_2768_classes("ISO 2768-m\u{17F}"), None);
    }

    #[test]
    fn chamfer_forms() {
        assert_eq!(chamfer_override_size("2xC1.5x45°"), Some("1.5"));
        assert_eq!(chamfer_override_size("c2 X 45 度"), Some("2"));
        assert_eq!(chamfer_override_size("C2 x 4"), None);
        let toks = chamfer_callouts("C1 and 1.5x45 °");
        assert_eq!(toks.len(), 2);
        assert_eq!(toks[0].c_size, Some("1"));
        assert_eq!(toks[1].x45_size, Some("1.5"));
        assert_eq!(toks[1].end, "C1 and 1.5x45 °".len(), "whitespace before the degree sign is part of the match");
        assert!(is_standalone_chamfer("C1/2xC0.5x45°, C2"));
        assert!(!is_standalone_chamfer("c1"), "the standalone form is case-sensitive");
        assert!(!is_standalone_chamfer("C1/"));
    }

    #[test]
    fn thread_forms() {
        assert!(is_thread_designation("4-M8x1.25-6g"));
        assert!(is_thread_designation("Tr20x4"));
        assert!(is_thread_designation("g 1/2"));
        assert!(is_thread_designation("NPT 3/4 "));
        assert!(!is_thread_designation("m8"));
        assert!(!is_thread_designation("M8 deep"));
        let s = "H7/m6 M10x1-6H Tr12x3 G1/4";
        let got: Vec<&str> = thread_callouts(s).into_iter().map(|(a, b)| &s[a..b]).collect();
        assert_eq!(got, vec!["M10x1-6H", "Tr12x3", "G1/4"]);
    }

    #[test]
    fn roughness_forms() {
        assert_eq!(roughness_label("Ra 1.6"), Some((Some("Ra"), "1.6")));
        assert_eq!(roughness_label("rz=,8"), Some((Some("rz"), ",8")));
        assert_eq!(roughness_label("3.2"), Some((None, "3.2")));
        assert_eq!(roughness_label("R 3.2"), None);
        let got = roughness_callouts("Ra0.8 / RZ: 6,3");
        assert_eq!(got.iter().map(|g| (g.1, g.2)).collect::<Vec<_>>(), vec![("Ra", "0.8"), ("RZ", "6,3")]);
    }

    #[test]
    fn explicit_tolerances() {
        assert_eq!(symmetric_tolerance("50±0.05"), Some("0.05"));
        assert_eq!(symmetric_tolerance("1.250 +/-.005"), Some(".005"));
        assert_eq!(symmetric_tolerance("%%P 0.1"), Some("0.1"));
        assert_eq!(asymmetric_tolerance("20 +0.02/-0.01"), Some(("+0.02", "-0.01")));
        assert_eq!(asymmetric_tolerance("20 +0.02 -0.01"), Some(("+0.02", "-0.01")));
        assert_eq!(asymmetric_tolerance("20 0^- 0.1"), Some(("0", "- 0.1")));
        assert_eq!(asymmetric_tolerance("20 +0.02-0.01"), None);
    }

    /// Every lexer against the regex it replaced, over a deterministic corpus built from
    /// the fragments that steer each pattern (diameter signs, `ſ`, Kelvin, full-width digits).
    #[test]
    fn lexers_match_the_regexes_they_replace() {
        use regex::{Captures, Regex};
        fn g<'h>(c: &Captures<'h>, i: usize) -> Option<&'h str> {
            c.get(i).map(|m| m.as_str())
        }
        let re = |p: &str| Regex::new(p).expect("valid regex");
        let re_fit = re(r"(?x)
            (?:(?:[ØΦøφ∅⌀\u{FF26}]|%%[cC])\s*)?
            ((?:\d+(?:[.,]\d+)?|[.,]\d+))
            \s*
            (JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2})
            (?:\s*/\s*(JS|js|[A-HJ-NP-U]|[a-hj-np-u])(\d{1,2}))?
            ");
        let re_gbt = re(r"(?i)GB\s*/?\s*T?\s*1804(?:\s*[-—]\s*2000)?\s*[-—\s]\s*([fmcv])(?:[^A-Za-z]|$)");
        let re_iso = re(r"(?i)ISO\s*2768(?:\s*-\s*[12])?\s*[-—\s]\s*([fmcv])([HKL])?(?:[^A-Za-z]|$)");
        let re_cho = re(r"(?i)^\s*(?:\d+\s*[-x×]\s*)?C(\d+(?:\.\d+)?)(?:\s*[x×]\s*45\s*[°度]?)?\s*$");
        let re_tho = re(r"^\s*(?:\d+\s*[-xX×]\s*)?(?:M\d+(?:\.\d+)?(?:[xX×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?|(?i:Tr)\d+[xX×]\d+(?:\.\d+)?|(?i:G)\s*\d+/\d+|(?i:NPT)\s*\d+/\d+)\s*$");
        let re_lab = re(r"(?i)^\s*(Ra|Rz|Ry)?\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))\s*$");
        let re_sym = re(r"(?:±|\+/-|\+-|%%p|%%P)\s*((?:\d+(?:\.\d+)?|\.\d+))");
        let re_asym = re(r"([+-]\s*(?:\d+(?:\.\d+)?|\.\d+)|0)\s*[/\^]\s*([+-]\s*(?:\d+(?:\.\d+)?|\.\d+)|0)|([+-]\s*(?:\d+(?:\.\d+)?|\.\d+))\s+([+-]\s*(?:\d+(?:\.\d+)?|\.\d+))");
        let re_th = re(r"((?:M\d+(?:\.\d+)?(?:[xX×]\d+(?:\.\d+)?)?(?:-[4-8][A-Za-z])?)|(?:(?i:Tr)\d+[xX×]\d+(?:\.\d+)?)|(?:(?i:G)\s*\d+/\d+)|(?:(?i:NPT)\s*\d+/\d+))");
        let re_ch = re(r"(?i)(?:C(\d+(?:\.\d+)?)|(\d+(?:\.\d+)?)\s*[x×]\s*45\s*[°度]?)");
        let re_sch = re(r"^\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?(?:\s*[/,]\s*(?:\d+\s*[x×]\s*)?C\d+(?:\.\d+)?(?:\s*[x×]\s*45\s*[°度]?)?)*\s*$");
        let re_r = re(r"(?i)(Ra|Rz|Ry)\s*[=:]?\s*((?:\d+(?:[.,]\d+)?|[.,]\d+))");

        const FRAGS: &[&str] = &[
            "1", "2", "0", "4", "5", "6", "8", "１", "６", ".", ",", " ", "\t", "\n", "\u{3000}", "Ø",
            "⌀", "\u{FF26}", "%%c", "%%P", "±", "+/-", "+-", "+", "-", "/", "^", "H", "h", "JS",
            "js", "J", "S", "g", "G", "f", "m", "M", "c", "C", "K", "\u{212A}", "\u{17F}", "L",
            "I", "O", "x", "X", "×", "45", "°", "度", "GB", "/T", "T", "1804", "2000", "—", "ISO",
            "2768", "Tr", "NPT", "R", "Ra", "RZ", "ry", "=", ":", "_", "é", "中",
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
            let owned: String = (0..n).map(|_| FRAGS[next(FRAGS.len())]).collect();
            let s = owned.as_str();
            let t = s.trim();
            let fits: Vec<_> = re_fit
                .captures_iter(s)
                .map(|c| {
                    let m = c.get(0).expect("match");
                    let zone = (g(&c, 2).expect("zone"), g(&c, 3).expect("grade"));
                    (m.start(), m.end(), g(&c, 1).expect("nominal"), zone, g(&c, 4).zip(g(&c, 5)))
                })
                .collect();
            let got: Vec<_> =
                fit_tokens(s).into_iter().map(|f| (f.start, f.end, f.nominal, f.zone, f.mate)).collect();
            assert_eq!(fits, got, "fit_tokens {s:?}");
            assert_eq!(re_gbt.captures(s).and_then(|c| g(&c, 1)), gbt_1804_class(s), "gbt {s:?}");
            assert_eq!(
                re_iso.captures(s).map(|c| (g(&c, 1).expect("class"), g(&c, 2))),
                iso_2768_classes(s),
                "iso {s:?}"
            );
            assert_eq!(re_cho.captures(t).and_then(|c| g(&c, 1)), chamfer_override_size(t), "chamfer {t:?}");
            assert_eq!(re_tho.is_match(t), is_thread_designation(t), "thread {t:?}");
            assert_eq!(
                re_lab.captures(t).map(|c| (g(&c, 1), g(&c, 2).expect("value"))),
                roughness_label(t),
                "roughness label {t:?}"
            );
            assert_eq!(re_sym.captures(s).and_then(|c| g(&c, 1)), symmetric_tolerance(s), "sym {s:?}");
            let asym = re_asym.captures(s).map(|c| match (g(&c, 1), g(&c, 2)) {
                (Some(a), Some(b)) => (a, b),
                _ => (g(&c, 3).expect("upper"), g(&c, 4).expect("lower")),
            });
            assert_eq!(asym, asymmetric_tolerance(s), "asym {s:?}");
            let threads: Vec<_> = re_th
                .captures_iter(s)
                .filter_map(|c| c.get(1))
                .map(|m| (m.start(), m.end()))
                .collect();
            assert_eq!(threads, thread_callouts(s), "threads {s:?}");
            let chamfers: Vec<_> = re_ch
                .captures_iter(s)
                .map(|c| {
                    let m = c.get(0).expect("match");
                    (m.start(), m.end(), g(&c, 1), g(&c, 2))
                })
                .collect();
            let got: Vec<_> =
                chamfer_callouts(s).into_iter().map(|t| (t.start, t.end, t.c_size, t.x45_size)).collect();
            assert_eq!(chamfers, got, "chamfers {s:?}");
            assert_eq!(re_sch.is_match(t), is_standalone_chamfer(t), "standalone chamfer {t:?}");
            let rough: Vec<_> = re_r
                .captures_iter(s)
                .map(|c| {
                    let m = c.get(0).expect("match");
                    ((m.start(), m.end()), g(&c, 1).expect("param"), g(&c, 2).expect("value"))
                })
                .collect();
            assert_eq!(rough, roughness_callouts(s), "roughness {s:?}");
        }
    }
}
