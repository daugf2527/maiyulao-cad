use std::collections::BTreeMap;
fn main() {
    let mut total = 0;
    let mut with_outer = 0;
    let mut pair_dist: BTreeMap<String, usize> = BTreeMap::new();
    let mut anomalies = Vec::new();
    for entry in std::fs::read_dir("/home/ubuntu/work/maiyulao-test/fw_payloads").unwrap() {
        let p = entry.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if !name.contains("TCH_PIPE_") { continue; }
        let raw = std::fs::read(&p).unwrap();
        if let Some(dec) = _rust_core::domains::tarch::decode_binary_tarch_fields("TCH_PIPE", &raw, None, 80.0) {
            total += 1;
            let outer = dec.properties.get("PIPE_OUTER_DN").and_then(|v| v.as_deref());
            let thick = dec.properties.get("PIPE_THICK").and_then(|v| v.as_deref());
            if outer.is_some() { with_outer += 1; }
            let dn = dec.properties.get("LINKED_DIM_TEXT").and_then(|v| v.as_deref()).unwrap_or("?");
            let key = format!("{} -> {:?}x{:?}", dn, outer, thick);
            *pair_dist.entry(key.clone()).or_insert(0) += 1;
            // anomaly: dn number vs outer mismatch with gb standard
            let std_outer = match dn {
                "DN25" => Some(33.7), "DN32" => Some(42.4), "DN40" => Some(48.3),
                "DN50" => Some(60.3), "DN65" => Some(76.1), "DN80" => Some(88.9),
                "DN100" => Some(114.3), "DN125" => Some(139.7), "DN150" => Some(168.3),
                _ => None,
            };
            if let (Some(so), Some(o)) = (std_outer, outer.and_then(|s| s.parse::<f64>().ok())) {
                if (o - so).abs() > 0.05 && anomalies.len() < 6 {
                    anomalies.push(format!("{} {} outer={} std={}", name, dn, o, so));
                }
            }
        }
    }
    println!("pipes: {}, with outer+thick: {}", total, with_outer);
    println!("dn -> outer x thick distribution:");
    for (k, c) in &pair_dist { println!("  {} : {}", k, c); }
    println!("anomalies:");
    for a in &anomalies { println!("  {}", a); }
}
