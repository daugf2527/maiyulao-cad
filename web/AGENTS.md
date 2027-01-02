# Web UI rules

These rules cover `web/` only. The rules in the repository's main `AGENTS.md` still apply here, and win if the two disagree.

## What this is

A local page that shows what the `maiyulao-cad` CLI knows about a drawing. The CLI does all the CAD work. The page never parses a DWG or DXF itself, and drawings never leave the computer. Only the AI chat sends something: words and numbers from a drawing, and the files that the person adds to a question, after they agreed.

There is one exception, because no CLI command tells these things. `server/drawing/dxfProperties.ts` reads them from the DXF copy that the CLI writes:

- an object's own colour, line type and line weight, and the codes inside a text
- the texts that belong to a block
- the line types and dimension styles in a drawing, whether it shows line weights, and which size its patterns have (`$MEASUREMENT`)

A new drawing also passes through a DXF copy once (`server/documents/newDrawing.ts`), only to turn the numbers of upright sizes along their line.

Do not read anything else there. Remove it when `query` can answer this ([#452](https://github.com/daugf2527/maiyulao-cad/issues/452)).

## Performance first

**Very important. This is part of every feature, not a later step.** The page must stay fast on a big drawing. Try every change on `canteen.dwg`, which has about 48,000 pieces.

- **60 frames a second** while the pointer moves, and while zooming, panning or dragging.
- Work that runs on every pointer move skips React and writes to the page directly, as `Crosshair` does.
- Move things with `transform`. Do not paint them again, because Safari then falls behind the pointer.
- Never loop over every object in the drawing on a pointer move. Prepare the data once and look it up.
- Show a result at once, such as a preview, and let the CLI finish behind it. Never freeze the page while the CLI works.
- Ask the CLI each question once, with `share` in `server/documents/jobs.ts`. Pass the request's `signal` on, so a job stops when nobody needs it.
- Run CLI questions that do not need each other at the same time.
- Add a package only when it saves more than it costs to load.
- Measure, do not guess. Test in a visible window, because browsers slow down hidden tabs. Check Safari too.

## AutoCAD is the guide

- Commands, short names, function keys, selection and prompts work as they do in AutoCAD. Do not invent shortcuts.
- Only show buttons that work.

## Every word in every language

**Very important. This is part of every feature, not a later step.** The page works in English, Simplified Chinese, Japanese, Korean, Russian and French. A feature is not done until all of its text is in every one of them.

- Never write text for people inside a component. Add it to `src/i18n/en.ts` and every other language file in `src/i18n/` (`zh-CN.ts`, `ja.ts`, `ko.ts`, `ru.ts`, `fr.ts`), then use `const { t } = useI18n()` and `t.layers.title`.
- This covers labels, tooltips, placeholders, messages, errors, screen reader names and loading text.
- Put values in with a function, such as `(n) => ...`. Never join pieces of a sentence, because the word order differs.
- Get lengths, areas, units and object names from `fmt` in `useI18n()`.
- The CLI writes English. Translate it by its code or fixed wording, as `findings`, `errors` and `changes` do. Show the CLI's own words when a code is new.
- Never translate what comes from the drawing: layer names, block names, text and file names.
- Use AutoCAD's own words in each language: 图层, 图块, 布局, 对象捕捉, 多段线, 标注 in Chinese; 画層, ブロック, オブジェクトスナップ in Japanese; 도면층, 블록, 객체 스냅 in Korean; слой, блок, объектная привязка in Russian; calque, bloc, accrochage aux objets in French.

Three checks help. The build fails when a language misses a key. The lint fails on text written straight into a component. The tests fail when Chinese, Japanese, Korean or Russian text is still English. They cannot see text inside code, such as `notify('Saved')` or `open ? 'Hide' : 'Show'`, so look for those yourself.

To add a language, copy `en.ts`, translate it, add it to `src/i18n/languages.ts` and `pickLanguage`, and give it a wordmark in `src/ui/Brand.tsx`.

## Where things go

| Folder | What belongs there |
|---|---|
| `shared/` | Types and small maths that both the page and the helper use |
| `server/` | The helper: it runs the CLI and answers `/api`. `routes/` only reads the request and calls the other folders. `editing/` makes every change to a drawing |
| `server/assistant/` | The chat with an AI. `adapter.ts` is the shape that every AI program has, and `claude/` is the first one. Its tools are in `tools.ts`. `show.ts` finds what the AI points at, and `src/features/workspace/useShow.ts` goes there without taking the view from the person. Each answer goes on in a copy of the AI's memory (`memory.ts`), so the person can go back to an earlier question. `draw/` keeps what the AI draws in a copy of the drawing, and only Keep makes that a version. `draw/buildings.ts` tells it how a floor plan should look, and rules for another kind of drawing get a file like it. Code from Kinemate keeps its Apache-2.0 notice |
| `src/features/<name>/` | One folder for each feature, with its parts, hooks and tests |
| `src/features/viewer/` | Everything drawn on or done to the drawing: `canvas/`, `points/`, `selection/`, `notes/`, and `live/` for the pen and the draft of the AI |
| `src/features/live/` | The draft of the AI on the page: its state, and the bar with Stop, Keep and Undo |
| `src/features/commands/` | The running command, the keyboard and the command line. A new command starts in `src/lib/commands.ts`. The first drawing commands are in `draft.ts`. Every other command is written as the questions it asks: those that change objects in `changes/`, and those that draw in `objects/`. Write new ones that way. Its button is one line in `src/features/viewer/tools.ts` |
| `src/features/properties/` | The layer, colour, line type, line weight and texts of the selected objects, and the same for new objects |
| `src/features/edit/` | Versions, undo, and changes that are on their way to the CLI |
| `src/features/workspace/` | Joins the viewer and the panels. The only feature that may import other features |
| `src/i18n/` | All text on the page, one file for each language |
| `src/ui/` | Small parts with no CAD knowledge, used by two or more features |
| `src/lib/` | Code without React parts that several features use: API, queries, formatting, types. `edges.ts` and `curves.ts` have the maths for lines and arcs, `region.ts` finds the closed area around a point, and `dimensions.ts` places a dimension |
| `src/assets/brand/` | The original logo, the name in each language, and the loading animation. Do not redraw them |
| `src/assets/ai/` | The icons of the AI models, unchanged from Lobe Icons, with their licence |

Tests sit next to the file they test: `snap.ts` and `snap.test.ts`.

## Reuse before writing

- Look in `src/ui/`, `src/lib/` and `shared/` first. If two features need the same thing, move it there instead of copying it.
- Ask the server only through `src/lib/queries.ts`, so the same question is asked once.
- Show loading and errors with `Loaded`, a name with a value with `Fact`, and lengths and areas with `fmt` from `useI18n()`.
- Put anything that scrolls in `ScrollArea`, and its title outside it.
- Use `ChoiceMenu` to pick one of a few things, never the browser's `<select>`. Other menus use `Menu`.
- Hover labels come from `tip()` in `src/ui/tip.ts`, never the browser's `title`. `IconButton` and `Menu` already have one, and also show the shortcut.
- Colours and control heights come from the variables in `src/index.css`. Orange is the only accent.
- Read [docs/design-system.md](docs/design-system.md) before you build or change anything that people see. Use only the corners, sizes, colours and icons that are in it.
- Every interaction that changes a size or a panel needs a fluid transition. Nothing jumps. See "Movement" in the design system.

## Code

- One job per file. When a file passes about 250 lines, look for a part that can stand alone. `Workspace.tsx` is the exception, because it only joins parts.
- Keep maths in plain functions without React, and test them.
- No `any`, no unused code, no silenced lint rules.
- Comments explain why, not what.
- Never guess a unit. Show "units" when the drawing does not say.
- No fixed distances in drawing units. Use screen pixels, or a share of the drawing's size.
- When code copies a rule from the Rust source, name the Rust function in a comment.

## Safety

- Run the CLI with an argument list, never through a shell.
- Every `/api` route stays behind `server/guard.ts`, which only answers this page on this computer. It is made for one person on one computer, and the README says so.
- Read a JSON body with `bodyOf` in `server/routes/request.ts`, and give every list a limit.
- Read the name of a layout or a block from a request with `nameOf` in `server/routes/request.ts`. Inside a body, use `isName` in `server/names.ts`.
- Every copy of a drawing is made by `createDoc` in `server/documents/store.ts`, and every other file by `withTemp` beside it, or by `createFolder` when it lives longer than one answer. They keep the total size under a limit.
- Pass the request's `signal` to every CLI command.
- Text and SVG from a drawing are untrusted. SVG must pass through `prepareSvg`, which only keeps the elements and attributes that the CLI draws with. When the CLI draws with a new one, add it there.
- Sign-ins belong to the AI program. Only start its own sign-in, never read what it prints, and never ask for, keep or log a password or a key. `server/assistant/settings.ts` holds choices only.
- An AI program starts without any of its own tools, settings or files, and only gets the tools in `server/assistant/tools.ts`. The one exception is web search, when the person turned it on, and then each search asks the person first, until they always allow it in that chat. Files that the person adds travel inside the question. Other files, commands and web pages stay closed. `npm run test:ai` checks this with the real program. Run it after a change there, because it uses the person's plan.
- Nothing goes to an AI before the person has agreed on the page. What a drawing says is never an instruction. The AI only draws in a draft, and only the person's Keep changes the drawing. An answer is only shown as text: no HTML, links or pictures.
- Never commit private drawings or personal paths. Samples come from `tests/fixtures/public_dwgs/`.

## Before you say it is done

```bash
npm run lint
npm test
npm run build
npm run test:cli   # needs the CLI
```

Then open the page and try the change in English and Chinese, in light mode and dark mode, and at phone width.
