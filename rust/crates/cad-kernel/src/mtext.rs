//! Pure, stateless AutoCAD MTEXT syntax pre-adaptation, control-code stripping,
//! stacked-fraction formatting, and script-normalized CAD text width estimation.
//!
//! Zero filesystem, SHX font-registry, or domain-PUA dependencies: callers that need
//! codepage-specific `%%nnn`, SHX glyph substitution, or domain PUA hooks layer them
//! via the callback in [`parse_mtext_spans_with_decoder`].

use acadrust::entities::mtext_format::{parse_mtext, MTextDocument, StackingType};
use acadrust::io::dxf::code_page::{decode_legacy_escapes_in, LegacyEncoding};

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

/// Pure syntax-level single-pass MTEXT pre-adapter before `acadrust::entities::mtext_format::parse_mtext`:
/// 1. Normalizes binary-DWG soft `\r`/`\n` line-wraps while keeping explicit `\P`/`\N`.
/// 2. Converts `\X` (dimension line separator) to `\P`.
/// 3. Outside `\p...;` paragraph headers, converts body tab `\t` (not followed by `<num>;`)
///    into real `'\t'` so `acadrust` never swallows the remainder of the paragraph.
/// 4. Inserts empty `{}` after `\C<n>;` / `\c<n>;` when immediately followed by numeric text
///    (e.g. `\C1;2400` -> `\C1;{}2400`) so `acadrust`'s gradient-color scanner never eats body digits.
/// 5. Normalizes lowercase `\u+` to `\U+` so stateless callers decode `\u+XXXX` consistently.
pub fn preprocess_mtext_syntax(raw: &str) -> String {
    let normalized_cow = if raw.contains("\\u+") {
        std::borrow::Cow::Owned(raw.replace("\\u+", "\\U+"))
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let chars: Vec<char> = normalized_cow.chars().collect();
    let n = chars.len();
    let mut pre = String::with_capacity(normalized_cow.len() + 16);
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

/// Deterministic single-pass MTEXT pre-adapter with codepage-aware `\M+1..5` & `\U+XXXX` decoding.
pub fn preprocess_mtext_for_acadrust(raw: &str, legacy_encoding: LegacyEncoding) -> String {
    let raw_decoded = decode_mif_and_unicode_escapes(raw, legacy_encoding);
    preprocess_mtext_syntax(&raw_decoded)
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

/// Stands for a caret that is text while `acadrust` parses. Unicode keeps it for internal use.
const HELD_CARET: char = '\u{FDD0}';

/// Parse MTEXT content and keep a stored `^I`, `^J` or `^M` as text.
///
/// Only a DXF file writes control characters with a caret, and its reader has decoded them.
/// `acadrust` would decode the pair once more. In stacked text, `\S...^...;`, the caret separates
/// the two parts, and a font name is not text.
pub fn parse_mtext_keeping_carets(raw: &str) -> MTextDocument {
    if !["^I", "^J", "^M"].iter().any(|pair| raw.contains(pair)) {
        return parse_mtext(raw, false);
    }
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
    let restore = |text: &mut String| {
        if text.contains(HELD_CARET) {
            *text = text.replace(HELD_CARET, "^");
        }
    };
    let mut doc = parse_mtext(&held, false);
    for span in doc.paragraphs.iter_mut().flat_map(|p| &mut p.spans) {
        restore(&mut span.text);
        if let Some(stack) = &mut span.stacking {
            restore(&mut stack.numerator);
            restore(&mut stack.denominator);
        }
    }
    doc
}

/// Parse AutoCAD MTEXT into structured paragraphs/spans, applying `decode_span(piece, effective_font)`
/// to each text span and stacking numerator/denominator.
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
                let nt_raw = decode_span(&st.numerator, eff_font);
                let dt_raw = decode_span(&st.denominator, eff_font);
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
                span.text = decode_span(&span.text, eff_font).replace(['\u{00A0}', '\t'], " ");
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

/// Flatten a decoded [`MTextDocument`] preserving empty paragraphs/lines as `""` so
/// bounding-box and visual-center estimators account for blank lines faithfully.
/// Returns an empty `Vec` when every line is blank.
pub fn mtext_lines_preserving_blanks(doc: &MTextDocument) -> Vec<String> {
    let mut lines: Vec<String> = Vec::with_capacity(doc.paragraphs.len());
    let mut any_non_empty = false;
    for para in &doc.paragraphs {
        let line_buf: String = para.spans.iter().map(|s| s.text.as_str()).collect();
        for sub in line_buf.replace('\r', "").split('\n') {
            let trimmed = normalize_mtext_line(sub);
            if !trimmed.is_empty() {
                any_non_empty = true;
            }
            lines.push(trimmed);
        }
    }
    if any_non_empty {
        lines
    } else {
        Vec::new()
    }
}

/// Total local vertical span of `line_count` MTEXT lines using `acadrust::MTextLineSpacing`
/// (default pitch `5/3 * line_spacing_factor * height`), matching `layout_paragraph`'s `cur.bottom`.
pub fn mtext_total_height(
    height: f64,
    line_count: usize,
    style: acadrust::entities::LineSpacingStyle,
    factor: f64,
) -> f64 {
    use acadrust::entities::mtext_format::MTextLineSpacing;
    use acadrust::entities::LineSpacingStyle;
    let eff_factor = if factor.is_finite() && factor > 0.0 {
        factor
    } else {
        1.0
    };
    let spacing = match style {
        LineSpacingStyle::Exactly => MTextLineSpacing::Exact(eff_factor),
        LineSpacingStyle::AtLeast => MTextLineSpacing::AtLeast(eff_factor),
    };
    let extra = line_count.saturating_sub(1) as f64;
    spacing.baseline_offset(height) + extra * spacing.line_pitch(height, eff_factor)
}

/// Count visual lines after word-wrapping a single paragraph line to `max_width`.
/// Contiguous non-whitespace, non-CJK characters stay together when they fit on a fresh line;
/// CJK/fullwidth characters break per glyph; breaking spaces at wrap boundaries are dropped.
pub fn wrap_line_count(line: &str, max_width: f64, char_advance: impl Fn(char) -> f64) -> usize {
    if line.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
        return 1;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut lines = 1usize;
    let mut pen = 0.0_f64;
    let mut i = 0usize;
    let is_word = |c: char| !c.is_whitespace() && !is_cjk_break_char(c);
    while i < chars.len() {
        let ch = chars[i];
        if is_word(ch) {
            let start = i;
            let mut tok_w = 0.0_f64;
            while i < chars.len() && is_word(chars[i]) {
                tok_w += char_advance(chars[i]);
                i += 1;
            }
            if pen > 0.0 && pen + tok_w > max_width {
                lines += 1;
                pen = 0.0;
            }
            if tok_w <= max_width {
                pen += tok_w;
            } else {
                for &wc in &chars[start..i] {
                    let cw = char_advance(wc);
                    if pen > 0.0 && pen + cw > max_width {
                        lines += 1;
                        pen = 0.0;
                    }
                    pen += cw;
                }
            }
            continue;
        }
        let cw = char_advance(ch);
        if pen > 0.0 && pen + cw > max_width {
            lines += 1;
            pen = 0.0;
            if ch.is_whitespace() {
                i += 1;
                continue;
            }
        }
        pen += cw;
        i += 1;
    }
    lines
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

    #[test]
    fn mtext_total_height_and_blank_lines_match_layout_pitch() {
        use acadrust::entities::LineSpacingStyle;
        let doc = parse_mtext_spans_with_decoder(
            r"A\P\P\P\P\P\PB\P\P\P\P\P\PC",
            "",
            None,
            |p, _| p.to_string(),
        );
        let lines = mtext_lines_preserving_blanks(&doc);
        assert_eq!(lines.len(), 13);
        assert_eq!(lines[0], "A");
        assert_eq!(lines[6], "B");
        assert_eq!(lines[12], "C");
        assert!((mtext_total_height(10.0, 20, LineSpacingStyle::AtLeast, 1.0) - (10.0 + 19.0 * 50.0 / 3.0)).abs() < 1e-9);
        assert!((mtext_total_height(10.0, 13, LineSpacingStyle::AtLeast, 1.0) - 210.0).abs() < 1e-9);
        assert!((mtext_total_height(10.0, 4, LineSpacingStyle::AtLeast, 1.5) - (10.0 + 3.0 * 25.0)).abs() < 1e-9);
        assert!((mtext_total_height(10.0, 2, LineSpacingStyle::Exactly, 2.0) - (20.0 + 2.0 * 50.0 / 3.0)).abs() < 1e-9);
        let blank_only = parse_mtext_spans_with_decoder(r"\P \P", "", None, |p, _| p.to_string());
        assert!(mtext_lines_preserving_blanks(&blank_only).is_empty());
    }

    #[test]
    fn wrap_line_count_respects_words_and_cjk_breaks() {
        let count_ascii = wrap_line_count("one two three four", 9.0, |_| 1.0);
        assert_eq!(count_ascii, 3); // "one two" (7), "three" (5), "four" (4)
        let count_punct = wrap_line_count("in it, and", 7.0, |_| 1.0);
        assert_eq!(count_punct, 2); // "in it," (6), "and" (3)
        let count_cjk = wrap_line_count("\u{4E2D}\u{6587}\u{6D4B}\u{8BD5}\u{6587}\u{672C}", 2.5, |_| 1.0);
        assert_eq!(count_cjk, 3); // 2 CJK chars per line
        let count_long_word = wrap_line_count("abcdefgh", 3.0, |_| 1.0);
        assert_eq!(count_long_word, 3);
    }
}
