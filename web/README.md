# Maiyulao CAD web UI

A local page for opening, measuring, checking and comparing DWG and DXF drawings. It uses the `maiyulao-cad` CLI for all CAD work. Drawings stay on your computer. The page is in English and Simplified Chinese.

## Start

You need Node.js 22.12 or newer, and the `maiyulao-cad` CLI on your `PATH`. Version 12.2 or newer is best, because older ones cannot change text with several lines.

```bash
npm install
npm run dev
```

Open http://localhost:5173. This one command starts both the page and the helper that runs the CLI.

If the CLI is somewhere else, set `MAIYULAO_CAD_BIN` to its full path.

## Checks

```bash
npm run lint
npm test
npm run build
```

The folders and code rules are in [AGENTS.md](AGENTS.md). The plan is in [docs/roadmap.md](docs/roadmap.md).
