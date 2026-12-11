# Installing Maiyulao CAD (`maiyulao-cad`) MCP Server

`maiyulao-cad` is a zero-dependency pure-Rust single binary (~21 MB) with a built-in JSON-RPC 2.0 `stdio` MCP server (`maiyulao-cad mcp`) for reading, querying, measuring, rendering, auditing, diffing, and annotating `.dwg` and `.dxf` drawings.

## Step 1: Install the `maiyulao-cad` Binary

Choose the appropriate installer for the user's OS:

- **Linux / macOS / Android (Termux)**:
  ```bash
  curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
  ```
  - China mirror (中国大陆镜像加速):
    ```bash
    GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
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

### Optional Domain Profiles
- Default (`core`): 7 core CAD tools (`cad_inspect`, `cad_query`, `cad_measure`, `cad_render`, `cad_audit`, `cad_diff`, `cad_annotate`).
- AEC / Civil (`--profile aec`): adds `cad_axes`, `cad_cross_check`, `cad_overlay_check`.
- Mechanical (`--profile mcad`): adds `cad_pmi`.
- All tools (`--profile full`).

To enable a domain profile, set `"args": ["mcp", "--profile", "aec"]` (or `"mcad"` / `"full"`).

## Community & Support
- **交流 QQ 群 / Community QQ Group**: `450053762`
- **GitHub Issues**: https://github.com/daugf2527/maiyulao-cad/issues
