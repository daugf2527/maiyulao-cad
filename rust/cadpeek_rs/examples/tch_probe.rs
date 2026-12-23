//! Dev probe: dump Tianzheng (TCH_*) unknown-entity raw payloads from a DWG and
//! show what the current `tarch` decoder makes of them.
//! Usage: cargo run --no-default-features --features cli --example tch_probe -- <file.dwg> [class-filter] [limit]

use _rust_core::domains::tarch::decode_binary_tarch_entity_scaled;
use _rust_core::domains::tarch_binary::decode_binary_payload;
use _rust_core::domains::tarch_tch;
use acadrust::{DwgReader, EntityType};

fn hex(bytes: &[u8]) -> String {
    let mut s = String::new();
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let filter = std::env::args().nth(2).unwrap_or_default().to_ascii_uppercase();
    let limit: usize = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let doc = DwgReader::from_file(&path).expect("open dwg").read().expect("read dwg");
    let dim_scale = doc.header.dim_scale;
    let mut n = 0usize;
    let mut shown = 0usize;
    let mut decoded = 0usize;
    for ent in doc.entities() {
        let EntityType::Unknown(u) = ent else { continue };
        let up = u.dxf_name.to_ascii_uppercase();
        if !up.contains("TCH_") && !up.contains("TDB") {
            continue;
        }
        if !filter.is_empty() && !up.contains(&filter) {
            continue;
        }
        n += 1;
        let raw = u.raw_dwg_data.as_deref().unwrap_or(&[]);
        let p = decode_binary_payload(raw);
        let dec = decode_binary_tarch_entity_scaled(ent, dim_scale);
        if dec.is_some() {
            decoded += 1;
        }
        let cands = tarch_tch::stream_candidates(raw);
        if shown < limit { println!("DATAMAP {}", tarch_tch::has_datamap_marker(raw)); }
        let ps = u.dwg_source_version.and_then(|v| tarch_tch::common_payload_start(raw, u.dwg_handle_bits, v));
        if shown < limit { println!("PAYLOAD_START {:?} handle_bits={}", ps, u.dwg_handle_bits); }
        let geom = dec
            .as_ref()
            .and_then(|d| d.center.or(d.start))
            .map(|p| format!("{:.1},{:.1}", p[0], p[1]))
            .unwrap_or_default();
        println!(
            "{} {} layer={} raw={} mode={:?} stream={:?} text={} props={} triples={} inline={} trailing={} decoded={} geom={}",
            format!("{:X}", ent.common().handle.value()),
            u.dxf_name,
            ent.common().layer,
            raw.len(),
            u.common.entity_mode,
            p.stream.as_ref().map(|s| (s.start_bit, s.end_bit, s.entries.len())),
            p.text_items.len(),
            p.properties.len(),
            p.point_triples.len(),
            p.inline_generation,
            p.trailing_stream_generation,
            dec.is_some(),
            geom,
        );
        if shown < limit {
            println!("CANDIDATES {:?}", cands.iter().take(8).collect::<Vec<_>>());
        }
        if shown < limit {
            println!("HEX {}", hex(&raw[..raw.len().min(400)]));
            println!("TEXT {:?}", &p.text_items[..p.text_items.len().min(12)]);
            let tv: Vec<String> = p.point_triples.iter().map(|t| format!("[{:.1},{:.1},{:.1}]", t.values[0], t.values[1], t.values[2])).collect();
            println!("TRIPLES {}", tv.join(" "));
            if let Some(d) = &dec {
                println!(
                    "DEC decoded_from={} start={:?} end={:?} center={:?} label={:?} points={}",
                    d.decoded_from,
                    d.start,
                    d.end,
                    d.center,
                    d.label,
                    d.points.len()
                );
            }
            shown += 1;
        }
    }
    eprintln!("matched={n} decoded={decoded}");
}
