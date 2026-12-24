# Web UI roadmap

This is the plan for `web/` only. The plan for the CLI is in [docs/roadmap.md](../../docs/roadmap.md).

**Goal:** edit a drawing in the page the way AutoCAD does, with the `maiyulao-cad` CLI doing all the CAD work.

## How editing works

- Every edit goes through `maiyulao-cad annotate --edit`. The page never changes a DWG or DXF itself.
- The CLI writes a new file for each edit, so the original is never changed. Undo and redo step between these copies.
- The page shows a preview while the mouse moves. The CLI makes the real change after the click.
- If the CLI lacks an edit, add it to the CLI. Do not add a second CAD engine here.

## Steps

Each step is finished, checked and committed before the next one starts.

### 1. Editing base

- [x] Keep a working copy for each open drawing, and remove old copies
- [x] Undo and redo
- [x] Delete, move and copy the selected objects
- [x] Preview while moving
- [x] Ortho (F8), and typing a length beside the cursor
- [x] A bar at the bottom for the drawing aids
- [x] Save as a new file, and warn before closing with unsaved changes
- [x] Explain clearly when the CLI refuses an edit
- [x] Stop CLI jobs that are no longer needed

### 2. Drawing

- [x] Line, polyline, rectangle, circle, arc and text
- [x] Object snap while drawing
- [x] Type a point, such as `100,50` (came with step 1)
- [x] Grid (F7), snap to grid (F9) and polar tracking (F10)
- [x] Object snap tracking (F11)
- [x] Choose the current layer

The grid has no fixed spacing. Its step grows and shrinks with the zoom, and snap uses the lines you can see.

### 3. Changing shapes

- [x] Rotate, scale, mirror and offset
- [x] Trim, extend, break and join
- [x] Fillet, chamfer and array, in rows or around a point

Trim and extend work like AutoCAD's quick mode: every line can cut, a line that nothing crosses is erased, and Shift swaps the two commands.

### 4. Command line

Most of this came with step 1. Each new command adds its own names and prompts.

- [x] Type AutoCAD commands and short names, such as `M`, `CO` and `DI`
- [x] Show what the command needs next
- [x] Space or Enter repeats the last command
- [x] Go through all commands once more when steps 2 and 3 are done
- [x] Zoom into a box, and go back to the last view
- [x] `ALL` and `P` while a command selects objects
- [x] Undo at any time, also while the CLI still works on the last change

While a command runs, only its own answers work, so press Esc before typing another command. Short names of AutoCAD commands that are not here, such as `S` for Stretch, do not start a different command.

More commands follow in step 6.

### 5. Properties

- [x] Change the layer, colour, line type and line weight
- [x] Change text
- [x] Show or hide line weights

The card of the selected objects works like AutoCAD's Quick Properties. The layer menu at the top also shows and changes the layer of what is selected. As in AutoCAD, line weights are only visible when the drawing says so or after `LW`.

New objects follow their layer, until you choose something else after `PR`.

### 6. More AutoCAD commands

This comes before the AI, because the AI draws with the same commands.

**6a. The CLI can already do these**

- [x] Dimension: linear, aligned, radius, diameter and angular
- [x] Hatch, with a solid fill or a pattern
- [x] Ellipse
- [x] Leader, with and without text
- [x] Justify for new text
- [x] A colour, line type and line weight for new objects
- [x] Change the texts that belong to a block, such as those in a title block
- [x] Trim and extend many lines at once by dragging over them

| Command | Type | What to know |
|---|---|---|
| Dimension | `DIM`, `DLI`, `DAL`, `DRA`, `DDI`, `DAN` | `DIM` measures between two points. Its options do the other kinds |
| Hatch | `H` | Click inside a closed area. The options change the pattern, scale and angle |
| Ellipse | `EL` | |
| Leader | `LE` | Press Enter after the last point to type the text |
| New objects | `PR` with nothing selected | Also chooses the dimension style |
| Texts of a block | Select the block, then `ED` or a double-click | |

What does not work yet:

