# Installing Maiyulao CAD (`maiyulao-cad`) MCP Server

`maiyulao-cad` is a zero-dependency pure-Rust single binary (~21 MB) with a built-in JSON-RPC 2.0 `stdio` MCP server (`maiyulao-cad mcp`) for drawing, editing, reading, querying, measuring, rendering, auditing, diffing, and annotating `.dwg` and `.dxf` drawings.

## Step 1: Install the `maiyulao-cad` Binary

[Latest binaries and SHA-256 checksums](https://github.com/daugf2527/maiyulao-cad/releases/latest) are available for manual installation.

- **Linux / macOS / Android (Termux)**:
  ```bash
  curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
  ```
  - China mirror (中国大陆镜像加速):
    ```bash
    curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | GH_PROXY=https://gh-proxy.com sh
    ```
- **Windows (PowerShell)**:
  ```powershell
  irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
  ```
- **Cargo (fallback if building from source)**:
  ```bash
  cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad
  ```

Verify the binary is available on `PATH`:
```bash
maiyulao-cad doctor --json
```

## Step 2: Register the MCP Server

Add the following entry to your MCP client configuration (no API keys or environment variables required):

```json
{
  "mcpServers": {
    "maiyulao-cad": {
      "command": "maiyulao-cad",
      "args": ["mcp"]
    }
  }
}
```

### Codex CLI registration

Codex CLI does not read this JSON object as its MCP configuration. Register the server with its command instead:

```bash
codex mcp add maiyulao-cad -- maiyulao-cad mcp
codex mcp get maiyulao-cad
```

Use the JSON example above for MCP clients that support `mcpServers` configuration. After either setup, run `tools/list` and call `cad_eval` with `{"code":"return cad.dts();"}`.

### Discover the tools after connecting

Run `tools/list` in your MCP client to see what the installed binary exposes.
`v12.0.0` and the current source default to the `compiler` profile, which exposes only
`cad_eval`. To discover the CAD API, call `cad_eval` with
`{"code":"return cad.dts();"}`.

Earlier releases (`v11.7.0` and prior) defaulted to the seven legacy JSON tools. On either
build, integrations that call `cad_inspect`, `cad_query`, `cad_measure`,
`cad_render`, `cad_audit`, `cad_diff`, or `cad_annotate` can pin the legacy
profile with `"args": ["mcp", "--profile", "core"]`. Replace `core` with
`aec` for `cad_axes`, `cad_cross_check`, and `cad_overlay_check`; with `mcad` for
`cad_pmi`; `full` for the core and older utility tools; or `extended` for both the
utility and domain tools.

## Community & Support
- **交流 QQ 群 / Community QQ Group**: `450053762`
- **GitHub Issues**: https://github.com/daugf2527/maiyulao-cad/issues
