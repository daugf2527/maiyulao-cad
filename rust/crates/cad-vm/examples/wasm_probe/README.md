# Browser drawing probe

This is the first feasibility check for [#783](https://github.com/daugf2527/maiyulao-cad/issues/783). A successful `cargo check` alone missed a trap in the VM's preflight clock. Run this example in a browser to cover preflight, compilation, script execution and DWG I/O.

## Run locally

Start at the repository root with Rust, Python 3, and the `wasm-bindgen` CLI matching the version in `rust/cadpeek_rs/Cargo.lock` (0.2.131 when added). The commands below use a POSIX shell and the default Cargo target directory.

```sh
rustup target add wasm32-unknown-unknown
# If the matching CLI is missing, install it with cargo install wasm-bindgen-cli --locked --version 0.2.131
manifest=rust/cadpeek_rs/Cargo.toml
target=rust/cadpeek_rs/target
site="$target/wasm-probe-site"
example=rust/crates/cad-vm/examples/wasm_probe
cargo test --locked --manifest-path "$manifest" -p cad-vm --example wasm_probe
cargo build --locked --manifest-path "$manifest" -p cad-vm --example wasm_probe --target wasm32-unknown-unknown
wasm-bindgen "$target/wasm32-unknown-unknown/debug/examples/wasm_probe.wasm" --target web --no-typescript --out-dir "$site"
cp "$example/index.html" "$example/worker.js" tests/fixtures/public_dwgs/lineweights.dwg "$site/"
python3 -m http.server 8080 --bind 127.0.0.1 --directory "$site"
```

The public [lineweights fixture](../../../../../tests/fixtures/public_dwgs/PROVENANCE.md) is for local interoperability tests only. Keep the staging directory out of distributions.

1. Visit [the local probe](http://127.0.0.1:8080/). Wait for **Ready**, then stop the HTTP server or switch the browser to offline mode.
2. Select **Draw and verify**. The Worker checks TypeScript arithmetic, blocked modules, syntax diagnostics and instruction exhaustion. [The fixed plan](plan.ts) runs through the actual CAD JavaScript standard library with a minimal host.
3. Expect nine lines and two circles. The example writes millimetres to an in-memory DWG, reads it back, and compares the geometry including duplicate counts. The SVG uses the reopened entities. A separate read of `lineweights.dwg` must report 95 model-space entities.
4. Download the verified DWG. Repeating the run measures a warm Worker. To exercise failure handling, remove the staged fixture and reload with the server running. No download should be available.

## What CI keeps true

Two checks keep these phase-0 conclusions from regressing between browser runs:

- `[P2-WASM-PORTABLE-VM]` in `scripts/ci/verify_architecture_gates.py --phase p2` rejects std APIs in `cad-vm` and this example that compile for `wasm32-unknown-unknown` but trap or return `Unsupported` in a browser. Examples are the std clock, threads, the filesystem, processes, networking and `rayon`.
- The `wasm-probe-budget` CI job builds this example with the release profile for `wasm32-unknown-unknown`. `scripts/ci/verify_wasm_budget.py` then fails if the module exceeds the 8 MiB gzip-9 first-load budget. The module is measured before `wasm-bindgen` strips its custom sections, so the figure is an upper bound.

Neither check replaces the browser run above, which is the only test of the Worker, the browser clock and the DWG path.

## What the numbers cover

The drawing timer covers the fixed script, DWG write, readback and verification. The sample timer covers the in-memory DWG read and model-space count. Both exclude network transfer and initial module loading. To measure compressed bytes on disk, run `gzip -9 -c "$site/wasm_probe_bg.wasm" | wc -c` and record the build profile and tool versions.

The host exposes only source-line detection. The example accepts a fixed, unlayered LINE/CIRCLE specification and uses a small adapter to the workspace DWG library. It has no model call, arbitrary script input, user file picker, filesystem transaction or general-purpose renderer. Native tests cover the script and adapter input contract. The Worker, browser clock and DWG path require the browser run above.
