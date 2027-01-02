//! Pure, stateless AutoCAD MTEXT syntax pre-adaptation, control-code stripping,
//! stacked-fraction formatting, and script-normalized CAD text width estimation.
//!
//! Zero filesystem, SHX font-registry, or domain-PUA dependencies: callers that need
//! codepage-specific `%%nnn`, SHX glyph substitution, or domain PUA hooks layer them
//! via the callback in [`parse_mtext_spans_with_decoder`].

use acadrust::entities::mtext_format::{parse_mtext, MTextDocument, StackingType};
use acadrust::entities::MText;
use acadrust::io::dxf::code_page::{
    decode_legacy_escapes, decode_legacy_escapes_in, decode_mif_escapes, LegacyEncoding,
};

/// WCS direction of an MTEXT baseline, in radians.
///
/// A DWG MTEXT stores its baseline only as the X-axis vector (DXF group 11),
/// and the loader leaves `rotation` at 0. A DXF MTEXT may give either; the
/// reader already resolves group 50 to WCS. So the stored axis wins whenever it
/// has a usable XY component, and the angle is only the fallback. Every reader
/// of the MTEXT direction (render, query, UCS, diff, decompile, recovery) must
/// go through this one function so they all agree.
pub fn mtext_rotation(m: &MText) -> f64 {
    m.dwg_x_direction
        .filter(|dir| dir.x.is_finite() && dir.y.is_finite() && dir.x.abs() + dir.y.abs() > 1e-12)
        .map_or(m.rotation, |dir| dir.y.atan2(dir.x))
}

/// [`mtext_rotation`] in degrees, in the half-open range `[0, 360)`.
///
/// `rem_euclid` alone keeps the sign of `-0.0` and can round a tiny negative
/// angle (an axis just below +X) up to exactly `360.0`; both fold to `0.0`
/// here. Every exported MTEXT `rotation_deg` goes through this one function so
/// the block, decompile and query outputs share one range. A non-finite angle
/// stays non-finite so callers can still reject it.
pub fn mtext_rotation_deg(m: &MText) -> f64 {
    crate::transform::wrap_deg(mtext_rotation(m).to_degrees())
}

/// Map ASCII superscript-eligible characters (`0-9+-=()ni`) to Unicode superscripts.
pub fn map_unicode_superscript(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        let mapped = match ch {
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            '+' => '⁺',
            '-' => '⁻',
            '=' => '⁼',
            '(' => '⁽',
            ')' => '⁾',
            'n' => 'ⁿ',
            'i' => 'ⁱ',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

/// Map ASCII subscript-eligible characters (`0-9+-=()`) to Unicode subscripts.
pub fn map_unicode_subscript(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        let mapped = match ch {
            '0' => '₀',
            '1' => '₁',
            '2' => '₂',
            '3' => '₃',
            '4' => '₄',
            '5' => '₅',
            '6' => '₆',
            '7' => '₇',
            '8' => '₈',
            '9' => '₉',
            '+' => '₊',
            '-' => '₋',
            '=' => '₌',
            '(' => '₍',
            ')' => '₎',
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

/// Clamp a CAD text style / entity `width_factor` into a safe positive drafting range.
#[inline]
pub fn clamp_cad_width_factor(width_factor: f64) -> f64 {
    if width_factor.is_finite() && width_factor > 0.05 {
        width_factor.clamp(0.25, 2.5)
    } else {
        0.85
    }
}

/// Smallest MTEXT line spacing factor AutoCAD accepts (MTEXT DXF 44, MULTILEADER context DXF 45).
pub const MTEXT_LINE_SPACING_FACTOR_MIN: f64 = 0.25;
/// Largest MTEXT line spacing factor AutoCAD accepts (MTEXT DXF 44, MULTILEADER context DXF 45).
pub const MTEXT_LINE_SPACING_FACTOR_MAX: f64 = 4.0;

/// Whether `factor` is a line spacing factor the DXF reference accepts as stored: a finite
/// number in 0.25 to 4.00, both ends included (MTEXT DXF 44, MULTILEADER context DXF 45).
///
/// This is the one range every reader and writer of the factor checks against: the spec audit,
/// the `mtext` drawing writer, and the decompiler. It holds exactly the factors
/// [`clamp_mtext_line_spacing_factor`] lays out unchanged, so a factor the writers accept is
/// never drawn at another pitch.
#[inline]
pub fn is_valid_mtext_line_spacing_factor(factor: f64) -> bool {
    factor.is_finite() && (MTEXT_LINE_SPACING_FACTOR_MIN..=MTEXT_LINE_SPACING_FACTOR_MAX).contains(&factor)
}

/// The line spacing factor an MTEXT note is laid out at, from the one stored in the file.
///
/// The DXF reference allows 0.25 to 4.00 times the default pitch. A finite positive factor is
/// held to that range, so a damaged file cannot step lines by an overflowing distance; one
/// that is not a finite positive number lays out at the default 1, never as a refusal.
#[inline]
pub fn clamp_mtext_line_spacing_factor(factor: f64) -> f64 {
    if factor.is_finite() && factor > 0.0 {
        factor.clamp(MTEXT_LINE_SPACING_FACTOR_MIN, MTEXT_LINE_SPACING_FACTOR_MAX)
    } else {
        1.0
    }
}

/// Return whether `ch` breaks between individual characters rather than staying inside a word
/// token (CJK ideographs, Kana, Hangul, and fullwidth forms — matching AutoCAD Web).
#[inline]
pub fn is_cjk_break_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{115F}'
            | '\u{2E80}'..='\u{33FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE6F}'
            | '\u{FF01}'..='\u{FF60}'
            | '\u{FFE0}'..='\u{FFE6}'
            | '\u{20000}'..='\u{2FA1F}'
    )
}

/// Script- and glyph-class normalized em-advance for a single Unicode character.
///
/// Fullwidth CJK ideographs, Kana, Hangul, and fullwidth forms advance by `1.0` em
/// (`1.0 * height * width_factor`); halfwidth ASCII/Latin characters use proportional
/// SHX/TrueType class advances (`0.34 .. 0.82` em); control/zero-width codepoints advance `0.0`.
#[inline]
pub fn cad_char_em_advance(ch: char) -> f64 {
    if ch.is_control() || matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FEFF}') {
        return 0.0;
    }
    if is_cjk_break_char(ch) {
        return 1.0;
    }
    if matches!(ch, '\u{FF61}'..='\u{FFDC}') {
        return 0.55;
    }
    match ch {
        ' ' => 0.34,
        '\t' => 1.36,
        'i' | 'l' | 'I' | '1' | '!' | '|' | ':' | ';' | '.' | ',' | '\'' | '`' | '[' | ']'
        | '(' | ')' => 0.36,
        'W' | 'M' | '@' | '%' => 0.82,
        'm' | 'w' | '&' | 'G' | 'O' | 'Q' | 'D' | 'H' | 'N' | 'U' => 0.70,
        '0'..='9' | 'a'..='z' | 'A'..='Z' => 0.58,
        ch if ch.is_ascii() => 0.54,
        '\u{00B0}' | '\u{00B2}' | '\u{00B3}' | '\u{00B9}' | '\u{2070}' => 0.45,
        '\u{00D8}' | '\u{00F8}' | '\u{03A6}' | '\u{03C6}' | '\u{2205}' | '\u{2300}'
        | '\u{00B1}' | '\u{00D7}' => 0.75,
        _ => 0.65,
    }
}

