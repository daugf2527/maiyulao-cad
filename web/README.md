# Maiyulao CAD web UI

A local page for starting, opening, measuring, checking and comparing DWG and DXF drawings. It uses the `maiyulao-cad` CLI for all CAD work. Drawing files stay on your computer. Only the AI chat sends something out, and only after you agree: see [Chat with an agent](#chat-with-an-agent). The page is in English and Simplified Chinese.

## Start

### Embedded single-binary mode (recommended, no Node.js required)

```bash
maiyulao-cad web
maiyulao-cad web path/to/drawing.dwg --open
```

The web UI assets and HTTP backend are embedded directly inside `maiyulao-cad`.
Run `maiyulao-cad web --help` for host/port, `--samples-dir`, and `--json` options.

### Node.js + Vite development mode (includes Claude Code AI chat)

You need Node.js 22.22.2 or newer in the 22 line, 24.15.0 or newer in the 24 line, or 26 and newer (the same range as `engines.node` in `package.json`, set by `jsdom`), and the `maiyulao-cad` CLI on your `PATH`. Version 12.2 or newer is best, because older ones cannot change text with several lines.

```bash
npm install
npm run dev
```

Open http://localhost:5173. This one command starts both the page and the helper that runs the CLI.

To proxy Vite dev requests to the pure-Rust backend instead:

```bash
maiyulao-cad web --dev-proxy --port 7788 --no-open
MAIYULAO_WEB_API=http://127.0.0.1:7788 npm run dev
```

When rebuilding embedded frontend assets for release builds, refresh the offline asset pack with:

```bash
npm run build && python3 ../scripts/ci/pack_web_ui.py --write
```

If the CLI is somewhere else, set `MAIYULAO_CAD_BIN` to its full path.

On Windows, use the CLI from `install.ps1`, or set `MAIYULAO_CAD_BIN` to the full path of `maiyulao-cad.exe`. The `.cmd` file that `npm install -g` makes does not work here, because it needs a shell and the page never uses one. Windows is not tested yet.

## Chat with an agent

The bar at the bottom of the drawing opens a chat, also with the key `/`. It answers questions about the open drawing, such as "How many doors are there?". It supports [Claude Code](https://code.claude.com/docs/en/setup) and [Antigravity](https://antigravity.google/docs/getting-started?tab=cli) (`agy`) installed on your computer, with your own sign-in. The page never asks for an API key, and never stores one.

- **Signing in & switching programs:** the row at the bottom of the sidebar shows which AI program is active and if it is ready (without the sidebar, it is an icon at the top). Switch between Claude Code and Antigravity there, or sign in with your Claude plan, Anthropic Console, or Google account (`agy acp --login`). Each program starts its own browser sign-in, and the page never sees your password.
- **With Antigravity:** version 1.5.25 or a newer 1.5 works. There is no web search, and it cannot read PDF files here. Its questions go to Google. When you choose it, it also asks Google who is signed in and which models there are, and never before. Before a question goes out, the page checks that Antigravity is limited to the tools for the drawing, and otherwise does not send it. That check costs one more small request to Google for each question, which holds only a random word. A chat keeps its program, and choosing the other one starts a new chat.
- **What goes out:** your questions, the files that you add to them, and the file name, layer and block names, texts and numbers from the drawing that an answer needs. They go to Anthropic, or to the service that Claude Code is set to use, such as a company's own. The drawing file itself is not sent. Claude Code also adds the email address of your Claude account. Before the first question, the page says where they go and asks if you agree.
- **What the AI can do:** look at the open drawing and measure it with the CLI, in a folder with only a copy of it. It can also show you a place: it selects objects, a layer, a room or a text, and the view goes there. Move the view yourself, and the AI leaves it alone for the rest of that answer. A click on the line in the chat goes there again. It cannot open your files, run commands or open web pages.
- **Let it draw:** ask for something new, such as "Draw a 4 x 3 m room with a door". You see each line come, in orange, because it is only a draft. Your drawing changes when you press Keep (Enter), and one undo takes all of it back. Undo throws the draft away. A bar on the drawing says what the AI is doing, with a Stop button. Esc stops the AI, and pressing Esc again throws the draft away. You can zoom, move and measure meanwhile, and your own changes wait until you decide. When the drawing's dimension text is too small to read, new dimensions get a style of their own, and yours stay as they are. It draws on Model only, on layers that exist, and up to 2,000 objects before it asks if it may go on. It cannot move, change or erase objects. Check the sizes before you build on them
- **Web search:** off until you turn it on with the plus button under the question. While it is on, the question shows it. The AI then searches with words of its own. It is told never to search for names, numbers or texts from the drawing.
- **Files:** add images, PDFs and text files, such as CSV or code, with the plus button, by pasting, or by dropping them on the chat. Up to 10 files and 15 MB for each question. Pictures are made smaller first, and lose what a camera adds, such as the place. Word and Excel files do not work: save them as PDF or CSV.
- **Questions to you:** Claude can ask you something and waits for your answer. Before each web search, it shows you the words and asks if it may, unless you always allow it in this chat.
- **Model and effort:** choose them under the question. The list comes from your Claude Code, so it shows what your version and account offer. The choice counts from the next question, also in the middle of a chat.
- **Layers, blocks and ready questions:** write `@` to put a layer or a block on the question, and `/` at the start for a list of questions.
- **Cost:** each question counts towards your Claude plan, or your own service. When you signed in with the Anthropic Console, the chat shows about how much each answer cost. That is an estimate of Claude Code, and answers that you stopped are not in it. The Anthropic Console has the real bill. An `ANTHROPIC_API_KEY` in your terminal is not used, so it costs nothing by surprise.
- **What stays on your computer:** Claude Code keeps the chat while the drawing is open. It is deleted when you open another drawing, start a new chat, or close the page or the program. After a crash it can stay in Claude Code's own folder.

Texts in a drawing can try to give the AI orders. It is told to ignore them, and it can change nothing without your Keep, but its answer can still be wrong. Check a number that matters.

Your model, effort, web search and what you agreed to are in `.maiyulao-cad/web.json` in your home folder, for every browser on this computer. It never holds a password, a key or an account. Set `MAIYULAO_WEB_SETTINGS` to use another file.

If Claude Code or Antigravity is somewhere else, set `MAIYULAO_CLAUDE_BIN` or `MAIYULAO_AGY_BIN` to its full path.

## Who can use it

The page is for one person on their own computer. It only answers this computer, and only this page in the browser. Other computers and other websites get nothing.

It has no password. On a computer that several people use at the same time, a program that another person starts could read the drawings that are open here. Do not run it on a shared server.

## Checks

```bash
npm run lint
npm test
npm run build
npm run test:cli
npm run test:ai
npm run test:rust-web
```

`test:cli` starts the page and asks the real CLI, so it needs the CLI too. `test:ai` sends one short question to the real Claude Code and one to the real Antigravity, which count towards your plans. It checks that the AI cannot read files or run commands. You only need it after a change in `server/assistant/`.

The folders and code rules are in [AGENTS.md](AGENTS.md). The plan is in [docs/roadmap.md](docs/roadmap.md).
