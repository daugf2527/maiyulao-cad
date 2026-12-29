# Example gallery

Sixteen complete drawings written with the `cad.Drawing` API, one script each. Every script draws a real engineering drawing in millimetres, saves it, reads it back, and returns the facts it measured (areas, lengths, counts). Use them as starting points for your own scripts, or hand one to an AI as a model of how the API is meant to be used.

Run any of them from the repository root. Each writes its DXF file to the current directory (or to `--workspace <dir>`), and refuses to overwrite a file that is already there.

```sh
maiyulao-cad eval --file examples/gallery/spur-gear.js --json
```

`expected.json` lists the files each script saves and the facts it returns. `rust/cadpeek_rs/tests/cli_examples_gallery.rs` runs every script and checks both, so the gallery stays working as the API changes.

## Architecture

### Two-bedroom apartment floor plan

Draws a 10.8 x 8.4 m two-bedroom apartment with double-line walls built by `cad.booleanPolygons` (union of wall runs minus openings) and hatched, door and window blocks placed with `insert`, room names with areas, and chain plus overall `linearDim` dimensions. After saving it reads the net room outlines back with `doc.loops` and returns the measured room areas.

```sh
maiyulao-cad eval --file examples/gallery/floor-plan-two-bedroom.js --json
```

### Dog-leg stair plan

Draws a half-turn stair in a walled stairwell: riser count, riser height and going are computed from the 3000 mm floor height and the 2R+G rule, treads are drawn in a loop, and a bulged walking-line `polyline` with a tapered arrowhead shows the direction of travel. It annotates with `linearDim` (including a text override) and `mtext`, then counts the nosings back with `doc.segments`.

```sh
maiyulao-cad eval --file examples/gallery/stair-plan.js --json
```

### Door and window schedule

Draws one elevation block per door and window type (frame, leaves, dashed opening triangles on a custom linetype), inserts them in a row on a floor line with size and sill dimensions, and lists types, sizes, counts and areas in a native `table`. The totals are checked against the saved inserts with `doc.inserts`.

```sh
maiyulao-cad eval --file examples/gallery/door-window-schedule.js --json
```

### Surface car park

Lays out four rows of 90-degree bays around two drive aisles using stall blocks with a bay-number `attdef`, accessible bays with hatched transfer zones, a landscape strip and island hatched from `cad.booleanPolygons`, tree blocks, dashed aisle centrelines and flow arrows. It counts standard and accessible bays back from the saved inserts and checks the accessible-bay requirement.

```sh
maiyulao-cad eval --file examples/gallery/parking-lot.js --json
```

## Mechanical

### Spur gear

Draws the front view of an m3, 24-tooth, 20° involute spur gear as one sampled closed polyline, with pitch, base, root and tip circles on their own centre-line/colour layers, a Ø30 bore with DIN 6885 keyway (bulged polyline), linear and diameter dimensions and a gear data `table`. It computes the gear geometry in the script and measures the tip diameter back from the saved outline with `cad.open().entities()`.

```sh
maiyulao-cad eval --file examples/gallery/spur-gear.js --json
```

### Bolted plate with hole table

Draws a 240 × 160 mm mounting plate with rounded corners, 15 holes of four sizes placed as blocks with centre marks (`block`/`insert`, `cad.polarPoints` for the PCD), baseline dimensions from the datum corner, an edge view with hidden lines and a HOLE TABLE built with `table`. It checks edge distances and ligaments with `cad.assert` and returns the hole count and net plate area measured back from the saved file.

```sh
maiyulao-cad eval --file examples/gallery/bolted-plate.js --json
```

### Stepped shaft

Draws a six-step drive shaft side view with end chamfers, shoulder edges, a keyway slot and a centre line on a custom `CENTER` linetype, plus section A-A with an ANSI31 `hatch` over the keyed disc. It adds diameter, chain and overall length dimensions and a title note with `mtext`, then reads the total length and section area back from the saved drawing.

```sh
maiyulao-cad eval --file examples/gallery/stepped-shaft.js --json
```

### Sheet-metal L bracket

Draws the flat pattern of a 2 mm L bracket with bend lines on a dashed `linetype` layer, hole blocks and dimensions, plus a small front view (bulged polyline profile with `radialDim`) and top view. The bend allowance, bend deduction and flat length are computed from thickness, inside radius and K-factor, shown in a bend data `table` and checked against the saved flat outline.