/// Estimate multi-line CAD text width in drawing units, optionally using a pre-measured font
/// em-advance (`font_em_advance`) when glyph metrics are available.
pub fn estimate_cad_text_width_with_metrics(
    text: &str,
    height: f64,
    width_factor: f64,
    font_em_advance: Option<f64>,
) -> f64 {
    if text.is_empty() || !height.is_finite() || height == 0.0 {
        return 0.0;
    }
    let h = height.abs();
    let wf = clamp_cad_width_factor(width_factor);
    if let Some(em) = font_em_advance.filter(|v| v.is_finite() && *v >= 0.0) {
        return em * h * wf;
    }
    let mut max_line_units = 0.0f64;
    let mut cur = 0.0f64;
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            max_line_units = max_line_units.max(cur);
            cur = 0.0;
        } else {
            cur += cad_char_em_advance(ch);
        }
    }
    max_line_units.max(cur) * h * wf
}

/// Canonical 3-parameter CAD text width estimator.
#[inline]
pub fn estimate_cad_text_width(text: &str, height: f64, width_factor: f64) -> f64 {
    estimate_cad_text_width_with_metrics(text, height, width_factor, None)
}

/// Normalize lowercase `\m+N` / `\u+` escapes to uppercase so `acadrust::io::dxf::code_page::decode_legacy_escapes_in`
/// handles all `\M+1..5` (Shift-JIS, Big5, EUC-KR, Johab, GBK) and `\U+XXXX` (incl. UTF-16 surrogates).
///
/// For plain strings only (TEXT, ATTRIB values, table cells): they have no escaped backslash, so
/// every `\U+` starts an escape. MTEXT escapes a backslash as `\\`, after which `U+XXXX` is plain
/// text; MTEXT content goes through [`preprocess_mtext_syntax`], which reads its escapes token by
/// token, and never through this function.
pub fn decode_mif_and_unicode_escapes(s: &str, legacy_encoding: LegacyEncoding) -> String {
    let has_mif = s.contains("\\M+") || s.contains("\\m+");
    let has_uni = s.contains("\\U+") || s.contains("\\u+");
    if !has_mif && !has_uni {
        return s.to_string();
    }
    let normalized = if s.contains("\\m+") || s.contains("\\u+") {
        s.replace("\\m+", "\\M+").replace("\\u+", "\\U+")
    } else {
        s.to_string()
    };
    decode_legacy_escapes_in(&normalized, legacy_encoding)
}

/// Exactly four ASCII hexadecimal digits at the start of `chars`.
///
/// Stricter than `u16::from_str_radix`, which also takes a leading `+`: AutoCAD and `acadrust`'s
/// MTEXT parser read `\U+` with four hex digits and nothing else.
fn strict_hex4(chars: &[char]) -> Option<u16> {
    let digits = chars.get(..4)?;
    if !digits.iter().all(char::is_ascii_hexdigit) {
        return None;
    }
    u16::from_str_radix(&digits.iter().collect::<String>(), 16).ok()
}

/// Decode the MTEXT Unicode escape `\U+XXXX` (or lowercase `\u+XXXX`) that starts `chars` at its
/// backslash, returning the character and how many chars the escape takes.
///
/// A high surrogate followed by a low-surrogate escape combines into one scalar (14 chars). A lone
/// surrogate or a malformed escape is not an escape (`None`) and stays text, as `acadrust`'s parser
/// keeps it. The caller decides where an escape can start: after an escaped backslash `\\` it
/// cannot, because the `U+XXXX` that follows is plain text.
pub fn decode_mtext_unicode_escape_at(chars: &[char]) -> Option<(char, usize)> {
    let ['\\', 'U' | 'u', '+', rest @ ..] = chars else {
        return None;
    };
    let unit = strict_hex4(rest)?;
    let (token, used) = if (0xD800..0xDC00).contains(&unit) {
        let ['\\', 'U' | 'u', '+', low_rest @ ..] = &chars[7..] else {
            return None;
        };
        let low = strict_hex4(low_rest).filter(|low| (0xDC00..0xE000).contains(low))?;
        (format!("\\U+{unit:04X}\\U+{low:04X}"), 14)
    } else if (0xDC00..0xE000).contains(&unit) {
        return None;
    } else {
        (format!("\\U+{unit:04X}"), 7)
    };
    let decoded = decode_legacy_escapes(&token);
    let mut it = decoded.chars();
    let ch = it.next()?;
    (it.next().is_none() && decoded != token).then_some((ch, used))
}

/// Decode the MTEXT MIF escape `\M+nXXXX` (or lowercase `\m+nXXXX`) that starts `chars` at its
/// backslash: `n` from 1 to 5 selects the double-byte code page and the four hex digits are its two
/// bytes. Returns the decoded text and the 8 chars the escape takes, or `None` when the bytes do not
/// decode, in which case the escape stays text.
pub fn decode_mtext_mif_escape_at(chars: &[char]) -> Option<(String, usize)> {
    let ['\\', 'M' | 'm', '+', selector @ '1'..='5', rest @ ..] = chars else {
        return None;
    };
    strict_hex4(rest)?;
    let token: String = ['\\', 'M', '+', *selector].iter().chain(&rest[..4]).collect();
    let decoded = decode_mif_escapes(&token);
    (decoded != token).then_some((decoded, 8))
}

/// Append a character a `\U+` / `\M+` escape decoded to as MTEXT text: it is a literal, so a
/// backslash or a brace is written escaped and never starts a format code or a group, a percent
/// sign is held so it never pairs into a `%%` code, and a line feed is the paragraph break it
/// stands for.
fn push_decoded_mtext_char(out: &mut String, ch: char) {
    match ch {
        '\\' | '{' | '}' => {
            out.push('\\');
            out.push(ch);
        }
        '%' => out.push(HELD_PERCENT),
        '\n' => out.push_str("\\P"),
        '\r' => {}
        _ => out.push(ch),
    }
}

// Stand-ins, from the noncharacters Unicode keeps for internal use, for a literal that a parser
// downstream would otherwise read as syntax. The preprocessor writes them and the parse restores
// them, so none reaches a caller.

