//! Progressive API help catalog for `cad.help(topic?)`.
//!
//! `cad.help()` returns a compact (<= 2 KiB) four-module directory so agents pay minimal
//! discovery tokens upfront; `cad.help("<module>")` and `cad.help("<symbol>")` slice
//! declarations directly from `COMPILER_DTS` (`scripts/eval/agent_ab/compiler.d.ts`), keeping
//! a single source of truth with `cad.dts()`.

/// Maximum UTF-8 byte budget for the default `cad.help()` index response.
#[cfg(test)]
pub(super) const HELP_INDEX_MAX_BYTES: usize = 2048;

const HELP_INDEX: &str = "\
maiyulao-cad JS/TS API (`globalThis.cad`) — 4 core modules:

1. view  (read/inspect/render)
   open, inspect, query, render
   DrawingDoc: summary, hiddenLayers, entities, rawEntities, texts, dimensions, inserts, loops, pointInLoop, segments, duplicateSegments, segmentRelations, viewports, lineage, decompile, decompileIR, beginEdit, close
   Ex: const d = cad.open('plan.dxf'); return d.summary();

2. draw  (create/edit/annotate/geometry)
   create, edit, annotate, Drawing, EditTransaction, EditHistory, createHistory, openHistory, EntityRef, Path, Sketch, solveSketch, ConstructionIR, loadIR, snap, polarPoints, axisGrid, offsetPolygon, booleanPolygons, layoutLabels, place, match
   Ex: const w = new cad.Drawing({ units: 'mm' }); w.rect(0, 0, 100, 60); return w.save('out.dxf');

3. pdf   (PDF <-> DWG/DXF)
   importPdf (defaults: mode='recover', useSourceIdentity=true), render(src, 'out.pdf'), DrawingDoc.saveAs
   Ex: return cad.importPdf('sheet.pdf', 'out.dwg');

4. qa    (takeoff/audit/diff/export)
   measure, audit, diff, exportXlsx, assert, assertProtected, checkAll
   Ex: return { m: cad.measure('plan.dwg'), a: cad.audit('plan.dwg') };

Drill down:
- cad.help('view' | 'draw' | 'pdf' | 'qa')  -> module signatures from compiler.d.ts
- cad.help('<symbol>') or cad.help('Class.method') -> exact declaration + JSDoc
- cad.dts() -> full TypeScript declaration (~61 KB; fetch only when needed)";

const MODULE_GROUPS: &[(&str, &str, &[&str])] = &[
    (
        "view",
        "view — open, inspect, query, and render drawings (use cad.help('DrawingDoc') for handle methods)",
        &["open", "inspect", "query", "render", "DrawingDoc"],
    ),
    (
        "draw",
        "draw — create, edit, annotate, sketch solver, parametric IR, and geometry kernels",
        &[
            "create",
            "edit",
            "annotate",
            "Drawing",
            "EditTransaction",
            "EditHistory",
            "createHistory",
            "openHistory",
            "EntityRef",
            "Sketch",
            "solveSketch",
            "ConstructionIR",
            "loadIR",
            "Path",
            "snap",
            "polarPoints",
            "axisGrid",
            "offsetPolygon",
            "booleanPolygons",
            "layoutLabels",
            "place",
            "match",
        ],
    ),
    (
        "pdf",
        "pdf — vector PDF <-> DWG/DXF roundtrip (importPdf defaults to mode='recover', useSourceIdentity=true)",
        &["importPdf", "render", "DrawingDoc.saveAs"],
    ),
    (
        "qa",
        "qa — takeoff, engineering audit, revision diff, assertions, and Excel export",
        &[
            "measure",
            "audit",
            "diff",
            "exportXlsx",
            "assert",
            "assertProtected",
            "checkAll",
        ],
    ),
];

