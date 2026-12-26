//! krilla 0.8.2 can mark content but cannot define OCGs. Record the layer
//! for each marked run at emission time. Only process our own krilla output.
use crate::pdf_origin::Placements;
use acadrust::CadDocument;
use cad_kernel::origin::PaintOrigin;
use lopdf::{
    content::{Content, Operation},
    dictionary, text_string, Dictionary, Document, Object, ObjectId, Stream,
};
use std::collections::{HashMap, HashSet};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Run {
    pub layer: usize,
    pub origin: Option<PaintOrigin>,
}

impl Run {
    fn dimension(self) -> bool {
        self.origin.is_some_and(|o| o.kind == "DIMENSION")
    }
}

#[derive(Default)]
pub(super) struct Layers {
    enabled: bool,
    required: bool,
    names: Vec<String>,
    by_name: HashMap<String, usize>,
    pages: Vec<(Vec<Run>, Placements)>,
}

impl Layers {
    pub fn new(requested: bool) -> Self {
        let explicit = cad_runtime::runtime_config::RuntimeConfig::from_env().pdf_ocg;
        let required = requested || explicit.as_deref().is_some_and(|v| v == "1");
        let enabled = requested || !explicit.as_deref().is_some_and(|v| v == "0");
        Self {
            enabled,
            required,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn required(&self) -> bool {
        self.required
    }

    pub fn begin_page(&mut self, placements: Placements) {
        self.pages.push((Vec::new(), placements));
    }

    pub fn index(&mut self, name: &str) -> usize {
        let name = if name.trim().is_empty() { "0" } else { name };
        if let Some(&idx) = self.by_name.get(name) {
            return idx;
        }
        let idx = self.names.len();
        self.by_name.insert(name.into(), idx);
        self.names.push(name.into());
        idx
    }

    pub fn record(&mut self, idx: Run) {
        self.pages.last_mut().expect("PDF page started").0.push(idx);
    }

    pub fn adapt(&self, mut pdf: Document, cad: &CadDocument) -> Result<Vec<u8>> {
        let pages = pdf.get_pages();
        if pages.len() != self.pages.len() || self.names.is_empty() {
            return Err("No matching PDF layer runs".into());
        }
        if pdf.catalog()?.has(b"OCProperties") {
            return Err("Unexpected existing PDF layers".into());
        }
        let mut groups = Vec::new();
        let mut on = Vec::new();
        let mut off = Vec::new();
        let mut locked = Vec::new();
        for name in &self.names {
            let layer = cad.layers.get(name);
            let display_name = layer.map_or(name, |l| &l.name);
            let id = pdf.add_object(dictionary! {
                "Type" => "OCG", "Name" => text_string(display_name),
            });
            let group = Object::Reference(id);
            if layer.is_some_and(|l| l.is_locked()) {
                locked.push(group.clone());
            }
            if layer.is_some_and(|l| l.is_off() || l.is_frozen() || !l.is_visible()) {
                off.push(group.clone());
            } else {
                on.push(group.clone());
            }
            groups.push(group);
        }
        let config = dictionary! {
            "Name" => text_string("CAD Layers"),
            "BaseState" => "ON", "ON" => on, "OFF" => off,
            "Locked" => locked, "Order" => groups.clone(),
        };
        pdf.catalog_mut()?.set(
            "OCProperties",
            dictionary! {
                "OCGs" => groups.clone(), "D" => config,
            },
        );
        for (page, (runs, placements)) in pages.into_values().zip(&self.pages) {
            crate::cache_version::check_cancelled()?;
            if !runs.is_empty() {
                adapt_page(&mut pdf, page, runs, &groups, placements)?;
            }
        }
        // Contents and Resources can be shared. Drop old objects only when
        // all pages have been adapted and there are no remaining references,
        // then renumber objects contiguously so ISO 32000-1 §7.5.4 xref has
        // a single subsection starting at object 0 (#5.31).
        pdf.prune_objects();
        pdf.renumber_objects();
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes)?;
        Ok(bytes)
    }
}

fn adapt_page(pdf: &mut Document, page: ObjectId, runs: &[Run], groups: &[Object], placements: &Placements) -> Result<()> {
    let (direct, inherited) = pdf.get_page_resources(page)?;
    let mut resources = match (direct, inherited.first()) {
        (Some(dict), _) => dict.clone(),
        (_, Some(id)) => pdf.get_dictionary(*id)?.clone(),
        _ => return Err("Missing PDF page resources".into()),
    };
    let mut properties = if resources.has(b"Properties") {
        resources.get_deref(b"Properties", pdf)?.as_dict()?.clone()
    } else {
        Dictionary::new()
    };

    // PDF arrays of Contents form one sequence, even across a BMC/EMC pair.
    let mut data = Vec::new();
    for id in pdf.get_page_contents(page) {
        let stream = pdf.get_object(id)?.as_stream()?;
        let bytes = stream.get_plain_content()?;
        if data.is_empty() {
            data = bytes;
        } else {
            data.extend_from_slice(&bytes);
        }
    }
    data.try_reserve_exact(END_CHECK.len())?;
    let mut markers = HashMap::new();
    let mut capacity = data.len();
    let dimension_marker = Content {
        operations: [Operation::new("BMC", vec![Object::Name(crate::pdf_ingest::DIMENSION_TAG.to_vec())])],
    }
    .encode()?;
    // All V1 kind names are unescaped ASCII. Both hex fields have fixed
    // widths. Measure the invariant overhead once, without caching page-sized
    // copies of every BDC dictionary.
    let sample = PaintOrigin { kind: "LINE", instance: 1, part: 0 };
    let overhead = crate::pdf_origin::encode(sample)?.len() - sample.kind.len() + b"\n\nEMC".len();
    for &run in runs {
        let idx = run.layer;
        if let Some(origin) = run.origin {
            capacity = capacity.saturating_add(overhead).saturating_add(origin.kind.len());
        }
        if run.dimension() {
            capacity = capacity.saturating_add(dimension_marker.len()).saturating_add(b"\n\nEMC".len());
        }
        let entry = markers.entry(idx);
        let marker = match entry {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let mut key = format!("OC{idx}");
                while properties.has(key.as_bytes()) {
                    key.push('_');
                }
                let group = groups.get(idx).ok_or("Unknown PDF layer")?;
                properties.set(key.as_bytes(), group.clone());
                let operands = vec!["OC".into(), Object::Name(key.into_bytes())];
                e.insert(
                    Content {
                        operations: [Operation::new("BDC", operands)],
                    }
                    .encode()?,
                )
            }
        };
        capacity = capacity.saturating_add(marker.len()).saturating_add(1);
    }

