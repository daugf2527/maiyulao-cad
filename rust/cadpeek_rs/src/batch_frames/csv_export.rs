//! The catalog has one physical line per drawing. Stats retain embedded line
//! breaks. All three exports keep their established BOM, header and line ending.
use super::{extract_tb_csv_roles, CatalogEntry};
use crate::{BlockStatRow, LayerStatRow, StatsOutput};
use std::borrow::Cow;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use tempfile::{NamedTempFile, TempPath};

fn escape(field: &str) -> Cow<'_, str> {
    // Neutralize Excel/spreadsheet formula injection prefixes (`=`, `+`, `-`, `@`, `\t`, `\r`)
    // on exported CAD names/cells, and quote fields containing commas, quotes, `\n`, or bare `\r` (#5.23).
    let needs_formula_guard = field
        .as_bytes()
        .first()
        .is_some_and(|&b| matches!(b, b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r'));
    let needs_quote = field.contains([',', '"', '\n', '\r']);
    if !needs_formula_guard && !needs_quote {
        return Cow::Borrowed(field);
    }
    let mut owned = String::with_capacity(field.len() + 4);
    if needs_quote {
        owned.push('"');
    }
    if needs_formula_guard {
        owned.push('\'');
    }
    if needs_quote {
        for ch in field.chars() {
            if ch == '"' {
                owned.push_str("\"\"");
            } else {
                owned.push(ch);
            }
        }
        owned.push('"');
    } else {
        owned.push_str(field);
    }
    Cow::Owned(owned)
}

fn blocks(out: &mut impl Write, rows: &[BlockStatRow]) -> io::Result<()> {
    writeln!(out, "\u{feff}block,count,dynamic_count,layers")?;
    for b in rows {
        writeln!(
            out,
            "{},{},{},{}",
            escape(&b.block),
            b.count,
            b.dynamic_count,
            escape(&b.layers.join(";"))
        )?;
    }
    Ok(())
}

fn layers(out: &mut impl Write, rows: &[LayerStatRow]) -> io::Result<()> {
    writeln!(out, "\u{feff}layer,entity_count,total_length,closed_area")?;
    for l in rows {
        match l.closed_area {
            Some(area) => writeln!(
                out,
                "{},{},{:.3},{:.3}",
                escape(&l.layer),
                l.entity_count,
                l.total_length,
                area
            )?,
            None => writeln!(
                out,
                "{},{},{:.3},",
                escape(&l.layer),
                l.entity_count,
                l.total_length
            )?,
        }
    }
    Ok(())
}

fn write_file(
    path: &Path,
    emit: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
) -> Result<(), String> {
    crate::cache_version::check_cancelled()?;
    let write = || {
        let mut out = BufWriter::new(fs::File::create(path)?);
        emit(&mut out)?;
        out.flush()
    };
    write().map_err(|e| {
        format!(
            "Failed writing {}: {e}",
            path.file_name().unwrap_or_default().to_string_lossy()
        )
    })
}

fn stage_stats(
    dir: &Path,
    name: &str,
    emit: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>,
) -> Result<TempPath, String> {
    crate::cache_version::check_cancelled()?;
    let target = dir.join(name);
    if target.is_dir() {
        return Err(format!("Failed writing {name}: target is a directory"));
    }
    let tmp = NamedTempFile::new_in(dir).map_err(|e| format!("Failed staging {name}: {e}"))?;
    let (file, path) = tmp.into_parts();
    let mut out = BufWriter::new(file);
    emit(&mut out)
        .and_then(|_| out.flush())
        .map_err(|e| format!("Failed writing {name}: {e}"))?;
    drop(out);
    crate::cache_version::check_cancelled()?;
    Ok(path)
}

/// Export the block and layer tables returned by a single statistics pass.
pub fn write_stats_csv(dir: &Path, stats: &StatsOutput) -> Result<(), String> {
    crate::cache_version::check_cancelled()?;
    fs::create_dir_all(dir).map_err(|e| format!("Failed creating csv-dir: {e}"))?;
    let staged = [
        (
            "blocks.csv",
            stage_stats(dir, "blocks.csv", |out| blocks(out, &stats.by_block))?,
        ),
        (
            "layers.csv",
            stage_stats(dir, "layers.csv", |out| layers(out, &stats.by_layer))?,
        ),
    ];
    crate::cache_version::check_cancelled()?;
    // Each rename is atomic. The two names cannot be replaced as one transaction.
    for (name, tmp) in staged {
        crate::cache_version::persist_temp_path_with_umask(tmp, &dir.join(name))
            .map_err(|e| format!("Failed publishing {name}: {}", e.error))?;
    }
    Ok(())
}

pub(super) fn write_catalog_csv(path: &Path, entries: &[CatalogEntry]) -> Result<(), String> {
    write_file(path, |out| catalog(out, entries))
}

pub(super) fn catalog(out: &mut impl Write, entries: &[CatalogEntry]) -> io::Result<()> {
    write!(out, "\u{feff}index,filename,rel_path,drawing_no,drawing_title,project,designer,checker,reviewer,date,scale,entity_count,text_count,table_count,needs_fallback\r\n")?;
    for e in entries {
        write!(out, "{}", e.index)?;
        let roles = extract_tb_csv_roles(e.title_block.as_ref());
        for field in [&e.file_name, &e.rel_path].into_iter().chain(&roles) {
            let cleaned;
            let field = if field.contains(['\r', '\n']) {
                cleaned = field.replace("\r\n", " ").replace(['\r', '\n'], " ");
                &cleaned
            } else {
                field
            };
            write!(out, ",{}", escape(field))?;
        }
        write!(
            out,
            ",{},{},{},{}\r\n",
            e.visible_entities, e.text_count, e.table_count, e.needs_oda_fallback
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_during_stats_staging_preserves_existing_file() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("layers.csv");
        fs::write(&out, b"original").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let result = cad_kernel::request_ctx::with_request(Some(cancel.clone()), || {
            stage_stats(dir.path(), "layers.csv", |writer| {
                writer.write_all(b"updated")?;
                cancel.store(true, Ordering::Release);
                Ok(())
            })
        });
        assert!(result.unwrap_err().starts_with("Cancelled:"));
        assert_eq!(fs::read(out).unwrap(), b"original");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn stats_bytes_keep_bom_quotes_newlines_precision_and_empty_fields() {
        let mut out = vec![];
        blocks(
            &mut out,
            &[BlockStatRow {
                block: "泵,\"东\"\r\nB".into(),
                canonical_block: None,
                count: 10,
                dynamic_count: 2,
                layers: vec![],
                sample_attribs: vec![],
            }],
        )
        .unwrap();
        assert_eq!(
            out,
            "\u{feff}block,count,dynamic_count,layers\n\"泵,\"\"东\"\"\r\nB\",10,2,\n".as_bytes()
        );
        out.clear();
        layers(
            &mut out,
            &[LayerStatRow {
                layer: "A,\"B\"\nC".into(),
                entity_count: 3,
                total_length: 1.2349,
                closed_area: Some(0.25),
                area_certainty: crate::scene_ir::AreaCertainty::Exact,
                types: Default::default(),
            }],
        )
        .unwrap();
        assert_eq!(out, "\u{feff}layer,entity_count,total_length,closed_area\n\"A,\"\"B\"\"\nC\",3,1.235,0.250\n".as_bytes());
    }
}
