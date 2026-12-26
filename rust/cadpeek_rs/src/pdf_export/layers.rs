//! krilla 0.8.2 can mark content but cannot define OCGs. Record the layer
//! for each marked run at emission time. Only process our own krilla output.
use acadrust::CadDocument;
use lopdf::{
    content::Content, dictionary, text_string, Dictionary, Document, Object, ObjectId, Stream,
    Writer,
};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
pub(super) struct Layers {
    enabled: bool,
    required: bool,
    names: Vec<String>,
    by_name: HashMap<String, usize>,
    pages: Vec<Vec<usize>>,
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

    pub fn begin_page(&mut self) {
        self.pages.push(Vec::new());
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

    pub fn record(&mut self, idx: usize) {
        self.pages.last_mut().expect("PDF page started").push(idx);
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
        for (page, runs) in pages.into_values().zip(&self.pages) {
            crate::cache_version::check_cancelled()?;
            if !runs.is_empty() {
                adapt_page(&mut pdf, page, runs, &groups)?;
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

fn adapt_page(pdf: &mut Document, page: ObjectId, runs: &[usize], groups: &[Object]) -> Result<()> {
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
        data.extend(stream.get_plain_content()?);
    }
    // Stream operations one at a time via `lopdf::content::Content::decode_iter` instead of
    // collecting all operations into a giant `Vec<Operation>` AST (cuts mega-drawing peak RSS
    // from ~645 MiB to ~205 MiB while using `lopdf`'s exact content-stream grammar).
    let _stream_budget = crate::memory_budget::reserve(
        "PDF OCG layer stream",
        data.len().saturating_mul(3),
    )?;
    let mut encoded = Vec::with_capacity(data.len().saturating_add(1024));
    let mut first_op = true;
    let mut indices = runs.iter();
    let mut depth = 0usize;
    let mut keys = HashMap::new();
    for op_res in Content::decode_iter(&data) {
        let mut op = op_res?;
        match op.operator.as_str() {
            "BMC" if matches!(op.operands.as_slice(), [Object::Name(n)] if n == b"Artifact") => {
                let idx = *indices.next().ok_or("Unexpected PDF layer marker")?;
                let key = keys.entry(idx).or_insert_with(|| {
                    let mut key = format!("OC{idx}");
                    while properties.has(key.as_bytes()) {
                        key.push('_');
                    }
                    properties.set(key.as_bytes(), groups[idx].clone());
                    Object::Name(key.into_bytes())
                });
                op.operator = "BDC".into();
                op.operands = vec!["OC".into(), key.clone()];
                depth += 1;
            }
            "BMC" | "BDC" => depth += 1,
            "EMC" => depth = depth.checked_sub(1).ok_or("Unmatched PDF EMC")?,
            _ => {}
        }
        if first_op {
            first_op = false;
        } else {
            encoded.push(b'\n');
        }
        if matches!((op.operator.as_str(), op.operands.as_slice()), ("BI", [Object::Stream(_)])) {
            let inline_bytes = Content {
                operations: std::slice::from_ref(&op),
            }
            .encode()?;
            encoded.extend_from_slice(&inline_bytes);
        } else {
            for operand in &op.operands {
                Writer::write_object(&mut encoded, operand)?;
                encoded.push(b' ');
            }
            encoded.extend_from_slice(op.operator.as_bytes());
        }
    }
    drop(data);
    if indices.next().is_some() || depth != 0 {
        return Err("Missing or unbalanced PDF layer markers".into());
    }
    let mut stream = Stream::new(Dictionary::new(), encoded);
    stream.compress()?;
    let contents = pdf.add_object(stream);
    resources.set("Properties", properties);
    let page = pdf.get_dictionary_mut(page)?;
    page.set("Resources", resources);
    page.set("Contents", contents);
    Ok(())
}
