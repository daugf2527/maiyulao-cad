# Web UI rules

These rules cover `web/` only. The rules in the repository's main `AGENTS.md` still apply here, and win if the two disagree.

## What this is

A local page that shows what the `maiyulao-cad` CLI knows about a drawing. The CLI does all the CAD work. The page never parses a DWG or DXF itself, and files never leave the computer.

## Where things go

| Folder | What belongs there |
|---|---|
| `shared/` | Types that both the page and the helper use |
| `server/` | The helper: it runs the CLI and answers `/api`. `routes/` only reads the request and calls the other folders |
| `src/features/<name>/` | One folder for each feature, with its parts, hooks and tests |
| `src/features/viewer/` | Everything drawn on or done to the drawing: `canvas/`, `measure/`, `selection/`, `notes/` |
| `src/features/workspace/` | Joins the viewer and the panels. The only feature that may import other features |
| `src/ui/` | Small parts with no CAD knowledge, used by two or more features |
| `src/lib/` | Code without React parts that several features use: API, queries, formatting, types |
| `src/assets/brand/` | The original logo, wordmark and loading animation. Do not redraw them |

Tests sit next to the file they test: `snap.ts` and `snap.test.ts`.

## Reuse before writing

- Look in `src/ui/`, `src/lib/` and `shared/` first. If two features need the same thing, move it there instead of copying it.
- Ask the server only through `src/lib/queries.ts`, so the same question is asked once.
- Show loading and errors with `Loaded`, a name with a value with `Fact`, and lengths, areas and counts with `lib/format.ts`.
- Colours and control heights come from the variables in `src/index.css`. Orange is the only accent.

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
- Every `/api` route stays behind `server/guard.ts`.
- Text and SVG from a drawing are untrusted. SVG must pass through `prepareSvg`.
- Never commit private drawings or personal paths. Samples come from `tests/fixtures/public_dwgs/`.

## Before you say it is done

```bash
npm run lint
npm test
npm run build
```

Then open the page and try the change in light mode, dark mode and at phone width.