/// A caret that is text while `acadrust` parses (see [`parse_mtext_keeping_carets`]).
const HELD_CARET: char = '\u{FDD0}';
/// A percent sign a `\U+` / `\M+` escape decoded to. `%%d`, `%%c`, `%%p` and `%%nnn` are typed
/// codes; an escaped `%` is a literal and never pairs into one, as in TEXT, which decodes `%%`
/// before its escapes. Restored after the span decoder has run.
const HELD_PERCENT: char = '\u{FDD6}';
/// Stacked text `\S...;`: a literal `;` (which would end it) or `/`, `#`, `^`, `~` (which would
/// split it), written by an escape (`\;`, `\/`, `\#`, `\^`, `\~`, `\U+003B`, ...). `acadrust`
/// reads the stack up to the first `;` and splits at the first separator, escaped or not.
const HELD_STACK_LITERALS: [(char, char); 5] = [
    ('\u{FDD1}', ';'),
    ('\u{FDD2}', '/'),
    ('\u{FDD3}', '#'),
    ('\u{FDD4}', '^'),
    ('\u{FDD5}', '~'),
];

/// The stand-in for `ch` inside stacked text, when `ch` is a stack terminator or separator.
fn held_stack_literal(ch: char) -> Option<char> {
    HELD_STACK_LITERALS
        .iter()
        .find(|(_, literal)| *literal == ch)
        .map(|(held, _)| *held)
}

/// Whether `ch` is a stand-in [`parse_mtext_keeping_carets`] restores.
fn is_held_parse_literal(ch: char) -> bool {
    ch == HELD_CARET || HELD_STACK_LITERALS.iter().any(|(held, _)| *held == ch)
}

/// Restore the caret and stacked-text stand-ins in parsed text.
fn restore_held_parse_literals(text: &mut String) {
    if text.contains(is_held_parse_literal) {
        *text = text
            .chars()
            .map(|ch| match ch {
                HELD_CARET => '^',
                _ => HELD_STACK_LITERALS
                    .iter()
                    .find(|(held, _)| *held == ch)
                    .map_or(ch, |(_, literal)| *literal),
            })
            .collect();
    }
}

/// Restore the held percent sign in text the span decoder has already read.
fn restore_held_percent(text: String) -> String {
    if text.contains(HELD_PERCENT) {
        text.replace(HELD_PERCENT, "%")
    } else {
        text
    }
}

/// Copy the value of stacked text `\S...;` that starts at `chars[start]` (just after `\S`), with
/// its escapes resolved to literals: returns the value, the index after it, and whether a `;`
/// ended it (without one `acadrust` reads to the end of the string, and so does this).
///
/// `acadrust` takes the value verbatim up to the first `;` and splits it at the first `/`, `#`,
/// `^` or `~`. An escaped `\;` does not end the value and an escaped separator does not split it
/// (ezdxf reads stacked text this way); `\\`, `\{` and `\}` are the literal character. A `\U+`
/// / `\M+` escape decodes to a literal the same way. Any other backslash stays as it is.
fn copy_mtext_stack_value(chars: &[char], start: usize) -> (String, usize, bool) {
    let mut value = String::new();
    let push_literal = |value: &mut String, ch: char| match ch {
        '%' => value.push(HELD_PERCENT),
        '\r' | '\n' => value.push(' '),
        _ => value.push(held_stack_literal(ch).unwrap_or(ch)),
    };
    let mut j = start;
    while let Some(&c) = chars.get(j) {
        if c == ';' {
            return (value, j + 1, true);
        }
        if c == '\\' {
            match chars.get(j + 1) {
                Some(&nx @ (';' | '/' | '#' | '^' | '~' | '\\' | '{' | '}')) => {
                    push_literal(&mut value, nx);
                    j += 2;
                    continue;
                }
                Some('U' | 'u' | 'M' | 'm') if chars.get(j + 2) == Some(&'+') => {
                    if let Some((ch, used)) = decode_mtext_unicode_escape_at(&chars[j..]) {
                        push_literal(&mut value, ch);
                        j += used;
                        continue;
                    }
                    if let Some((text, used)) = decode_mtext_mif_escape_at(&chars[j..]) {
                        text.chars().for_each(|ch| push_literal(&mut value, ch));
                        j += used;
                        continue;
                    }
                }
                _ => {}
            }
        }
        value.push(c);
        j += 1;
    }
    (value, j, false)
}

