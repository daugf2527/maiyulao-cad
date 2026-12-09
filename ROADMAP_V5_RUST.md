# cadpeek v5.0 Architecture Roadmap — Rust Native Core (`cadpeek_rs`)

> **Motivation (Empirical Telemetry, Dec 2026)**:
> - Pure-Python `ODA + ezdxf` passed 82/82 tests, 24/24 international DWGs, and 20/20 local engineering DWGs, **but** stage telemetry exposed hard physical ceilings:
>   - `ezdxf.readfile()` took **81.2s / +1,134 MB RSS** on 40.2 MB `4-1.dwg` (236 MB ASCII DXF, 465k entities);
>   - Cold ODA subprocess (`xvfb-run + ODAFileConverter`) added **1.0–3.5s** fixed startup tax even on 130 KB files;
>   - `ezdxf.addons.drawing.pymupdf` took **38.96s** replaying PDF OCG streams on 25k-entity `canteen.dwg` just to output an 87 KB JPEG;
> - **902-DWG Rust Validation (`acadrust 0.6.9`, MPL-2.0)**:
>   - **901 / 901 non-empty DWGs parsed cleanly (100.0%, 0 panics, 0 skipped records, 0 recovered errors, 0 `U+FFFD` Chinese mojibake)** across `AC1012`–`AC1032` in **23.72s total** (median **9.2 ms**, 40.2 MB `4-1.dwg` in **947.6 ms — 87×–105× faster!**).

---

## Target Architecture (v5 Hybrid Native Core)

```text
                  ┌──────────────────────────────────────────┐
                  │  Python Layer (CLI / MCP / FastAPI / AI) │
                  │  cadpeek.core / audit / diff / cli / mcp │
                  └──────────────┬───────────────┬───────────┘
                                 │ PyO3 (zero-copy)          │ Fallback (~2%: unknowns/TCH_)
                                 ▼                           ▼
           ┌─────────────────────────────────────┐   ┌───────────────────────────────┐
           │    cadpeek._rust_core (Rust .so)    │   │  ODAFileConverter + ezdxf     │
           │  • acadrust 0.6.9 (DWG R12–R2018+)  │   │  + PyMuPDF (auto fallback)    │
           │  • System alloc + malloc_trim(0)    │   └───────────────────────────────┘
           │  • rstar (in-memory R*-Tree)        │
           │  • tiny-skia + fontdue + jpeg-enc   │
           │  • Stage 3: i_overlay topology/diff │
           └─────────────────────────────────────┘
```

---

## Phase Breakdown & Acceptance Gates

### Phase 1 — Native Rust Parse, Extraction, R\*Tree & Stats (`cadpeek_rs` v5.0-alpha)
1. **Immediate Python Stop-Gaps (Zero Risk)**:
   - Force `output_layers=False` for `fmt="jpg"` in `renderer.py` (eliminates `canteen.dwg` 39s PDF OCG replay overhead);
   - Cache `(layer_states, layout_name, ucs_deg)` inside `_DOC_MEM_CACHE` (eliminates 4.5s rescan on 465k-entity warm crops);
   - Prevent dual 1.1 GB `raw` + `render` slot co-residency for large DXFs (> 50 MB).
2. **Rust Native Extension (`rust/cadpeek_rs` → `cadpeek._rust_core`)**:
   - Build via `maturin` + `PyO3` + `acadrust 0.6.9` + `mimalloc` + `rstar`;
   - Native binary `.dwg` & `.dxf` parser (`inspect_fast`, `stats_fast`, `probe_fast`) with zero ODA/xvfb dependency;
   - Full parity on:
     - Layer visibility (`is_on`, `is_frozen`), ModelSpace/PaperSpace auto-selection, `$UCSXDIR` straightening;
     - Text decoding (`TEXT`, `MTEXT`, `ATTRIB`, `MULTILEADER`, `ACAD_TABLE`, nested `INSERT`, `%%c/%%d/%%p`, `\U+XXXX`, `\M+5XXXX`, vertical CJK stitching);
     - Exact 2D bboxes (OCS mirrored Z=-1, block transforms, IQR outlier trimming), color/layer legend, and R\*Tree entity rows for persistent `.v4.sqlite`;
     - Exact `stats` (block counts, dynamic blocks, per-layer lengths including bulge arcs/ellipses/splines, closed areas);
   - Seamless `CADPEEK_ENGINE=auto|rust|ezdxf` switch with automatic ODA fallback if `unknowns > 0` or `tianzheng_suspected` or `read_error`.