/// Render `cad.help(topic?)` from the authoritative `COMPILER_DTS` source text.
pub(super) fn render_help(topic: Option<&str>, dts: &str) -> String {
    let raw = topic.unwrap_or("").trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("index") || raw.eq_ignore_ascii_case("all") {
        return HELP_INDEX.to_owned();
    }

    if let Some((canonical, header, symbols)) = resolve_module(raw) {
        return render_module_help(canonical, header, symbols, dts);
    }

    if let Some((owner, member)) = raw.split_once('.') {
        if let Some(snippet) = extract_member_decl(dts, owner.trim(), member.trim()) {
            return snippet;
        }
    }

    if let Some(block) = extract_top_level_block(dts, raw) {
        return block;
    }

    format!(
        "Unknown help topic '{raw}'. Valid modules: view, draw, pdf, qa. \
         Try cad.help('importPdf'), cad.help('Drawing.circle'), or cad.dts() for the full declaration."
    )
}

fn resolve_module(raw: &str) -> Option<(&'static str, &'static str, &'static [&'static str])> {
    let key = raw.to_ascii_lowercase();
    let canonical = match key.as_str() {
        "view" | "look" | "read" | "inspect-view" => "view",
        "draw" | "write" | "cad" => "draw",
        "pdf" | "import-pdf" | "importpdf-module" => "pdf",
        "qa" | "takeoff" | "check" => "qa",
        _ => return None,
    };
    MODULE_GROUPS
        .iter()
        .copied()
        .find(|(name, _, _)| *name == canonical)
}

fn render_module_help(
    canonical: &str,
    header: &str,
    symbols: &[&str],
    dts: &str,
) -> String {
    let mut out = String::new();
    out.push_str(header);
    out.push('\n');
    for sym in symbols {
        out.push('\n');
        let line = if let Some((owner, member)) = sym.split_once('.') {
            extract_member_signature(dts, owner, member)
        } else {
            extract_top_level_summary(dts, sym)
        };
        match line {
            Some(sig) => out.push_str(&sig),
            None => out.push_str(&format!("- {sym}")),
        }
    }
    out.push_str(&format!(
        "\n\nMore: cad.help('<symbol>') for full JSDoc/body of any '{canonical}' symbol, or cad.dts()."
    ));
    out
}

fn decl_matches(line: &str, symbol: &str) -> bool {
    let Some(trimmed) = line.strip_prefix("  ") else {
        return false;
    };
    if trimmed.starts_with(' ') {
        return false;
    }
    for kw in ["function ", "class ", "interface ", "type ", "const "] {
        if let Some(rest) = trimmed.strip_prefix(kw) {
            let ident: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            return ident.eq_ignore_ascii_case(symbol);
        }
    }
    false
}

fn leading_doc_start(lines: &[&str], decl_idx: usize) -> usize {
    let mut start = decl_idx;
    while start > 0 {
        let prev = lines[start - 1].trim();
        if prev.starts_with("/**") || prev.starts_with('*') || prev.starts_with("*/") || prev.starts_with("//") {
            start -= 1;
        } else {
            break;
        }
    }
    start
}

fn first_doc_summary(lines: &[&str], decl_idx: usize) -> Option<String> {
    let start = leading_doc_start(lines, decl_idx);
    if start == decl_idx {
        return None;
    }
    for line in &lines[start..decl_idx] {
        let cleaned = line
            .trim()
            .trim_start_matches("/**")
            .trim_start_matches("//")
            .trim_start_matches('*')
            .trim_end_matches("*/")
            .trim();
        if !cleaned.is_empty() && !cleaned.starts_with('@') {
            return Some(cleaned.to_owned());
        }
    }
    None
}

fn find_top_level_decl(lines: &[&str], symbol: &str) -> Option<usize> {
    lines.iter().position(|line| decl_matches(line, symbol))
}

fn block_end(lines: &[&str], decl_idx: usize) -> usize {
    let first = lines[decl_idx];
    if !first.contains('{') {
        return decl_idx + 1;
    }
    let mut depth: i32 = 0;
    for (idx, line) in lines.iter().enumerate().skip(decl_idx) {
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        if depth <= 0 {
            return idx + 1;
        }
    }
    lines.len()
}

fn extract_top_level_summary(dts: &str, symbol: &str) -> Option<String> {
    let lines: Vec<&str> = dts.lines().collect();
    let idx = find_top_level_decl(&lines, symbol)?;
    let decl = lines[idx].trim();
    let sig = if decl.starts_with("class ") || decl.starts_with("interface ") {
        let head = decl.trim_end_matches('{').trim();
        format!("- {head} {{ ... }}  [cad.help('{symbol}')]")
    } else {
        format!("- {decl}")
    };
    match first_doc_summary(&lines, idx) {
        Some(doc) => Some(format!("{sig}\n    {doc}")),
        None => Some(sig),
    }
}

