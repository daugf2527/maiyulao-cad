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

- [ ] Keep a working copy for each open drawing, and remove old copies
- [ ] Undo and redo
- [ ] Delete, move and copy the selected objects
- [ ] Preview while moving
- [ ] Ortho (F8), and typing a length beside the cursor
- [ ] A bar at the bottom for the drawing aids
- [ ] Save as a new file, and warn before closing with unsaved changes
- [ ] Explain clearly when the CLI refuses an edit
- [ ] Stop CLI jobs that are no longer needed

### 2. Drawing

- [ ] Line, polyline, rectangle, circle, arc and text
- [ ] Object snap while drawing
- [ ] Type a point, such as `100,50`
- [ ] Grid (F7), snap to grid (F9) and polar tracking (F10)
- [ ] Object snap tracking (F11), last because it is the hardest
- [ ] Choose the current layer

### 3. Changing shapes

- [ ] Rotate, scale, mirror and offset
- [ ] Trim, extend, break and join
- [ ] Fillet, chamfer and array

### 4. Command line

- [ ] Type AutoCAD commands and short names, such as `L`, `M`, `CO` and `TR`
- [ ] Show what the command needs next
- [ ] Space or Enter repeats the last command

### 5. Properties

- [ ] Change the layer, colour, line type and line weight
- [ ] Change text
- [ ] Show or hide line weights

## The bar at the bottom

It works like AutoCAD's status bar, but it only shows buttons that work. Each button arrives with the step that needs it.

These are left out because they have little use here: annotation scale, isometric drawing and the annotation monitor.

## Known limits

These come from the CLI. They were measured with version 12.0.0 on the 15 drawings in `tests/fixtures/public_dwgs/`, in December 2026.

| Limit | Measured |
|---|---|
| Some files cannot be edited: those with external references, and some older versions | A new line was accepted in 12 of 15 drawings |
| Some objects are protected, such as those linked to a dimension or a hatch | 129 of 209 objects could be moved, trying up to 25 in each drawing |
| Large drawings take longer | An edit and redraw took about 0.1 seconds for a 57 KB file, and 2 to 3 seconds for a 2.5 MB file |

Only objects in Model can be edited. Layout sheets are for viewing.