- The edges of a hatch can be lines, polylines, arcs and circles, but not ellipses or splines.
- A hatch lies on top of what is already there. The CLI cannot send it to the back yet. Asked for in [#509](https://github.com/daugf2527/maiyulao-cad/issues/509).
- A hatch does not follow its outline when that changes. The CLI can link the two since 12.3.0 ([#505](https://github.com/daugf2527/maiyulao-cad/issues/505)), and the page can follow. It still refuses to move only some of the outlines, which is asked for in [#542](https://github.com/daugf2527/maiyulao-cad/issues/542).
- The text of a dimension is as high as its style says. Many drawings only have a style with very small text, and the CLI cannot add one yet. The page says so. Asked for in [#508](https://github.com/daugf2527/maiyulao-cad/issues/508).
- The page works out where the text of a dimension goes, because the CLI puts it on the line when the style has a scale. Reported in [#507](https://github.com/daugf2527/maiyulao-cad/issues/507).
- The CLI counts the scale of a hatch pattern twice. The page makes up for it, so the lines are as far apart as they should be, but the file then says the square root of the scale. Reported in [#541](https://github.com/daugf2527/maiyulao-cad/issues/541).
- A fill can have up to 4,096 points and 256 holes. The page says so when an area has more, or when finding it takes too long.
- A block text with several lines, or in a dynamic block, cannot be changed.

**6b. The CLI must learn these first**

| Command | Asked for in |
|---|---|
| Stretch | [#495](https://github.com/daugf2527/maiyulao-cad/issues/495) |
| Explode | [#496](https://github.com/daugf2527/maiyulao-cad/issues/496) |
| Fillet and chamfer for polylines and arcs | [#488](https://github.com/daugf2527/maiyulao-cad/issues/488) |
| Offset with sharp corners | [#489](https://github.com/daugf2527/maiyulao-cad/issues/489) |
| Changes on layout sheets | [#494](https://github.com/daugf2527/maiyulao-cad/issues/494) |
| Polylines with a width, and text inside tables | Not asked yet |

### 7. AI

There are two ways to work with an AI. Both use an AI program that people already have and are signed in to. The page never asks for an API key and never stores one.

| | Simple viewer | Full web UI |
|---|---|---|
| For | People who work in Claude Code or Codex | People who draw in the page |
| The AI | Starts in their own terminal and uses the CLI's own tool for AI, `maiyulao-cad mcp` | A chat beside the drawing |
| The page | Only shows the drawing | Everything: draw, change, measure and export |

**7a. Simple viewer**

It is this same page without the tools for editing, so there is no second viewer to look after. The AI saves a drawing in a folder, and the page shows it.

- [ ] Start the page on a folder with one command
- [ ] Show the newest drawing in the folder by itself, each time the AI saves
- [ ] New and changed parts appear at once, with an orange glow that fades
- [ ] Keep your zoom and position when a new version arrives
- [ ] Only read drawings in that folder, and never change them

**7b. Chat in the page**

The page starts your AI program and shows the chat beside the drawing. The helper gives it tools over the Model Context Protocol (MCP), so there is nothing to connect yourself. A program is only listed after a test shows that its own tools for files and commands are off.

| Program | How the helper talks to it |
|---|---|
| Claude Code | Its Agent SDK or command line. Read Anthropic's sign-in rules for other apps first |
| Codex | Its own app server. Its ChatGPT sign-in is not allowed for a hosted or commercial service |
| OpenCode, also with a DeepSeek key | Agent Client Protocol (ACP) |
| DeepSeek Harness (`dsh`) | ACP. It is a developer preview, so it may still change |

- [ ] The AI answers questions about the open drawing with real numbers from the CLI
- [ ] The AI selects objects and zooms to them
- [ ] Say before the first use that names, texts and numbers from the drawing go to the AI company
- [ ] Claude Code
- [ ] Codex
- [ ] ACP, with OpenCode and DeepSeek Harness

**7c. Live building**

The AI hands its steps to the page, which draws them live as a draft. The CLI makes the draft in a copy of the drawing. Your drawing only changes when you press Keep.

- [ ] A cursor for the AI, with its name, that moves and draws each step as it comes
- [ ] A region around the place where it draws. The view zooms to it, and lets go when you zoom or pan yourself
- [ ] New shapes: lines, polylines, rectangles, circles, arcs and text
- [ ] Changes to objects: move, copy, rotate, erase and change properties
- [ ] Stop at any time, then Keep or Undo. What is kept is one undo step
- [ ] Zoom and pan while the AI draws. Your own changes wait until it is done or stopped

**7d. A team of agents**

One agent draws what the parts share, such as the outer walls. Then each agent draws its own region at the same time, each with its own cursor.

- [ ] Show the regions on the drawing first, and start only after a yes, because every agent uses up part of your AI plan
- [ ] Up to 4 agents
- [ ] An agent can only change things inside its own region, and regions never overlap
- [ ] Keep or Undo for each region. Each kept region is one undo step
- [ ] A click on an agent zooms to its region

**7e. Live building in the simple viewer**

The viewer only gets saved files, so it plays back what is new after each save. It uses the cursor from 7c.

- [ ] Draw the new parts one by one, with a moving cursor
- [ ] Show the files of several agents together, each with its own cursor, name and colour

**It must stay light**

- Without an AI, no code for it is loaded and no AI program runs. What the page starts stops after 5 minutes without a message.
- The drawing stays at 60 frames a second while the AI draws, while an answer comes in, and while new parts glow.
- The AI's cursor moves without React, as yours does. New shapes that follow each other go to the CLI as one edit, because each edit of a large drawing takes 2 to 3 seconds.
- The cursor never makes the AI slower. When steps wait, it moves faster.
- The AI gets a short summary of the drawing and asks for more. It never gets the whole drawing.

### 8. A folder for your work

Now the helper keeps its copies in a temporary folder and deletes them when it stops. A saved drawing goes to the browser's downloads.

- [ ] A folder for drawings and exports. The first choice is `Maiyulao CAD` in Documents, and you can choose another one
- [ ] Save writes there, and never over the original without asking
- [ ] Recent drawings on the start page
- [ ] Unsaved work comes back after a crash
- [ ] The copies for undo stay in the temporary folder, so Documents only has files that you want

## Where the tools are

- **Under the header:** every tool in one row, in the groups View, Draw, Modify and Measure, with the current layer at the right end. Tools without room move into a menu at the end of the row.
- **Beside the file name:** undo and redo.
- **At the bottom:** zoom on the left, the command line and messages in the middle, the drawing aids on the right.

If the row gets too full, a whole group can move to a bar at the side. The groups are in `src/features/viewer/tools.ts`.

## The drawing aids

They work like AutoCAD's status bar, but only buttons that work are shown. Each button arrives with the step that needs it.

These are left out because they have little use here: annotation scale, isometric drawing and the annotation monitor.

## Known limits

Nearly all of these come from the CLI itself. Only the trouble with older files is partly in its library, `acadrust`. They were measured with version 12.0.0 on the 15 drawings in `tests/fixtures/public_dwgs/`, in December 2026.

| Limit | Measured |
|---|---|
| Some files cannot be edited: those with external references, and some older versions | A new line was accepted in 12 of 15 drawings. Asked for in [#449](https://github.com/daugf2527/maiyulao-cad/issues/449) |
| Some objects are protected, such as those linked to a dimension or a hatch | 129 of 209 objects could be moved, trying up to 25 in each drawing. Asked for in [#443](https://github.com/daugf2527/maiyulao-cad/issues/443). A change of only the layer or colour is refused too: [#486](https://github.com/daugf2527/maiyulao-cad/issues/486) |
| Erasing is refused in many drawings, because their drawing order points to the object | All 497 objects in `blocks_and_tables_-_metric.dwg` were refused, and the lines tried in `canteen.dwg`. Fixed in the CLI after 12.2.0 ([#440](https://github.com/daugf2527/maiyulao-cad/issues/440)) |
| One edit changes up to 1,024 objects | The CLI's own limit. Raised after 12.2.0 ([#442](https://github.com/daugf2527/maiyulao-cad/issues/442)). The page can follow when that version is out |
| A refusal names only one protected object | The helper tries smaller groups to find the rest. Asked for in [#441](https://github.com/daugf2527/maiyulao-cad/issues/441) |
| Other changes are refused for the same reasons, and for objects with extra data from other programs | Rotate worked for 31 of 64 objects, mirror 25 of 64, offset 23 of 64 and break 21 of 55, in 8 drawings. For mirror, extra data is the most common reason. Asked for in [#487](https://github.com/daugf2527/maiyulao-cad/issues/487) |
| Text cannot be mirrored, and cannot be copied around a point | The CLI mirrors only lines, arcs, circles, polylines and plain blocks. Asked for in [#453](https://github.com/daugf2527/maiyulao-cad/issues/453) |
| Fillet and chamfer only take two straight lines on one layer | Polylines and arcs are refused. A fillet with radius 0 also joins lines on different layers. Asked for in [#488](https://github.com/daugf2527/maiyulao-cad/issues/488) |
| Offsetting a polyline outwards makes round corners | AutoCAD makes sharp ones. Asked for in [#489](https://github.com/daugf2527/maiyulao-cad/issues/489) |
| Lines inside a block cannot cut other lines, and cannot be cut | They belong to the block. Asked for in [#490](https://github.com/daugf2527/maiyulao-cad/issues/490), for cutting only |
| The CLI gives a layer's colour only as one of AutoCAD's 255 numbers | A layer with its own RGB colour is white in the layer lists and in the preview. The finished object has the right colour. Asked for in [#491](https://github.com/daugf2527/maiyulao-cad/issues/491) |
| A colour or line weight cannot go back to By layer | The CLI only takes a number for them. Undo does work, and a line type can go back. Asked for in [#450](https://github.com/daugf2527/maiyulao-cad/issues/450) |
| Only line types that are already in the drawing can be chosen | The CLI does not load new ones. Asked for in [#492](https://github.com/daugf2527/maiyulao-cad/issues/492) |
| Text with several lines needs CLI 12.2 | Version 12.0.0 only changes text of one line. It works in 12.2.0 |
| Changing a text with several lines removes the fonts and colours inside it | The CLI writes plain text. The page says so first. Asked for in [#493](https://github.com/daugf2527/maiyulao-cad/issues/493) |
| The CLI does not tell an object's own colour, line type and line weight | The helper reads them from the DXF copy that the CLI writes. That took 1.2 seconds for `canteen.dwg`, and nothing waits for it. Asked for in [#452](https://github.com/daugf2527/maiyulao-cad/issues/452) |
| Large drawings take longer | An edit and redraw took about 0.1 seconds for a 57 KB file, and 2 to 3 seconds for a 2.5 MB file |

Only objects in Model can be edited. Layout sheets are for viewing. Asked for in [#494](https://github.com/daugf2527/maiyulao-cad/issues/494).