/// Pure syntax-level single-pass MTEXT pre-adapter before `acadrust::entities::mtext_format::parse_mtext`:
/// 1. Normalizes binary-DWG soft `\r`/`\n` line-wraps while keeping explicit `\P`/`\N`.
/// 2. Converts `\X` (dimension line separator) to `\P`.
/// 3. Outside `\p...;` paragraph headers, converts body tab `\t` (not followed by `<num>;`)
///    into real `'\t'` so `acadrust` never swallows the remainder of the paragraph.
/// 4. Inserts empty `{}` after `\C<n>;` / `\c<n>;` when immediately followed by numeric text
///    (e.g. `\C1;2400` -> `\C1;{}2400`) so `acadrust`'s gradient-color scanner never eats body digits.
/// 5. Decodes `\U+XXXX` / `\u+XXXX` (with UTF-16 surrogate pairs) and `\M+nXXXX` / `\m+nXXXX` in
///    the same token scan, once, so an escaped backslash `\\` keeps the `U+XXXX` after it as text
///    (AutoCAD and ezdxf read `C:\\U+0041` as `C:\U+0041`). The decoded character is written as a
///    literal (`\U+005C` is a backslash, never the start of a code), so nothing after this stage may
///    decode escapes again: span text from the parser is final text.
/// 6. Copies stacked text `\S...;` with its escapes resolved, so a literal `;` (`\;`, `\U+003B`)
///    never ends the stack early and a literal `/`, `#`, `^`, `~` never splits it
///    (`\S1\U+003B2^3;` stacks `1;2` over `3`).
pub fn preprocess_mtext_syntax(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut pre = String::with_capacity(raw.len() + 16);
    let mut i = 0usize;
    while i < n {
        let c = chars[i];
        if c == '\r' {
            i += 1;
            continue;
        }
        if c == '\n' {
            // AutoCAD DXF `^J` decodes to raw LF (`\n`), which is a hard paragraph break (`\P`).
            pre.push_str("\\P");
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < n {
            let nx = chars[i + 1];
            match nx {
                '\\' | '{' | '}' => {
                    pre.push('\\');
                    pre.push(nx);
                    i += 2;
                    continue;
                }
                'X' => {
                    pre.push_str("\\P");
                    i += 2;
                    continue;
                }
                'S' | 's' => {
                    let (value, next, terminated) = copy_mtext_stack_value(&chars, i + 2);
                    pre.push('\\');
                    pre.push(nx);
                    pre.push_str(&value);
                    if terminated {
                        pre.push(';');
                    }
                    i = next;
                    continue;
                }
                'U' | 'u' | 'M' | 'm' if chars.get(i + 2) == Some(&'+') => {
                    if let Some((ch, used)) = decode_mtext_unicode_escape_at(&chars[i..]) {
                        push_decoded_mtext_char(&mut pre, ch);
                        i += used;
                        continue;
                    }
                    if let Some((text, used)) = decode_mtext_mif_escape_at(&chars[i..]) {
                        text.chars().for_each(|ch| push_decoded_mtext_char(&mut pre, ch));
                        i += used;
                        continue;
                    }
                }
                't' => {
                    // Body tab `\t` vs rare semicolon-terminated numeric tab-stop `\t4;`
                    let mut j = i + 2;
                    let mut has_digit = false;
                    while j < n && (chars[j].is_ascii_digit() || chars[j] == '.') {
                        if chars[j].is_ascii_digit() {
                            has_digit = true;
                        }
                        j += 1;
                    }
                    if has_digit && j < n && chars[j] == ';' {
                        for &ch in &chars[i..=j] {
                            pre.push(ch);
                        }
                        i = j + 1;
                    } else {
                        pre.push('\t');
                        i += 2;
                    }
                    continue;
                }
                'p' => {
                    // Paragraph formatting header `\p...;` — copy verbatim up to `;`
                    if let Some(rel_semi) = chars[i + 2..].iter().position(|&ch| ch == ';') {
                        let end = i + 2 + rel_semi;
                        for &ch in &chars[i..=end] {
                            pre.push(ch);
                        }
                        i = end + 1;
                        continue;
                    }
                }
                'C' | 'c' | 'H' | 'W' | 'Q' | 'T' | 'A' => {
                    if let Some(rel_semi) = chars[i + 2..].iter().position(|&ch| ch == ';') {
                        let end = i + 2 + rel_semi;
                        for &ch in &chars[i..=end] {
                            pre.push(ch);
                        }
                        i = end + 1;
                        // Guard against acadrust `parse_aci_color` / truecolor consuming trailing
                        // body digits (`\C1;2400`, `\c1;2400`, `\C1;100;200`) by terminating with `{}`.
                        if matches!(nx, 'C' | 'c')
                            && i < n
                            && (chars[i].is_ascii_digit()
                                || chars[i] == '+'
                                || chars[i] == '-'
                                || chars[i] == '.')
                        {
                            pre.push_str("{}");
                        }
                        continue;
                    }
                }
                _ => {}
            }
        }
        pre.push(c);
        i += 1;
    }
    pre
}

/// Deterministic single-pass MTEXT pre-adapter for a drawing whose code page is `legacy_encoding`.
///
/// Inside MTEXT, `\U+XXXX` and `\M+nXXXX` are format codes of the MTEXT language itself, which
/// `acadrust::entities::mtext_format::parse_mtext` decodes under every code page (the code page of a
/// MIF escape is its own selector digit). The drawing's transport escapes were already decoded when
/// the file was read, so the code page changes nothing here: this is [`preprocess_mtext_syntax`],
/// which decodes the escapes token by token and exactly once. Decoding the whole string first, as a
/// plain string, turned the `U+0041` after an escaped backslash into a format code `\A` that
/// swallowed the text after it (#1032).
///
/// `legacy_encoding` is no longer read. It stays in the signature only so existing callers
/// (`parse_mtext_spans_with_*`, `cad_scene_ir::decode_ctx`) keep compiling; new code should call
/// [`preprocess_mtext_syntax`].
pub fn preprocess_mtext_for_acadrust(raw: &str, legacy_encoding: LegacyEncoding) -> String {
    let _ = legacy_encoding;
    preprocess_mtext_syntax(raw)
}

/// Optional Unicode superscript/subscript mappers for stacked limit fractions (`\S...^...;`).
#[derive(Debug, Clone, Copy)]
pub struct MTextStackMappers {
    pub superscript: fn(&str) -> Option<String>,
    pub subscript: fn(&str) -> Option<String>,
}

impl Default for MTextStackMappers {
    fn default() -> Self {
        Self {
            superscript: map_unicode_superscript,
            subscript: map_unicode_subscript,
        }
    }
}

/// Format an AutoCAD MTEXT stacked fraction (`\Snum/den;`, `\Snum#den;`, `\Snum^den;`, `\Snum~den;`)
/// using custom superscript/subscript mappers.
pub fn format_stacking_text_with_mappers(
    stacking_type: StackingType,
    numerator: &str,
    denominator: &str,
    mappers: MTextStackMappers,
) -> String {
    let nt = numerator.trim();
    let dt = denominator.trim();
    match stacking_type {
        StackingType::Limit => {
            if dt.is_empty() {
                (mappers.superscript)(nt).unwrap_or_else(|| nt.to_string())
            } else if nt.is_empty() {
                (mappers.subscript)(dt).unwrap_or_else(|| dt.to_string())
            } else if let (Some(pos), Some(neg)) = (nt.strip_prefix('+'), dt.strip_prefix('-')) {
                if !pos.is_empty() && pos == neg {
                    format!("±{pos}")
                } else {
                    format!("{nt}/{dt}")
                }
            } else {
                format!("{nt}/{dt}")
            }
        }
        StackingType::Diagonal | StackingType::Horizontal => {
            if dt.is_empty() {
                nt.to_string()
            } else if nt.is_empty() {
                dt.to_string()
            } else {
                format!("{nt}/{dt}")
            }
        }
        StackingType::Decimal => {
            if dt.is_empty() {
                nt.to_string()
            } else if nt.is_empty() {
                format!(".{dt}")
            } else {
                format!("{nt}.{dt}")
            }
        }
    }
}

/// Format an AutoCAD MTEXT stacked fraction with the kernel's default Unicode script mappers.
pub fn format_stacking_text(
    stacking_type: StackingType,
    numerator: &str,
    denominator: &str,
) -> String {
    format_stacking_text_with_mappers(
        stacking_type,
        numerator,
        denominator,
        MTextStackMappers::default(),
    )
}

/// Parse MTEXT content and keep a stored `^I`, `^J` or `^M` as text.
///
/// Only a DXF file writes control characters with a caret, and its reader has decoded them.
/// `acadrust` would decode the pair once more. In stacked text, `\S...^...;`, the caret separates
/// the two parts, and a font name is not text.
///
/// It also restores the stacked-text stand-ins [`preprocess_mtext_syntax`] writes for an escaped
/// `;`, `/`, `#`, `^` or `~`, in span text and in both halves of a stack.
pub fn parse_mtext_keeping_carets(raw: &str) -> MTextDocument {
    let has_carets = ["^I", "^J", "^M"].iter().any(|pair| raw.contains(pair));
    let mut doc = if has_carets {
        parse_mtext(&hold_carets(raw), false)
    } else {
        parse_mtext(raw, false)
    };
    if has_carets || raw.contains(is_held_parse_literal) {
        for span in doc.paragraphs.iter_mut().flat_map(|p| &mut p.spans) {
            restore_held_parse_literals(&mut span.text);
            if let Some(stack) = &mut span.stacking {
                restore_held_parse_literals(&mut stack.numerator);
                restore_held_parse_literals(&mut stack.denominator);
            }
        }
    }
    doc
}

/// `raw` with each stored `^I`, `^J` or `^M` caret outside a code value held as [`HELD_CARET`].
fn hold_carets(raw: &str) -> String {
    let mut held = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut in_value = false;
    while let Some(c) = chars.next() {
        match c {
            '^' if !in_value && matches!(chars.peek(), Some('I' | 'J' | 'M')) => held.push(HELD_CARET),
            '\\' if !in_value => {
                held.push(c);
                let code = chars.next();
                held.extend(code);
                in_value = matches!(code, Some('S' | 's' | 'F' | 'f'));
            }
            _ => {
                in_value &= c != ';';
                held.push(c);
            }
        }
    }
    held
}

/// Parse AutoCAD MTEXT into structured paragraphs/spans, applying `decode_span(piece, effective_font)`
/// to each text span and stacking numerator/denominator.
///
/// The MTEXT escapes (`\\`, `\{`, `\}`, `\U+XXXX`, `\M+nXXXX`) are all resolved before
/// `decode_span` runs, so a piece is literal text: a backslash in it is a character the drawing
/// shows. `decode_span` may map fonts, `%%` codes or private glyphs, but must not decode `\U+` /
/// `\M+` again, or `C:\\U+0041` would read `C:A` (#1032). A percent sign an escape decoded to
/// reaches `decode_span` held, so `\U+0025\U+0025d` reads `%%d` rather than `°`.
pub fn parse_mtext_spans_with_mappers(
    raw: &str,
    default_font: &str,
    legacy_encoding: Option<LegacyEncoding>,
    mappers: MTextStackMappers,
    mut decode_span: impl FnMut(&str, &str) -> String,
) -> MTextDocument {
    let pre = match legacy_encoding {
        Some(enc) => preprocess_mtext_for_acadrust(raw, enc),
        None => preprocess_mtext_syntax(raw),
    };
    let mut doc = parse_mtext_keeping_carets(&pre);

    for para in &mut doc.paragraphs {
        let mut previous_digit = false;
        for span in &mut para.spans {
            let eff_font = span
                .properties
                .font
                .as_ref()
                .map(|f| f.name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(default_font);
            if let Some(ref st) = span.stacking {
                let nt_raw = restore_held_percent(decode_span(&st.numerator, eff_font));
                let dt_raw = restore_held_percent(decode_span(&st.denominator, eff_font));
                let cleaned =
                    format_stacking_text_with_mappers(st.stacking_type, &nt_raw, &dt_raw, mappers);
                span.text = if previous_digit
                    && cleaned.starts_with(|c: char| c.is_ascii_digit())
                {
                    format!(" {cleaned}")
                } else {
                    cleaned
                };
            } else {
                span.text = restore_held_percent(decode_span(&span.text, eff_font));
            }
            if let Some(ch) = span.text.chars().next_back() {
                previous_digit = ch.is_ascii_digit();
            }
        }
    }
    doc
}

/// Parse AutoCAD MTEXT into structured paragraphs/spans using default Unicode script mappers.
pub fn parse_mtext_spans_with_decoder(
    raw: &str,
    default_font: &str,
    legacy_encoding: Option<LegacyEncoding>,
    decode_span: impl FnMut(&str, &str) -> String,
) -> MTextDocument {
    parse_mtext_spans_with_mappers(
        raw,
        default_font,
        legacy_encoding,
        MTextStackMappers::default(),
        decode_span,
    )
}

fn normalize_mtext_line(sub: &str) -> String {
    let mut collapsed = String::with_capacity(sub.len());
    let mut prev_ws = true;
    for ch in sub.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                collapsed.push(' ');
                prev_ws = true;
            }
        } else {
            collapsed.push(ch);
            prev_ws = false;
        }
    }
    collapsed.trim().to_string()
}