3. **Phase 1 Acceptance Gate**:
   - `4-1.dwg` (40.2 MB / 465k ents) cold `inspect --no-preview` + SQLite R\*Tree build: **112s → < 6s**;
   - `4-1.dwg` `stats`: **< 1.5s**;
   - `canteen.dwg` light overview render: **42.9s → < 8s** (with `output_layers=False` stop-gap);
   - **82+ pytest** 100% pass + **Rust-vs-ezdxf parity tests** on 24 public DWGs + 20 golden 14-bureau DWGs + 901/901 corpus stability.

### Phase 2 — Native Rust Rasterizer (`tiny-skia` + `fontdue` + `jpeg-encoder`) ✅ COMPLETED
1. **Native Headless 2D CAD Rasterizer (`rust/cadpeek_rs/src/render.rs`)**:
   - Pure-Rust stack (`tiny-skia 0.11` + `fontdue 0.9` + `jpeg-encoder 0.6`) with zero C/C++ library dependencies (100% CPython ABI-safe alongside PyMuPDF/GEOS/NumPy; `System` allocator + Linux `malloc_trim(0)` instead of `mimalloc`);
   - Real-time 255-ACI WCAG light/dark/bw LUT at draw time (**0 ms**, zero document mutation, single in-memory `CadDocument` LRU cache);
   - Screen-space sub-pixel LOD culling, recursive `INSERT`/`DIMENSION`/`ACAD_TABLE` (with cell wrap & height fit)/`MULTILEADER` (leader lines + dogleg + arrowhead), CJK `TEXT`/`MTEXT` alignment & wrapping;
   - Wired into `inspect_cad` / `crop_cad` / CLI `--engine auto|rust|pymupdf|mpl` / FastAPI `/v1/inspect` & `/v1/crop`, with automatic safe fallback to `pymupdf` on `PaperSpace VIEWPORT`, `IMAGE`, `UNDERLAY`, `UNKNOWN`, `CTB`, `XREF`, `tianzheng_suspected`, and global kill-switch `CADPEEK_RENDER_ENGINE=pymupdf`.
   - **Verified Empirical Results (901 real binary DWGs in single continuous process)**:
     - **901 / 901 (100.0%)** valid non-empty JPEGs, **0 panics, 0 segfaults, 0 errors**, total **56.19s** (median **31.1 ms**, P95 **187.6 ms**, max **2.19s** on 41.2 MB / 465k-entity `4-1.dwg`);
     - Flat memory plateau from file #400 to #901 (`1,662.8 MB` peak, drops to `874.8 MB` on `clear_cache()`);
     - **94.3%** (850/901) direct Rust render; **5.7%** (51/901) auto-fallback to `pymupdf` (`44` `IMAGE`, `6` `paperspace_viewport`, `1` `unknown_entities`).
     - `canteen.dwg` (25k ents): **42.9s → 0.33s (130× faster)**; `4-1.dwg` crop (465k ents): **45s → 1.56s (29× faster)**.

### Phase 3 (Future Optional) — Rust Topology/Diff Kernel (`i_overlay`) & 3D ACIS Projection
1. **Rust Topology & Diff Kernel (`i_overlay` + `geo`)**:
   - Port closed-loop stitching (`gap_tol`), `MULTILEADER` semantic binding, and Tier-1/Tier-2 spatial diff into `cadpeek_rs`, removing the `8,000`-segment truncation fuse and cutting `canteen.dwg` audit from `7.8s` to `< 0.3s`.
2. **Optional 3D ACIS Projection & Block-Nested Tables**:
   - Wire `acadrust` ACIS SAT/SAB payloads to optional `OpenCASCADE (OCP)` for 3D solid projection/volume;
   - Support single-level `INSERT`-wrapped grid table extraction (e.g. `canteen.dwg` room schedule).
