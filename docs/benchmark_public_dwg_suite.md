# Maiyulao CAD (`maiyulao-cad`) International Public Standard DWG Test Suite

> **Note**: Timings below record the original v4.0.0 legacy baseline (`ODA + ezdxf + PyMuPDF`, Peak RSS 780.3 MB). Since `v6.0.0`–`v9.0.0`, the pure-Rust engine passes all 24 public DWGs natively with zero ODA dependency and 5×–25× faster execution (re-run via `python scripts/run_public_dwg_suite.py`).

- **Suite Root**: `.cache_public_dwgs`
- **Total Public DWGs**: 24 (**24/24 passed, 100.0%**)
- **DWG Versions Covered**: AC1012 (1), AC1014 (1), AC1015 (1), AC1018 (1), AC1021 (10), AC1024 (5), AC1027 (1), AC1032 (4)
- **Peak RSS**: `780.3 MB`

| # | Suite / File | Ver | KB | Layout | Ents | Texts | Tables | Blocks | Bindings | Light(s) | Dark(s) | Audit(s) | Diff(s) | Status |
|---:|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | `acadsharp/sample_AC1014.dwg` | AC1014 | 1281.5 | Model | 235 | 93 | 2 | 5 | 15 | 3.578 | 2.436 | 0.376 | 0.08 | PASS |
| 2 | `acadsharp/sample_AC1015.dwg` | AC1015 | 1267.1 | Model | 235 | 93 | 2 | 5 | 15 | 2.93 | 2.295 | 0.164 | 0.059 | PASS |
| 3 | `acadsharp/sample_AC1018.dwg` | AC1018 | 1071.5 | Model | 235 | 93 | 2 | 5 | 15 | 3.174 | 2.298 | 0.245 | 0.059 | PASS |
| 4 | `acadsharp/sample_AC1021.dwg` | AC1021 | 1038.2 | Model | 235 | 93 | 2 | 5 | 15 | 3.08 | 2.285 | 0.14 | 0.053 | PASS |
| 5 | `acadsharp/sample_AC1024.dwg` | AC1024 | 1096.1 | Model | 235 | 93 | 2 | 5 | 15 | 3.098 | 2.158 | 0.254 | 0.056 | PASS |
| 6 | `acadsharp/sample_AC1027.dwg` | AC1027 | 1066.4 | Model | 235 | 93 | 2 | 5 | 15 | 2.806 | 2.19 | 0.14 | 0.143 | PASS |
| 7 | `acadsharp/sample_AC1032.dwg` | AC1032 | 1056.6 | Model | 235 | 92 | 2 | 5 | 15 | 3.22 | 2.401 | 0.151 | 0.06 | PASS |
| 8 | `autodesk/architectural_-_annotation_scaling_and_multileaders.dwg` | AC1021 | 184.6 | Model | 1507 | 67 | 0 | 4 | 36 | 2.053 | 1.179 | 0.636 | 0.387 | PASS |
| 9 | `autodesk/architectural_example-imperial.dwg` | AC1024 | 145.2 | Model | 48 | 0 | 0 | 4 | 0 | 0.791 | 0.079 | 0.066 | 0.017 | PASS |
| 10 | `autodesk/blocks_and_tables_-_metric.dwg` | AC1021 | 252.8 | Model | 497 | 408 | 0 | 40 | 0 | 1.69 | 0.946 | 0.575 | 0.155 | PASS |
| 11 | `autodesk/civil_example-imperial.dwg` | AC1024 | 165.6 | Model | 39 | 0 | 0 | 1 | 0 | 1.055 | 0.423 | 0.073 | 0.055 | PASS |
| 12 | `autodesk/colorwh.dwg` | AC1021 | 1745.1 | AutoCAD Color Index | 61 | 55 | 0 | 0 | 0 | 8.2 | 8.339 | 3.112 | 0.11 | PASS |
| 13 | `autodesk/lineweights.dwg` | AC1021 | 57.1 | Model | 95 | 59 | 0 | 0 | 0 | 0.732 | 0.164 | 0.085 | 0.013 | PASS |
| 14 | `autodesk/mechanical_example-imperial.dwg` | AC1024 | 138.9 | Model | 88 | 0 | 0 | 0 | 0 | 0.812 | 0.114 | 0.087 | 0.016 | PASS |
| 15 | `autodesk/plot_screening_and_fill_patterns.dwg` | AC1021 | 83.9 | Model | 322 | 58 | 0 | 1 | 0 | 0.832 | 0.222 | 0.09 | 0.048 | PASS |
| 16 | `autodesk/title_block-iso.dwg` | AC1024 | 125.2 | Model | 1 | 10 | 0 | 1 | 0 | 0.806 | 0.149 | 0.074 | 0.045 | PASS |
| 17 | `autodesk/truetype.dwg` | AC1021 | 68.8 | Model | 86 | 12 | 0 | 0 | 0 | 2.839 | 1.758 | 0.041 | 0.019 | PASS |
| 18 | `libredwg/Constraints.dwg` | AC1032 | 28.3 | Model | 2 | 0 | 0 | 0 | 0 | 0.622 | 0.118 | 0.025 | 0.001 | PASS |
| 19 | `libredwg/Dynblocks.dwg` | AC1032 | 2128.2 | Model | 117 | 1 | 0 | 40 | 0 | 11.077 | 10.152 | 5.223 | 1.765 | PASS |
| 20 | `libredwg/Leader.dwg` | AC1032 | 33.7 | Model | 13 | 2 | 0 | 0 | 2 | 0.742 | 0.176 | 0.03 | 0.002 | PASS |
| 21 | `libredwg/example_r13.dwg` | AC1012 | 507.8 | Model | 68 | 13 | 1 | 3 | 0 | 1.533 | 0.736 | 1.2 | 0.211 | PASS |
| 22 | `mlightcad/canteen.dwg` | AC1021 | 2557.4 | Model | 25123 | 295 | 0 | 77 | 0 | 30.694 | 30.115 | 10.389 | 4.442 | PASS |
| 23 | `mlightcad/lockers.dwg` | AC1021 | 2192.6 | Model | 1801 | 33 | 0 | 3 | 0 | 11.669 | 8.874 | 7.357 | 1.258 | PASS |
| 24 | `mlightcad/map-of-uae.dwg` | AC1021 | 190.5 | Model | 129 | 32 | 0 | 3 | 0 | 1.143 | 0.466 | 0.217 | 0.1 | PASS |