fn extract_top_level_block(dts: &str, symbol: &str) -> Option<String> {
    let lines: Vec<&str> = dts.lines().collect();
    let idx = find_top_level_decl(&lines, symbol)?;
    let start = leading_doc_start(&lines, idx);
    let end = block_end(&lines, idx);
    Some(lines[start..end].join("\n"))
}

fn find_member_indices(lines: &[&str], owner: &str, member: &str) -> Option<Vec<usize>> {
    let owner_idx = find_top_level_decl(lines, owner)?;
    let end = block_end(lines, owner_idx);
    let mut matches = Vec::new();
    for (idx, line) in lines.iter().enumerate().take(end).skip(owner_idx + 1) {
        let Some(trimmed) = line.strip_prefix("    ") else {
            continue;
        };
        if trimmed.starts_with(' ') || trimmed.starts_with('*') || trimmed.starts_with('/') {
            continue;
        }
        let rest = trimmed.strip_prefix("readonly ").unwrap_or(trimmed);
        let ident: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if ident.eq_ignore_ascii_case(member) {
            matches.push(idx);
        }
    }
    if matches.is_empty() {
        None
    } else {
        Some(matches)
    }
}

fn extract_member_signature(dts: &str, owner: &str, member: &str) -> Option<String> {
    let lines: Vec<&str> = dts.lines().collect();
    let indices = find_member_indices(&lines, owner, member)?;
    let first = indices[0];
    let sig = format!("- {owner}.{}", lines[first].trim());
    match first_doc_summary(&lines, first) {
        Some(doc) => Some(format!("{sig}\n    {doc}")),
        None => Some(sig),
    }
}

fn extract_member_decl(dts: &str, owner: &str, member: &str) -> Option<String> {
    let lines: Vec<&str> = dts.lines().collect();
    let indices = find_member_indices(&lines, owner, member)?;
    let mut chunks = Vec::new();
    for idx in indices {
        let start = leading_doc_start(&lines, idx);
        let end = block_end(&lines, idx);
        chunks.push(lines[start..end].join("\n"));
    }
    Some(format!("// {owner}.{member}\n{}", chunks.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler_host::COMPILER_DTS;

    #[test]
    fn default_help_is_under_2kb_and_lists_all_four_modules() {
        let index = render_help(None, COMPILER_DTS);
        assert!(
            index.len() <= HELP_INDEX_MAX_BYTES,
            "cad.help() exceeded 2 KiB: {} bytes",
            index.len()
        );
        assert_eq!(index, render_help(Some(""), COMPILER_DTS));
        for token in ["view", "draw", "pdf", "qa", "importPdf", "cad.dts()"] {
            assert!(index.contains(token), "missing '{token}' in help index:\n{index}");
        }
    }

    #[test]
    fn module_and_symbol_help_slice_compiler_dts() {
        let pdf = render_help(Some("pdf"), COMPILER_DTS);
        assert!(pdf.contains("function importPdf("), "{pdf}");
        assert!(pdf.contains("DrawingDoc.saveAs("), "{pdf}");
        assert!(pdf.len() < COMPILER_DTS.len() / 5, "pdf help unexpectedly large: {}", pdf.len());

        let sym = render_help(Some("importPdf"), COMPILER_DTS);
        assert!(sym.contains("function importPdf("), "{sym}");
        assert!(sym.contains("mode?: \"visual\" | \"recover\""), "{sym}");

        let cls = render_help(Some("Drawing"), COMPILER_DTS);
        assert!(cls.contains("class Drawing"), "{cls}");
        assert!(cls.contains("save("), "{cls}");

        let member = render_help(Some("Drawing.circle"), COMPILER_DTS);
        assert!(member.contains("circle("), "{member}");

        let unknown = render_help(Some("nonexistent_topic"), COMPILER_DTS);
        assert!(unknown.contains("view, draw, pdf, qa"), "{unknown}");
    }
}