    // Only the input and output bytes coexist. The output bound even allows
    // for retaining all the old markers. Hold the reservation through compression.
    let _budget = crate::memory_budget::reserve_typed(
        "PDF OCG content streams",
        data.capacity().saturating_add(capacity),
    )?;
    let mut output = Vec::new();
    output.try_reserve_exact(capacity)?;
    let empty = rewrite_markers(&mut data, runs, &markers, &dimension_marker, &mut output)?;
    drop(data);
    if !placements.is_empty() {
        crate::pdf_origin::write_placements(
            pdf.get_dictionary_mut(page)?, &output, placements,
            runs.iter().enumerate().filter(|(i, _)| !empty.contains(i))
                .filter_map(|(_, r)| r.origin.map(|o| o.instance)),
        );
    }
    let mut stream = Stream::new(Dictionary::new(), output);
    stream.compress()?;
    let contents = pdf.add_object(stream);
    resources.set("Properties", properties);
    let page = pdf.get_dictionary_mut(page)?;
    page.set("Resources", resources);
    page.set("Contents", contents);
    Ok(())
}

const END_CHECK: &[u8] = b"\nQ";

// Walk krilla's instructions one at a time. Hayro borrows unescaped operators
// from the input, so no other operands (including text and floats) need re-encoding.
fn rewrite_markers(
    data: &mut Vec<u8>,
    runs: &[Run],
    markers: &HashMap<usize, Vec<u8>>,
    dimension_marker: &[u8],
    out: &mut Vec<u8>,
) -> Result<HashSet<usize>> {
    use hayro_interpret::hayro_syntax::{content::UntypedIter, object::Object as Operand};

    // UntypedIter returns None on both EOF and parse failure. Require it to
    // reach a final, borrowed sentinel instruction, never copied to the page.
    let end = data.len();
    data.extend_from_slice(END_CHECK);
    let mut iter = UntypedIter::new(data);
    let mut indices = runs.iter().enumerate();
    // A projected or clipped stroke may leave a marker with no operators.
    // Keep its original BDC in the stream but do not promise a visible member.
    let mut empty = HashSet::new();
    let mut opened = None;
    let mut depth = 0usize;
    let mut wrappers = None;
    let mut cursor = 0;
    while let Some(op) = iter.next() {
        let previous = opened.take();
        let token: &[u8] = op.operator;
        match token {
            b"Q" if std::ptr::eq(token, &data[end + 1..]) => {
                if indices.next().is_some() || depth != 0 || op.operands().next().is_some() {
                    return Err("Missing or unbalanced PDF layer markers".into());
                }
                out.extend_from_slice(&data[cursor..end]);
                return Ok(empty);
            }
            b"BMC" => {
                depth += 1;
                let mut args = op.operands();
                let Some(Operand::Name(name)) = args.next() else {
                    return Err("Invalid PDF BMC operand".into());
                };
                if args.next().is_some() {
                    return Err("Unexpected PDF BMC operands".into());
                }
                if name.as_ref() != b"Artifact" {
                    continue;
                }
                let (slot, run) = indices.next().ok_or("Unexpected PDF layer marker")?;
                opened = Some(slot);
                let idx = &run.layer;
                let marker = markers.get(idx).ok_or("Missing PDF layer key")?;
                // Validate both spans against this buffer. Escaped names or a
                // future parser that copies these tokens must fail closed.
                let start = name
                    .as_ptr()
                    .addr()
                    .checked_sub(data.as_ptr().addr())
                    .and_then(|i| i.checked_sub(1))
                    .ok_or("Invalid PDF layer name offset")?;
                let next = token
                    .as_ptr_range()
                    .end
                    .addr()
                    .checked_sub(data.as_ptr().addr())
                    .ok_or("Invalid PDF layer operator offset")?;
                if start < cursor || next > end || data.get(start) != Some(&b'/') || start >= next {
                    return Err("Invalid PDF layer span".into());
                }
                out.extend_from_slice(&data[cursor..start]);
                // pdf-writer may concatenate Q/Artifact or EMC/Artifact.
                // Keep layer runs whitespace-delimited for stream consumers.
                if out.last().is_some_and(|b| !b.is_ascii_whitespace()) {
                    out.push(b'\n');
                }
                out.extend_from_slice(marker);
                if let Some(origin) = run.origin {
                    if wrappers.replace((depth, run.dimension())).is_some() {
                        return Err("Nested PDF origin runs".into());
                    }
                    if run.dimension() {
                        out.push(b'\n');
                        out.extend_from_slice(dimension_marker);
                    }
                    out.push(b'\n');
                    out.extend_from_slice(&crate::pdf_origin::encode(origin)?);
                    if crate::cad_trace::is_enabled() {
                        crate::cad_trace::emit_entity("pdf.mark", &format!("{:032x}", origin.instance),
                            serde_json::json!({"kind":origin.kind,"part":origin.part}));
                    }
                }
                cursor = next;
            }
            b"BDC" => depth += 1,
            b"EMC" => {
                if let Some(slot) = previous {
                    empty.insert(slot);
                }
                if let Some((_, dimension)) = wrappers.filter(|(level, _)| *level == depth) {
                    // Close the extra wrapper only at this run's own EMC,
                    // never at an inner text span or ReversedChars marker.
                    let next = token.as_ptr_range().end.addr().checked_sub(data.as_ptr().addr())
                        .filter(|n| *n >= cursor && *n <= end)
                        .ok_or("Invalid PDF origin end offset")?;
                    out.extend_from_slice(&data[cursor..next]);
                    out.extend_from_slice(b"\nEMC");
                    if dimension {
                        out.extend_from_slice(b"\nEMC");
                    }
                    cursor = next;
                    wrappers = None;
                }
                depth = depth.checked_sub(1).ok_or("Unmatched PDF EMC")?;
            }
            _ => {}
        }
    }
    Err("Incomplete PDF layer content stream".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewrite(input: &[u8], runs: &[usize]) -> Result<Vec<u8>> {
        let markers = HashMap::from([(0, b"/OC /OC0 BDC".to_vec())]);
        let mut out = Vec::new();
        let runs: Vec<_> = runs.iter().map(|&layer| Run { layer, origin: None }).collect();
        rewrite_markers(&mut input.to_vec(), &runs, &markers, b"/Dim BMC", &mut out)?;
        Ok(out)
    }

    #[test]
    fn dimension_wrapper_respects_inner_text_and_same_layer_siblings() -> Result<()> {
        let mut input = b"/Artifact BMC /Span BMC EMC EMC/Artifact BMC EMC".to_vec();
        let origin = PaintOrigin { kind: "DIMENSION", instance: 1, part: 0 };
        let runs = [Run { layer: 0, origin: Some(origin) }, Run { layer: 0, origin: None }];
        let markers = HashMap::from([(0, b"/OC /OC0 BDC".to_vec())]);
        let mut out = Vec::new();
        rewrite_markers(&mut input, &runs, &markers, b"/Dim BMC", &mut out)?;
        let mut expected = b"/OC /OC0 BDC\n/Dim BMC\n".to_vec();
        expected.extend(crate::pdf_origin::encode(origin)?);
        expected.extend(b" /Span BMC EMC EMC\nEMC\nEMC\n/OC /OC0 BDC EMC");
        assert_eq!(out, expected);
        Ok(())
    }

    #[test]
    fn empty_markers_do_not_hide_visible_siblings_or_nested_paint() -> Result<()> {
        let mut input = b"/Artifact BMC EMC /Artifact BMC /Span BMC (A) Tj EMC EMC /Artifact BMC EMC".to_vec();
        let origin = PaintOrigin { kind: "TEXT", instance: 1, part: 0 };
        let runs = [Run { layer: 0, origin: Some(origin) }; 3];
        let markers = HashMap::from([(0, b"/OC /OC0 BDC".to_vec())]);
        let mut out = Vec::new();
        let empty = rewrite_markers(&mut input, &runs, &markers, b"/Dim BMC", &mut out)?;
        assert_eq!(empty, HashSet::from([0, 2]));
        assert_eq!(String::from_utf8(out)?.matches("/MaiyulaoOriginV1").count(), 3);
        Ok(())
    }

    #[test]
    fn only_real_layer_instructions_change() -> Result<()> {
        let prefix = b"% /Artifact BMC\n(/Artifact BMC) Tj\n0.123456789 28.0 m\n";
        let suffix = b"\n/Span << /ActualText (EMC) >> BDC\n/ReversedChars BMC EMC EMC EMC";
        let input = [prefix.as_slice(), b"/Artifact\nBMC", suffix].concat();
        let expected = [prefix.as_slice(), b"/OC /OC0 BDC", suffix].concat();
        assert_eq!(rewrite(&input, &[0])?, expected);
        Ok(())
    }

    #[test]
    fn adjacent_layer_runs_keep_distinct_operators() -> Result<()> {
        assert_eq!(
            rewrite(b"q Q/Artifact BMC EMC/Artifact BMC EMC", &[0, 0])?,
            b"q Q\n/OC /OC0 BDC EMC\n/OC /OC0 BDC EMC"
        );
        Ok(())
    }

    #[test]
    fn rejects_mismatched_runs_nesting_and_early_parse_stop() {
        let ok = b"/Artifact BMC EMC";
        assert!(rewrite(ok, &[]).is_err());
        assert!(rewrite(ok, &[0, 0]).is_err());
        assert!(rewrite(b"/Artifact BMC", &[0]).is_err());
        assert!(rewrite(b"EMC", &[]).is_err());
        assert!(rewrite(b"/Artifact BMC EMC BI", &[0]).is_err());
    }
}