/// Flatten a decoded [`MTextDocument`] into normalized plain text lines (collapsing interior
/// whitespace per line, stripping `\r`, and omitting blank lines).
pub fn plain_mtext(doc: &MTextDocument) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(doc.paragraphs.len());
    for para in &doc.paragraphs {
        let line_buf: String = para.spans.iter().map(|s| s.text.as_str()).collect();
        for sub in line_buf.replace('\r', "").split('\n') {
            let trimmed = normalize_mtext_line(sub);
            if !trimmed.is_empty() {
                lines.push(trimmed);
            }
        }
    }
    lines.join("\n")
}

/// Return `true` when raw MTEXT content contains formatting directives or unescaped braces.
/// Literal escapes (`\\`, `\{`, `\}`) and paragraph breaks (`\P`) are treated as plain content.
pub fn has_mtext_formatting(raw: &str) -> bool {
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('P' | '\\' | '{' | '}') => {}
                _ => return true,
            },
            '{' | '}' => return true,
            _ => {}
        }
    }
    false
}

/// Validate a caller-supplied raw MTEXT string: bounded UTF-16 length, no illegal control chars,
/// no dangling trailing escape, and balanced unescaped `{` / `}` braces.
pub fn validate_mtext_raw_value(raw: &str) -> Result<(), &'static str> {
    if raw.trim().is_empty()
        || raw.encode_utf16().count() > 16_384
        || raw.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("invalid raw multiline text");
    }
    let mut depth = 0usize;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if chars.next().is_none() {
                    return Err("dangling escape in raw_value");
                }
            }
            '{' => depth += 1,
            '}' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or("unbalanced closing brace in raw_value")?;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("unbalanced opening brace in raw_value");
    }
    Ok(())
}

