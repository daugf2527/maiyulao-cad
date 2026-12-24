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

Not here yet:

- Trimming many lines at once by dragging over them
- Width in polylines, and justify in text
- Commands that the CLI does not have, such as Stretch and Explode
- Commands that the CLI could already do, such as Hatch, Ellipse, Dimension and Leader

### 5. Properties

- [x] Change the layer, colour, line type and line weight
- [x] Change text
- [x] Show or hide line weights

The card of the selected objects works like AutoCAD's Quick Properties. The layer menu at the top also shows and changes the layer of what is selected. As in AutoCAD, line weights are only visible when the drawing says so or after `LW`.

Not here yet:

- A colour or line type for new objects. They follow the layer
- Text inside blocks and tables

## Where the tools are

- **Under the header:** every tool in one row, in the groups View, Draw, Modify and Measure, with the current layer at the right end. Tools without room move into a menu at the end of the row.
- **Beside the file name:** undo and redo.
- **At the bottom:** zoom on the left, the command line and messages in the middle, the drawing aids on the right.

If the row gets too full, a whole group can move to a bar at the side. The groups are in `src/features/viewer/tools.ts`.

## The drawing aids

They work like AutoCAD's status bar, but only buttons that work are shown. Each button arrives with the step that needs it.

These are left out because they have little use here: annotation scale, isometric drawing and the annotation monitor.

## Known limits

These come from the CLI. They were measured with version 12.0.0 on the 15 drawings in `tests/fixtures/public_dwgs/`, in December 2026.

| Limit | Measured |
|---|---|
| Some files cannot be edited: those with external references, and some older versions | A new line was accepted in 12 of 15 drawings |
| Some objects are protected, such as those linked to a dimension or a hatch | 129 of 209 objects could be moved, trying up to 25 in each drawing. Asked for in [#443](https://github.com/daugf2527/maiyulao-cad/issues/443) |
| Erasing is refused in many drawings, because their drawing order points to the object | All 497 objects in `blocks_and_tables_-_metric.dwg` were refused, and the lines tried in `canteen.dwg`. Fixed in the CLI after 12.2.0 ([#440](https://github.com/daugf2527/maiyulao-cad/issues/440)) |
| One edit changes up to 1,024 objects | The CLI's own limit. Raised after 12.2.0 ([#442](https://github.com/daugf2527/maiyulao-cad/issues/442)). The page can follow when that version is out |
| A refusal names only one protected object | The helper tries smaller groups to find the rest. Asked for in [#441](https://github.com/daugf2527/maiyulao-cad/issues/441) |
| Other changes are refused for the same reasons, and for objects with extra data from other programs | Rotate worked for 31 of 64 objects, mirror 25 of 64, offset 23 of 64 and break 21 of 55, in 8 drawings |
| Text cannot be mirrored, and cannot be copied around a point | The CLI mirrors only lines, arcs, circles, polylines and plain blocks. Asked for in [#453](https://github.com/daugf2527/maiyulao-cad/issues/453) |
| Fillet and chamfer only take two straight lines on one layer | Polylines and arcs are refused. A fillet with radius 0 also joins lines on different layers |
| Offsetting a polyline outwards makes round corners | AutoCAD makes sharp ones |
| Lines inside a block cannot cut other lines, and cannot be cut | They belong to the block |
| The CLI gives a layer's colour only as one of AutoCAD's 255 numbers | A layer with its own RGB colour is white in the layer lists and in the preview. The finished object has the right colour |
| A colour or line weight cannot go back to By layer | The CLI only takes a number for them. Undo does work, and a line type can go back. Asked for in [#450](https://github.com/daugf2527/maiyulao-cad/issues/450) |
| Only line types that are already in the drawing can be chosen | The CLI does not load new ones |
| Text with several lines needs CLI 12.2 | Version 12.0.0 only changes text of one line. It works in 12.2.0 |
| Changing a text with several lines removes the fonts and colours inside it | The CLI writes plain text. The page says so first |
| The CLI does not tell an object's own colour, line type and line weight | The helper reads them from the DXF copy that the CLI writes. That took 1.2 seconds for `canteen.dwg`, and nothing waits for it. Asked for in [#452](https://github.com/daugf2527/maiyulao-cad/issues/452) |
| Large drawings take longer | An edit and redraw took about 0.1 seconds for a 57 KB file, and 2 to 3 seconds for a 2.5 MB file |

Only objects in Model can be edited. Layout sheets are for viewing.
