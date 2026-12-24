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

On Windows, use the CLI from `install.ps1`, or set `MAIYULAO_CAD_BIN` to the full path of `maiyulao-cad.exe`. The `.cmd` file that `npm install -g` makes does not work here, because it needs a shell and the page never uses one. Windows is not tested yet.

## Who can use it

The page is for one person on their own computer. It only answers this computer, and only this page in the browser. Other computers and other websites get nothing.

It has no password. On a computer that several people use at the same time, a program that another person starts could read the drawings that are open here. Do not run it on a shared server.

## Checks

```bash
npm run lint
npm test
npm run build
npm run test:cli
```

The last one starts the page and asks the real CLI, so it needs the CLI too.

The folders and code rules are in [AGENTS.md](AGENTS.md). The plan is in [docs/roadmap.md](docs/roadmap.md).