/// Pure, stateless syntax-level MTEXT control-code stripper (zero filesystem, SHX, or PUA hooks).
///
/// Strips formatting directives (`\P`, `\N`, `\X`, `\L`/`\l`, `\O`/`\o`, `\K`/`\k`, `\f...|`,
/// `\F...;`, `\H...;`, `\W...;`, `\Q...;`, `\T...;`, `\A...;`, `\C...;`, `\c...;`, `\p...;`,
/// `\S...;`, `{}`) while preserving escaped literals (`\\`, `\{`, `\}`) and normalizing stacked
/// fractions and whitespace.
pub fn strip_mtext_codes(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let doc = parse_mtext_spans_with_decoder(raw, "", None, |piece, _| piece.to_string());
    plain_mtext(&doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mtext_line_spacing_factor_keeps_the_valid_range_and_holds_the_rest_to_it() {
        // Every factor AutoCAD accepts lays out as stored, both ends included.
        for f in [0.25, 0.5, 1.0, 1.5, 2.5, 4.0] {
            assert_eq!(clamp_mtext_line_spacing_factor(f), f, "{f}");
        }
        // A finite positive factor outside the range is held to its nearest end, so a
        // damaged file cannot step lines by an overflowing distance.
        for f in [f64::MIN_POSITIVE, 5e-324, 1e-9, 0.1, 0.249_999] {
            assert_eq!(clamp_mtext_line_spacing_factor(f), 0.25, "{f}");
        }
        for f in [4.000_001, 9.0, 1e6, 1e300, f64::MAX] {
            assert_eq!(clamp_mtext_line_spacing_factor(f), 4.0, "{f}");
        }
        // No finite positive number: the default, not a refusal.
        for f in [0.0, -0.0, -1.5, f64::MIN, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(clamp_mtext_line_spacing_factor(f), 1.0, "{f}");
        }
    }

    #[test]
    fn mtext_line_spacing_factor_validity_is_exactly_what_the_layout_keeps() {
        let valid = [0.25, 0.5, 1.0, 1.5, 2.5, 4.0];
        let invalid = [
            f64::MIN_POSITIVE, 1e-9, 0.1, 0.25_f64.next_down(), 4.0_f64.next_up(), 9.0, 1e300,
            f64::MAX, 0.0, -0.0, -0.25, -4.0, f64::MIN, f64::NAN, f64::INFINITY, f64::NEG_INFINITY,
        ];
        for f in valid {
            assert!(is_valid_mtext_line_spacing_factor(f), "{f} is in [0.25, 4]");
        }
        for f in invalid {
            assert!(!is_valid_mtext_line_spacing_factor(f), "{f} is outside [0.25, 4]");
        }
        // The writers' range and the layout's clamp are one rule: a factor is valid exactly
        // when the layout keeps it bit for bit.
        for f in valid.into_iter().chain(invalid) {
            let kept = clamp_mtext_line_spacing_factor(f).to_bits() == f.to_bits();
            assert_eq!(is_valid_mtext_line_spacing_factor(f), kept, "{f}");
        }
        assert!(is_valid_mtext_line_spacing_factor(MTEXT_LINE_SPACING_FACTOR_MIN));
        assert!(is_valid_mtext_line_spacing_factor(MTEXT_LINE_SPACING_FACTOR_MAX));
        assert!(!is_valid_mtext_line_spacing_factor(MTEXT_LINE_SPACING_FACTOR_MIN.next_down()));
        assert!(!is_valid_mtext_line_spacing_factor(MTEXT_LINE_SPACING_FACTOR_MAX.next_up()));
    }

    #[test]
    fn strip_mtext_codes_handles_paragraphs_styles_and_color_digit_guard() {
        assert_eq!(strip_mtext_codes(""), "");
        assert_eq!(strip_mtext_codes(r"Line1\PLine2"), "Line1\nLine2");
        assert_eq!(strip_mtext_codes(r"ABOVE\XBELOW"), "ABOVE\nBELOW");
        assert_eq!(
            strip_mtext_codes(r"{\Lunderlined\l} {\Ooverlined\o} {\Kstrike\k}"),
            "underlined overlined strike"
        );
        assert_eq!(
            strip_mtext_codes(r"{\fArial|b1|i0|c0|p34;Hello World}"),
            "Hello World"
        );
        assert_eq!(
            strip_mtext_codes(r"{\H0.7x;\W1.2;\T0.5;\Q15;\A1;\C1;2400}"),
            "2400"
        );
        assert_eq!(strip_mtext_codes(r"\c255;1234"), "1234");
        assert_eq!(strip_mtext_codes(r"\pxql,i-2,l2;ITEM 1\PITEM 2"), "ITEM 1\nITEM 2");
        assert_eq!(strip_mtext_codes(r"COL1\NCOL2 TAIL"), "COL1\nCOL2 TAIL");
    }

    #[test]
    fn strip_mtext_codes_handles_stacking_variants_and_digit_spacing() {
        assert_eq!(strip_mtext_codes(r"\S1/2;"), "1/2");
        assert_eq!(strip_mtext_codes(r"\S12#34;"), "12/34");
        assert_eq!(strip_mtext_codes(r"\S3^ ;"), "³");
        assert_eq!(strip_mtext_codes(r"\S ^2;"), "₂");
        assert_eq!(strip_mtext_codes(r"\S+0.05^-0.05;"), "±0.05");
        assert_eq!(strip_mtext_codes(r"\S+0.05^-0.02;"), "+0.05/-0.02");
        assert_eq!(strip_mtext_codes(r"10\S1/2;"), "10 1/2");
        assert_eq!(strip_mtext_codes(r"\S3~4;"), "3.4");
        assert_eq!(strip_mtext_codes(r"\S+0.05^;"), "+0.05");
    }

    #[test]
    fn strip_mtext_codes_keeps_carets_as_text() {
        for text in ["A^JB C^ID", "X^M", "^J", "^^J", "2^16 and 10^12", "A^", "a^j"] {
            assert_eq!(strip_mtext_codes(text), text);
        }
        assert_eq!(strip_mtext_codes(r"{\C1;A^}JB \\^J"), r"A^JB \^J");
        // The control characters themselves still count.
        assert_eq!(strip_mtext_codes("A\nB\tC"), "A\nB C");
        // A caret in stacked text separates its parts, whatever follows.
        assert_eq!(strip_mtext_codes(r"\SA^J;"), "A/J");
        assert_eq!(strip_mtext_codes(r"\S1^M2; ^J"), "1/M2 ^J");
        assert_eq!(strip_mtext_codes(r"\s1^2; \s3^J; ^J"), "1/2 3/J ^J");
        assert_eq!(strip_mtext_codes(r"{\fA^J|b1;^J}"), "^J");
        // `acadrust` finds a stack here, the characters say an escape. The caret must come back.
        assert!(strip_mtext_codes(r"50%%\\S1^J;").ends_with("1^J"));
        assert!(strip_mtext_codes(r"50%%\\S1^2;").ends_with("1/2"));
        // The text stays in one piece.
        assert_eq!(parse_mtext_keeping_carets("A^JB C^ID").paragraphs[0].spans.len(), 1);
    }

    #[test]
    fn strip_mtext_codes_handles_escapes_braces_and_soft_wraps() {
        assert_eq!(
            strip_mtext_codes(r"\{braces\} and \\slash\\"),
            "{braces} and \\slash\\"
        );
        assert_eq!(
            strip_mtext_codes(r"{{{nested {\H2x;deep} text}}}"),
            "nested deep text"
        );
        assert_eq!(strip_mtext_codes(r"unmatched {open and close}}"), "unmatched open and close");
        assert_eq!(strip_mtext_codes(r"A\tB\~C"), "A B C");
        assert_eq!(strip_mtext_codes("hello\r\nworld"), "hello\nworld");
        assert_eq!(strip_mtext_codes("hello\rworld"), "helloworld");
        assert_eq!(strip_mtext_codes("a\n\nb"), "a\nb");
        assert_eq!(strip_mtext_codes("a\n\nb"), strip_mtext_codes(r"a\P\Pb"));
        assert_eq!(
            strip_mtext_codes("\u{5206}\u{5757}\r\n\u{957F}\u{5EA6}"),
            "\u{5206}\u{5757}\n\u{957F}\u{5EA6}"
        );
        assert_eq!(strip_mtext_codes(r"\U+00B1 5\u+00b0"), "± 5°");
        assert_eq!(strip_mtext_codes(r"%%d %%p %%c"), "° ± Ø");
    }

    /// The plain text of `raw` under each code page a drawing can have, all of which must agree.
    fn plain_under_every_code_page(raw: &str) -> String {
        use acadrust::io::dxf::code_page::encoding_from_code_page;
        let stateless = strip_mtext_codes(raw);
        for page in ["ANSI_1252", "ANSI_936", "ANSI_932", "ANSI_950"] {
            let enc = encoding_from_code_page(page).expect("legacy code page");
            let doc = parse_mtext_spans_with_decoder(raw, "", Some(enc), |piece, _| piece.to_string());
            assert_eq!(plain_mtext(&doc), stateless, "{raw:?} under {page}");
        }
        stateless
    }

    /// #1032: `\\` is a literal backslash and the `U+XXXX` / `M+nXXXX` after it is text (AutoCAD,
    /// ezdxf `plain_mtext`); a real escape decodes exactly once, to a literal character.
    #[test]
    fn mtext_escaped_backslash_keeps_following_escape_as_text() {
        let cases: &[(&str, &str)] = &[
            // Negative cases: an escaped backslash ends the escape scan.
            (r"C:\\U+0041B", r"C:\U+0041B"),
            (r"50\\U+00B0 C", r"50\U+00B0 C"),
            (r"X\\u+0042Y", r"X\u+0042Y"),
            (r"{\\U+0043}Z", r"\U+0043Z"),
            (r"{{{\\U+0043}}}Z", r"\U+0043Z"),
            (r"{\C1;R\\M+5B0A1}", r"R\M+5B0A1"),
            (r"\\m+5b0a1", r"\m+5b0a1"),
            (r"\\\\U+0041", r"\\U+0041"),
            (r"\\", r"\"),
            // Positive cases: real escapes still decode, also right after an escaped backslash.
            (r"\U+00B0", "\u{00B0}"),
            (r"\u+00b0", "\u{00B0}"),
            (r"\\\U+00B0", "\\\u{00B0}"),
            (r"{\H2x;\U+00D8}20", "\u{00D8}20"),
            (r"x\U+D83D\U+DE00y", "x\u{1F600}y"),
            (r"x\u+d83d\u+de00y", "x\u{1F600}y"),
            (r"\M+5B0A1", "\u{554A}"),
            (r"\m+5b0a1", "\u{554A}"),
            // A decoded character is a literal: never a code, a group or an escape to decode again.
            (r"a\U+005CPb", r"a\Pb"),
            (r"\U+005CU+0041", r"\U+0041"),
            (r"\U+007B\C1;x\U+007D", "{x}"),
            (r"A\U+000AB", "A\nB"),
            // Malformed or lone-surrogate escapes stay text.
            (r"\U+00G1", r"\U+00G1"),
            (r"\U++0E7", r"\U++0E7"),
            (r"\U+D83Dz", r"\U+D83Dz"),
            (r"\U+DE00", r"\U+DE00"),
            (r"\U+00", r"\U+00"),
        ];
        for (raw, expected) in cases {
            assert_eq!(plain_under_every_code_page(raw), *expected, "{raw:?}");
        }
    }

    #[test]
    fn mtext_escape_scan_holds_at_scale_and_in_deep_nesting() {
        // Large: thousands of escaped backslashes keep every `U+0041` as text, none is lost.
        let count = 4096;
        let raw = r"\\U+0041".repeat(count);
        assert_eq!(plain_under_every_code_page(&raw), r"\U+0041".repeat(count));
        let decoded = r"\U+0041".repeat(count);
        assert_eq!(plain_under_every_code_page(&decoded), "A".repeat(count));
        // Deep nesting with the escape at the innermost group.
        let depth = 64;
        let nested = format!("{}\\\\U+0043{}Z", "{".repeat(depth), "}".repeat(depth));
        assert_eq!(plain_under_every_code_page(&nested), r"\U+0043Z");
        // Smallest inputs.
        assert_eq!(plain_under_every_code_page(r"\U+0041"), "A");
        assert_eq!(decode_mtext_unicode_escape_at(&[]), None);
        assert_eq!(decode_mtext_mif_escape_at(&['\\', 'M', '+', '5']), None);
        let pair: Vec<char> = r"\U+D83D\U+DE00".chars().collect();
        assert_eq!(decode_mtext_unicode_escape_at(&pair), Some(('\u{1F600}', 14)));
        assert_eq!(decode_mtext_unicode_escape_at(&pair[..7]), None);
    }

    /// A literal `;`, `/`, `#`, `^` or `~` in stacked text, typed as an escape, neither ends the
    /// stack nor splits it; an escaped `%` never pairs into a `%%` code.
    #[test]
    fn mtext_escaped_literals_keep_stacks_and_percent_codes_whole() {
        let cases: &[(&str, &str)] = &[
            // Decoded terminator and separators stay inside the half they were typed in.
            (r"\S1\U+003B2^3;", "1;2/3"),
            (r"\S1\U+002F2/3;", "1/2/3"),
            (r"\S1\U+00232#3;", "1#2/3"),
            (r"\S1\U+005E2/3;", "1^2/3"),
            (r"\s1\u+003b2^3;", "1;2/3"),
            // Escaped terminator and separators, as AutoCAD and ezdxf write them.
            (r"\S1\;2^3;", "1;2/3"),
            (r"\S1\/2/3;", "1/2/3"),
            (r"\S1\#2#3;", "1#2/3"),
            (r"\Sa\\b/c;", r"a\b/c"),
            // A stack without its `;` still reads to the end of the string.
            (r"\S1\U+003B2^3", "1;2/3"),
            // Plain stacks are unchanged.
            (r"\S1/4;", "1/4"),
            (r"\S+0.1^-0.1;", "±0.1"),
            (r"\S2^;", "²"),
            (r"x\S1#2;y", "x1/2y"),
            // Outside a stack the decoded literals are ordinary text.
            (r"a\U+003Bb\U+005EJc", "a;b^Jc"),
            // An escaped percent sign is a literal; a typed `%%d` is still the degree sign.
            (r"\U+0025\U+0025d", "%%d"),
            (r"\U+0025%d", "%%d"),
            (r"\S\U+0025\U+0025d/2;", "%%d/2"),
            (r"%%d", "\u{00B0}"),
            (r"50%", "50%"),
        ];
        for (raw, expected) in cases {
            assert_eq!(plain_under_every_code_page(raw), *expected, "{raw:?}");
        }
        // No stand-in ever reaches a caller.
        for (raw, _) in cases {
            let doc = parse_mtext_spans_with_decoder(raw, "", None, |piece, _| piece.to_string());
            for span in doc.paragraphs.iter().flat_map(|p| &p.spans) {
                assert!(
                    !span.text.contains(|c| is_held_parse_literal(c) || c == HELD_PERCENT),
                    "{raw:?}: {:?}",
                    span.text
                );
            }
        }
    }

    #[test]
    fn plain_string_decoder_keeps_text_semantics() {
        // TEXT has no escaped backslash: every `\U+` there is an escape.
        let enc = acadrust::io::dxf::code_page::encoding_from_code_page("ANSI_1252").unwrap();
        assert_eq!(decode_mif_and_unicode_escapes(r"C:\\U+0041B", enc), r"C:\AB");
        assert_eq!(decode_mif_and_unicode_escapes(r"5\u+00b0", enc), "5\u{00B0}");
    }

    #[test]
    fn has_mtext_formatting_and_validate_raw_value_handle_escapes_and_braces() {
        assert!(!has_mtext_formatting("Plain text"));
        assert!(!has_mtext_formatting(r"Line 1\PLine 2 \{literal\} \\slash\\"));
        assert!(has_mtext_formatting(r"{\C1;Red} and {\fArial|b1;Bold}"));
        assert!(has_mtext_formatting(r"\C1;Red"));
        assert!(has_mtext_formatting(r"50\S+0.02^-0.01;"));
        assert!(has_mtext_formatting(r"unmatched {brace"));
        assert!(has_mtext_formatting(r"trailing\"));

        assert!(validate_mtext_raw_value(r"{\C1;Red} and {\fArial|b1;Bold}").is_ok());
        assert!(validate_mtext_raw_value(r"\{ok\} \\ \P").is_ok());
        assert!(validate_mtext_raw_value(r"{\C1;Red").is_err());
        assert!(validate_mtext_raw_value(r"Red}").is_err());
        assert!(validate_mtext_raw_value(r"oops\").is_err());
        assert!(validate_mtext_raw_value("   ").is_err());
        assert!(validate_mtext_raw_value("bad\x07bell").is_err());
    }

    #[test]
    fn estimate_cad_text_width_preserves_script_ratios() {
        let w_cjk = estimate_cad_text_width("\u{8BBE}\u{8BA1}\u{8BF4}\u{660E}", 10.0, 1.0);
        assert!((w_cjk - 40.0).abs() < 1e-9);
        let w_narrow = estimate_cad_text_width("1111", 10.0, 1.0);
        let w_std = estimate_cad_text_width("2345", 10.0, 1.0);
        let w_wide = estimate_cad_text_width("WWWW", 10.0, 1.0);
        assert!(w_narrow < w_std && w_std < w_wide && w_wide < w_cjk);
        let w_multi = estimate_cad_text_width("AB\n\u{56FE}\u{53F7}", 5.0, f64::NAN);
        assert!((w_multi - 2.0 * 5.0 * 0.85).abs() < 1e-9);
    }

    fn mtext_with(rotation_deg: f64, axis: Option<(f64, f64, f64)>) -> MText {
        let mut m = MText::new();
        m.rotation = rotation_deg.to_radians();
        m.dwg_x_direction = axis.map(|(x, y, z)| acadrust::Vector3::new(x, y, z));
        m
    }

    fn assert_deg(actual_rad: f64, expected_deg: f64) {
        let delta = (actual_rad.to_degrees() - expected_deg + 180.0).rem_euclid(360.0) - 180.0;
        assert!(delta.abs() < 1e-9, "got {} degrees, expected {expected_deg}", actual_rad.to_degrees());
    }

    #[test]
    fn mtext_rotation_prefers_the_stored_dwg_axis_over_the_zero_angle() {
        // A DWG loader leaves `rotation` at 0 and keeps the baseline in the axis.
        for deg in [30.0, 90.0, 135.0, 180.0, 270.0, 359.0] {
            let (s, c) = f64::to_radians(deg).sin_cos();
            assert_deg(mtext_rotation(&mtext_with(0.0, Some((c, s, 0.0)))), deg);
        }
        // The axis wins even when the angle disagrees, and its length does not matter.
        assert_deg(mtext_rotation(&mtext_with(10.0, Some((0.0, 1e6, 0.0)))), 90.0);
        assert_deg(mtext_rotation(&mtext_with(10.0, Some((1e-9, 0.0, 0.0)))), 0.0);
        // Only the XY projection decides the angle on a tilted axis.
        assert_deg(mtext_rotation(&mtext_with(0.0, Some((0.8, 0.0, -0.6)))), 0.0);
    }

    #[test]
    fn mtext_rotation_falls_back_to_the_angle_without_a_usable_axis() {
        // DXF MTEXT with only group 50.
        assert_deg(mtext_rotation(&mtext_with(170.0, None)), 170.0);
        assert_deg(mtext_rotation(&mtext_with(-30.0, None)), 330.0);
        // A zero, purely vertical or non-finite axis carries no baseline direction.
        for axis in [
            (0.0, 0.0, 0.0),
            (0.0, 0.0, 1.0),
            (f64::NAN, 1.0, 0.0),
            (1.0, f64::INFINITY, 0.0),
            (f64::NEG_INFINITY, 0.0, 0.0),
        ] {
            assert_deg(mtext_rotation(&mtext_with(45.0, Some(axis))), 45.0);
        }
    }

    fn assert_half_open_deg(m: &MText, expected: f64) {
        let got = mtext_rotation_deg(m);
        assert!((0.0..360.0).contains(&got) && got.is_sign_positive(), "{got} outside [0, 360)");
        assert!((got - expected).abs() < 1e-9, "got {got} degrees, expected {expected}");
    }

    #[test]
    fn mtext_rotation_deg_reports_the_axis_in_the_half_open_turn() {
        // atan2 reports a downward axis as -90; the exported angle is 270.
        assert_half_open_deg(&mtext_with(0.0, Some((0.0, -1.0, 0.0))), 270.0);
        assert_half_open_deg(&mtext_with(0.0, Some((-1.0, 0.0, 0.0))), 180.0);
        assert_half_open_deg(&mtext_with(0.0, Some((-1.0, -0.0, 0.0))), 180.0);
        let (s, c) = f64::to_radians(-30.0).sin_cos();
        assert_half_open_deg(&mtext_with(0.0, Some((c, s, 0.0))), 330.0);
        // Fallback angles outside one turn fold into it as well.
        assert_half_open_deg(&mtext_with(-30.0, None), 330.0);
        assert_half_open_deg(&mtext_with(720.0, None), 0.0);
        assert_half_open_deg(&mtext_with(-360.0, None), 0.0);
        assert_half_open_deg(&mtext_with(359.5, None), 359.5);
    }

    #[test]
    fn mtext_rotation_deg_never_reports_a_full_turn_or_negative_zero() {
        // A tiny negative angle rounds to exactly 360.0 under rem_euclid alone.
        assert_eq!((-1e-17_f64).to_degrees().rem_euclid(360.0), 360.0);
        for axis in [(1.0, -1e-17, 0.0), (1.0, -f64::MIN_POSITIVE, 0.0), (1.0, -0.0, 0.0)] {
            let got = mtext_rotation_deg(&mtext_with(0.0, Some(axis)));
            assert!(got == 0.0 && got.is_sign_positive(), "{axis:?} -> {got}");
        }
        let got = mtext_rotation_deg(&mtext_with(-0.0, None));
        assert!(got == 0.0 && got.is_sign_positive(), "{got}");
        // A non-finite fallback angle stays non-finite for callers to reject.
        assert!(mtext_rotation_deg(&mtext_with(f64::NAN, None)).is_nan());
        assert!(mtext_rotation_deg(&mtext_with(f64::INFINITY, None)).is_nan());
    }
}