```sh
maiyulao-cad eval --file examples/gallery/sheet-metal-bracket.js --json
```

## MEP and civil

### Plumbing pipe layout

A ground-floor plumbing plan with cold water, hot water and drainage runs as wide polylines on one layer per system, with elbow, tee and valve blocks placed and rotated at the pipe nodes, flow arrows, multileader pipe tags and a legend table. It shows `polyline` widths, `block`/`insert` rotation, `multileader`, `table`, and measures each system's pipe length back with `cad.open().entities()`.

```sh
maiyulao-cad eval --file examples/gallery/pipe-layout.js --json
```

### Electrical single-line diagram

A single-line diagram of an 11-way 400/230 V distribution board: incomer, kWh meter, 63 A main breaker, busbar, outgoing breakers as attributed blocks, cable tags, earth bar, a circuit schedule and a legend. It shows `attdef` with `insert` attributes, `table`, layer lineweights, balances single-phase loads across phases, and totals the breaker ratings read back with `doc.inserts()`.

```sh
maiyulao-cad eval --file examples/gallery/single-line-diagram.js --json
```

### Road cross-section

A typical two-lane road cross-section with a 2.5 % cambered carriageway, kerbs, 2 % footpaths, four pavement layers and the subgrade each hatched in its own pattern, level marks from an attributed block, slope arrows and width and thickness dimensions. It shows `hatch` patterns, a custom `linetype`, `linearDim` with `dim_line_point`, `multileader` callouts, and measures the asphalt area back from the saved hatches.

```sh
maiyulao-cad eval --file examples/gallery/road-cross-section.js --json
```

### Site survey grid

A site survey sheet on a 10 m local coordinate grid with spot levels as POINT entities from a fixed observation list, tree, manhole and benchmark symbols, a boundary polyline labelled with computed whole-circle bearings and distances, coordinate and traverse tables and a north arrow. It shows `point` with point display settings, rotated `text`, `table`, `mtext`, and checks the boundary area and perimeter with `doc.loops()`.

```sh
maiyulao-cad eval --file examples/gallery/survey-grid.js --json
```

## Sheets and workflows

### A3 title sheet

Draws a 3 x 2 bay column grid with grid bubbles and chain dimensions, defines an A3 layout with a locked 1:100 viewport, then reopens the file and adds the sheet border, ISO 5457 zone marks (8 x 6), an attributed `TITLE_A3` title block and a native revision table to paper space through `beginEdit()` / `add({ layout })` / `commit()`. Shows `layout()`, `axisGrid()`, `block()` with `attdef`, and reads the sheet back with `viewports()` and `inserts()`.

```sh
maiyulao-cad eval --file examples/gallery/a3-title-sheet.js --json
```

### Annotation symbol library

Draws a library sheet of six attributed annotation blocks (north arrow, section mark, level mark, grid bubble, revision tag, detail callout) in a labelled 3 x 2 grid, with a native table listing every attribute tag, prompt and default. Shows `block()` with `attdef`, solid hatches inside blocks, `insert()` with `attrs` and `table()`, and checks each attribute value back with `inserts()`.

```sh
maiyulao-cad eval --file examples/gallery/symbol-library.js --json
```

### Revise a drawing

Draws a small bedroom plan, then reopens it with `cad.open` and relocates the door 600 mm east in one transaction: `move` for the door block and jambs, `set` for the wall face lines, the offset dimension and the door note, plus a revision cloud and note. It saves the source and the revised file and verifies the opening width, wall length and dimension values with `segments()` and `dimensions()`.

```sh
maiyulao-cad eval --file examples/gallery/revise-drawing.js --json
```

### Quantity takeoff

Draws a 12 x 8.4 m floor slab with a service void, eight rooms as closed outlines on `AREA`, finish hatches on `FIN-TILE`, `FIN-TIMBER` and `FIN-VINYL`, and a room schedule table. It then reopens the drawing and measures room areas and perimeters with `loops()`, finish areas with `booleanPolygons()` over `entities({ type: "HATCH" })` and skirting lengths from hatch `perimeter`, and checks the schedule against the measured areas.

```sh
maiyulao-cad eval --file examples/gallery/quantity-takeoff.js --json
```
