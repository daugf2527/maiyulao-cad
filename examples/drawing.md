# Create an editable 2D drawing

## Run a drawing script

Run `maiyulao-cad eval` locally with a script you write yourself. No model or MCP client is required.
For MCP, start `maiyulao-cad mcp`. Its single tool, **`cad_eval`**, runs the same JavaScript or TypeScript.
Use `--workspace <dir>` on either command to choose the directory for drawing files.
The default is the directory where the command started.

```sh
maiyulao-cad eval --dts
maiyulao-cad eval --file examples/apartment.js --json
maiyulao-cad eval --file examples/flange-sketch-ir.js --json
```

The first command prints the API declarations. In MCP, pass `{"code":"return cad.help();"}` (<=2 KiB index) or `{"code":"return cad.dts();"}` (full declarations) to `cad_eval`.
For the other two commands, run from the repository root or pass the contents of each script as the tool's `code` string.

- `new cad.Drawing({ units: "mm" })` for building geometry with methods such as `.ellipse()`, `.spline()` and `.hatch()`. Use `.raw(entitySpec)` for an individual declarative entity.
- `cad.create(fullSpec, out)` for a whole drawing specification, including `linetypes`, `dimension_styles`, `text_styles`, `layouts` and `operations`.
- `cad.open(path)` + `.beginEdit().move(...).protect(...).commit(out)` for safe transactional edits.
- `new cad.Sketch()` for 2D constraint solving and `new cad.ConstructionIR()` for parametric dependency graphs with rollback assertions.

## Move a door and both wall ends

Run the [opening example](relocate-opening.js) from the repository root with fresh output paths.

```sh
maiyulao-cad annotate --create examples/apartment.json -o source.dwg --json
maiyulao-cad eval --workspace . --file examples/relocate-opening.js --json
```

The script writes `moved.dwg`. It selects the south Door900 instance in Model space, moves it 300 mm to the right, and edits two wall outlines and four interior lines in one transaction. Check the seven modified handles in `result.receipt.closed_world`. The example assumes the apartment's layers, millimeter units, straight walls and unrotated door. It rejects ambiguous matches and unresolved obstructions. Use `preview:true` in the final request to inspect the plan without publishing.

The underlying `cad.edit` operation `{op:"stretch_rect_edge", handle_hex, axis:"x", edge, destination}` changes the two vertices at an exact existing X coordinate. Use `axis:"y"` for Y. Both coordinates are absolute in the polyline's own plane. The entity must be a closed, four-vertex, axis-aligned LWPOLYLINE with straight sides. The opposite edge stays fixed. A missing edge, unchanged position, collapse or inversion fails the transaction. Include related entities explicitly in the plan.

## Create a drawing from JSON

The CLI reads a drawing specification directly with `annotate --create`.
Run these commands from the repository root. Use `maiyulao-cad annotate --help` for the available options.

```sh
maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json
maiyulao-cad render apartment.dwg -o plan.jpg --theme dark --max-px 1000 --max-kb 96
maiyulao-cad measure apartment.dwg --loops --layer AREA --json
```

The [apartment](apartment.json) has a 10,000 × 7,200 mm exterior outline. Its AREA layer measures 72 m² including walls. Measuring every layer would also include furniture and other closed geometry. Six linear dimensions come from the specified coordinates. They check internal consistency only. They cannot validate a real site measurement.

Use a new path ending in `.dwg` or `.dxf`. Use `--create -` to read JSON from stdin. To revise a plan, change the input and choose a new output path. For review notes on existing files use the separate `annotate <source> -o <copy> --note ...` mode.

A native CAD point uses `{"type":"point","at":[12.5,-3.25]}` (Model XY, Z=0).
To set its marker style for CAD viewers, specify optional drawing-level
`point_display_mode` (`$PDMODE`) and `point_display_size` (`$PDSIZE`) values in
the create specification. The settings apply to all POINT entities in the file
and do not change this tool's render preview. You can also add a point in an
edit operation with `{"op":"add","type":"point","at":[12.5,-3.25]}`, which
keeps the existing drawing's point display settings.

`start`/`end` are accepted for `from`/`to` in `line`, `rect` and `dimension`, and
`text` for `value` in `text`, `mtext` and `multileader`. The same aliases work in
`add` and `set` edit operations. Use one spelling per field; giving both is an error.

## Draw a dimensioned outline

Save this script as `outline.js` and run `maiyulao-cad eval --file outline.js`.
For MCP, send the same script as the `code` string of `cad_eval`.

```js
// outline.js
const spec = {
  "units": "mm",
  "layers": [{"name": "AREA", "color": 4}],
  "dimension_height": 120,
  "entities": [
    {"type": "rect", "layer": "AREA", "from": [0, 0], "to": [4000, 3000]},
    {"type": "dimension", "axis": "x", "from": [0, 0], "to": [4000, 0], "offset": -450}
  ]
};
return cad.create(spec, "outline.dxf");
```

Check `result.readback_verified` in the eval output. Run
`maiyulao-cad query outline.dxf --layout Model --include-points --json` to inspect
the closed 4,000 × 3,000 mm polyline on AREA and the 4,000 mm width dimension.
Use a new output name for each run.

For `annotate --create`, save only the JSON object assigned to `spec`.
Python accepts the same object as a dictionary. Here is how to use an existing JSON file.

```python
import json
from pathlib import Path
from cadpeek import create_drawing

spec = json.loads(Path("examples/apartment.json").read_text(encoding="utf-8"))
print(create_drawing(spec, "apartment.dxf"))
```

## Save one drawing as DXF and DWG

Call `save()` once for each file. You do not have to draw again.
Each save writes the whole drawing, for small and for large drawings.

```js
// both-formats.js
const d = new cad.Drawing({ units: "mm", dimension_height: 120 });
d.rect(0, 0, 4000, 3000);
d.linearDim([0, 0], [4000, 0], { offset: -450 });
d.save("room.dxf");
return d.save("room.dwg");
```

```js
// large-grid.js
const d = new cad.Drawing({ units: "mm" });
for (let i = 0; i < 5000; i++) d.line(0, i * 10, 1000, i * 10);
d.save("grid.dxf");
return d.save("grid.dwg");
```

`save()` never replaces a file. If the name is taken, save the same object again with a new name.

```js
// new-name.js
const d = new cad.Drawing({ units: "mm" });
d.circle(0, 0, 50);
let name = "part.dxf";
for (let n = 2; ; n++) {
  try {
    return d.save(name);
  } catch (e) {
    if (!e.message.includes("output already exists")) throw e;
    name = "part-" + n + ".dxf";
  }
}
```

- You can draw more after a save and save again under a new name.
- After a failed save, correct the path or the version, or add what was missing, for example a linetype or a block.
  Then save the same object again. If an object, block, style or operation itself is invalid, you cannot remove it:
  close the drawing and draw it again.
- Without `dimension_height`, each save chooses the default height from the dimensions drawn so far.
  Set `dimension_height` if all files must use the same height.
- Handles can differ between the files, for example after you draw more. Do not use a handle from one file in another.
- Call `toSpec()` before the first `save()`. It is not available after `save()`, after `autoLayoutLabels()`,
  or when a drawing reaches 2048 objects.
- Saved drawings stay open. There are two limits: 8 open drawings, and 500000 objects together in the drawings on which
  you called `save()`. Above a limit, the oldest saved drawings without new changes are released. Their files stay, but
  you cannot use these objects again.
- Drawings with a failed save or with new changes are never released, and they do not count toward the 8.
  If they hold more than 500000 objects together, the script ends with `HEAP_LIMIT_EXCEEDED`.
  It also ends at a 9th open drawing without any `save()`. A drawing opens at 2048 objects.
  Call `close()` when you are done with a drawing.

## Draw an opening and edit it without a query

```sh
maiyulao-cad annotate --create examples/opening.json -o opening.dxf --json
maiyulao-cad query opening.dxf --group-by layer --layout Model --json
```

[opening.json](opening.json) constructs two 6000 mm lines 240 mm apart, cuts a
900 mm opening and dimensions it. `create` takes `entities`, `operations`, or
both, in that order. `edit` takes the preceding output's `snapshot_version`
and `operations`. Use the **new output file** as the next input. A failed
operation publishes nothing. MCP clients must check `result.isError` before
using the JSON in `result.content[0].text`; a tool error is not a transport
exception.

```python
from pathlib import Path
import json
from cadpeek import create_drawing, edit_drawing

spec = json.loads(Path("examples/opening.json").read_text())
r = create_drawing(spec, "first.dxf")
h = {e["id"]: e["handle_hex"] for e in r["entities"]}
start = {"snap": "endpoint", "of": h["door_right"], "end": "start"}
end = {**start, "end": "end"}
operations = [
    {"op": "move", "handle_hex": h["door_right"], "etype": "LINE", "delta": [100, 0]},
    {"op": "set", "handle_hex": h["lower.1"], "from": start},
    {"op": "set", "handle_hex": h["upper.1"], "from": end},
    {"op": "set", "handle_hex": h["width"], "to": start, "offset": -600},
]
r2 = edit_drawing("first.dxf", {"snapshot_version": r["snapshot_version"],
                              "operations": operations}, "wider.dxf")
```

`entities` lists surviving new Model entities, with zero-based input index,
type and `handle_hex`. `changes` lists operations, including intermediate
results. `id` aliases are request-local; `ref` names a previous result.
In `edit`, use `handle_hex` for an existing target; `of`, `against`, `to`
(extend) and `refs` also accept source handles. Use unambiguous non-hex aliases.
All coordinates are original Model XY. A snap reads the current geometry
once, **not** a persistent constraint. Shared block children and xrefs are
not editable targets.

| Command | Native operation |
| --- | --- |
| `add` | Entity fields as in `create`; optional `id` |
| `offset` | LINE, ARC, CIRCLE or LWPOLYLINE; positive `distance`, `side` left/right relative to drawing direction. ARC/CIRCLE also accept inside/outside. |
| `trim` | Finite curves in `against` and a `pick` in the interval to remove. First survivor retains the source handle. For a split, `result_handles` and aliases `id.0`, `id.1` follow source direction. |
| `extend` | Extend a LINE, ARC or end segment of an open LWPOLYLINE to the first hit on finite curve `to`; specify `end` start/end when both are possible. |
| `break` | Project `at` (alias `from`) and optional `to` onto the curve. One interior point splits an open path; two interior points remove a gap. Closed curves require two points and remove the forward interval. |
| `fillet` | `refs` or `handles`, `radius` in model units. Two objects: LINE or ARC with LINE or ARC, or a LINE with the end segment of an open LWPOLYLINE. One LWPOLYLINE: `picks` on two neighbouring segments, or `"all": true`. A positive radius gives a native tangent ARC, or a bulge in a polyline. Zero trims/extends to a sharp corner. |
| `chamfer` | As `fillet` without ARC, with positive setbacks `distance` for the first object and optional `distance2` for the second (defaults to the first). Creates a LINE, or a straight segment in a polyline. |
| `mirror` | `refs` or `handles`, `axis` of two XY points. `keep_source` defaults to true. False updates in place, without new handles. LINE, ARC, CIRCLE, LWPOLYLINE, TEXT, MTEXT and static INSERT. Text stays readable unless `MIRRTEXT` is 1 in the drawing. |
| `array` | One `ref` or `handle_hex`, `rows`, `cols`, signed Model XY `spacing:[dx,dy]`. Row-major, original included as cell zero. Independent copies, not an associative array. Same types as `mirror`. |
| `join` | `refs` or `handles` in chain order, optional endpoint `tolerance` in drawing units. Compatible LINE, ARC and open LWPOLYLINE inputs become one LWPOLYLINE with signed bulges. With `"result": "line"`, LINEs on one straight line become the first LINE instead. |
| `draw_order` | `refs` or `handles`, and either `to` (`"back"` or `"front"`) or `below`, a list of objects to place them just behind. See [Draw order](#draw-order). |
| `bind_parameter` | Bind a named `parameter` on a linear dimension to explicit `targets` (see example below). |
| `set_parameter` | Address the driver by `handle_hex` and supply `parameter` and positive `value` in Model units. |
| `set` | Layer, color, lineweight, linetype (`"ByLayer"` returns a property to the layer); LINE from/to; TEXT, MTEXT or MULTILEADER value. For a private, regenerable XY linear dimension: text_override, offset, from/to. Shared or nonstandard dimension graphics are refused. `attributes` of an INSERT need their own `set`. A `set` with only layer, color, lineweight or linetype also accepts objects linked by constraints, hatches, groups or dimensions, any DIMENSION and any block reference: geometry and links stay as they are. A DIMENSION that shares its graphics block with another one cannot change layer. A HATCH also takes new fill and boundary fields, see [Edit a hatch](#edit-a-hatch). A polyline or a spline also takes shape fields, see [Edit a polyline or a spline](#edit-a-polyline-or-a-spline). |

To read the values a `set` changes, add `--include-properties` to `query`
(`cad.query(path, {include_properties: true})` in a script or `include_properties=True` in Python). Each row then has
`"own": {"color": "ByLayer", "linetype": "ByLayer", "lineweight": 50}`: what the
object named by `handle_hex` stores, while `aci` and `rgb` stay the resolved
color. `set` takes `"ByLayer"`, `"ByBlock"`, ACI numbers, linetype names and
standard lineweights back as they are. `own` can also hold values that `set` cannot
write: an RGB color (`[r, g, b]`), a color book color (its RGB or ACI value, with the
entry in `color_name`), the color `"None"`, and a lineweight that is not a standard
one. Objects of an external reference have no `own`.
`drawing_properties` lists the linetypes of the drawing and says whether it shows
lineweights (`$LWDISPLAY`).

For crossing lines use `picks` to select the two **retained** sides in input
order. Without picks the intersection must be at or beyond both segments'
endpoints. A connector takes its properties from the first object; both must
be on the same layer without extrusion, or `layer` names the layer of the
connector. That layer must exist; a corner with an ARC, and a polyline that
takes a LINE in, also refuse a locked one, while two LINEs accept it as they
always have. Its `id` names the connector, not the two modified inputs (see
`source_handles`).

An ARC meets a LINE or another ARC in up to eight corners. As with two lines,
a pick selects the retained side of the sharp corner, so it can also be on the
part that the fillet rounds away, but not on the corner point itself. Where
the two objects do not meet even when extended, the retained part starts at
the tangent point. Among the corners that keep both picked parts, the one with
the nearest tangent points is used. A tie is refused, and so is a request
without picks when more than one corner is possible. An ARC grows along its
own circle to reach the corner next to the pick, but only at its end nearer to
the tangent point. The request is refused if that corner needs the other end or
would leave nothing of an object. A farther corner is never used instead. If
another corner fits the picks with both objects as they are, the request is
refused too: use `extend` first, or pick next to that corner. Where the fillet
is half a circle, both ways round are corners, so picks choose between them.

A LINE and an open LWPOLYLINE become one polyline. It keeps its handle and
extended data in either input order, and the LINE is removed
(`removed_handles`). The LINE must have the same properties and no extended
data; only a different layer can be settled, with `layer` as the layer of the
result. The pick on the polyline must be on its first or last segment.

LINE, ARC and LWPOLYLINE objects with the extrusion (0,0,-1) get the same
corner as they show in the drawing and keep their extrusion.

For a sharp corner between two separate objects `id.0` and `id.1` refer to
these two. Nothing is added, so `layer` names nothing there: two LINEs ignore it as
they always have, and a corner with an ARC refuses it. Mirror and array accept LINE, ARC,
CIRCLE, LWPOLYLINE or independent static INSERT. One output uses `id`;
multiple results use `id.0`, `id.1`, etc. Arrays count against the batch's
entity and expanded geometry limits.

A new object keeps the extended data (XDATA) of its source, with positions
and directions in it moved or mirrored along. This covers `copy`, `mirror`,
`array`, `offset` and the second part of a `trim` or `break`. A connector
starts without extended data. Except for `copy`, data with a handle of
another object (code 1005) is refused, and so is an `offset` of data with a
position (code 1011).

```json
{"op":"fillet","refs":["horizontal","vertical"],"radius":80,
 "picks":[[-200,0],[0,200]],"id":"round"}
```

### Edit a hatch

`set` changes an existing HATCH in place, like HATCHEDIT. It takes the same
fields as a new hatch: `pattern`, `pattern_scale`, `pattern_angle` (degrees),
`pattern_lines`, `gradient`, and for the boundary `points`, `bulges`, `holes`,
`hole_bulges`, `edges`, `hole_edges`.

```json
{"op":"set","handle_hex":"32","pattern":"ANSI37","pattern_scale":2,"pattern_angle":45}
```

```js
const tx = cad.open("plan.dwg").beginEdit();
tx.set("32", { pattern: "ANSI37", pattern_scale: 2 });
tx.commit("edited.dwg");
```

Scale and angle are the final values, not factors: setting them twice changes
nothing more. Alone, they also work on a pattern that only the drawing defines.
A new `pattern` keeps the scale, angle and origin of the hatch unless given.
`"pattern":"SOLID"` and `gradient` take no scale or angle. Handle, layer, color,
draw order, hatch style, origin, extended data and links stay as they are.

A new boundary replaces all loops; give `points` or `edges` as for a new hatch.
An associative hatch keeps its links under a new pattern. A new boundary detaches
it from its boundary objects (`degraded_reasons` reports it), and
`commit(out, { strict: true })` refuses instead. Hatches inside blocks, on locked
layers, annotative hatches and MPOLYGON are refused. `expected_old` cannot be
combined with these fields.

A mirrored hatch keeps its old `pattern_angle` while its lines run elsewhere: to
change its angle or pattern, pass both `pattern` and `pattern_angle`. A mirrored
library pattern with symmetric angles (such as `ANSI37` or `NET`) cannot be
recognised this way. A hatch with a normal other than +Z accepts only
`pattern_scale` or `"pattern":"SOLID"`. A linked hatch added in the same edit
takes no new boundary. A gradient needs a drawing of version AC1018 or later.

### Join LINEs into one LINE

`{"op":"join","handles":["2F","30"],"result":"line"}` keeps the first LINE with its
handle and direction and lets it end where the last one ends. The other LINEs are
removed, so `expected_changes` is `{"modified":["2F"],"removed":["30"]}`. Give the
LINEs in chain order; each may be drawn in any direction. A gap, an overlap, a
chain that folds back, another object type, different properties and a bend are
refused. A bend is measured relative to the length of each LINE and of the result,
and rounding far from the origin is allowed. `tolerance` allows a gap or an overlap
of that size between ends, but no bend.
Without `result` a join gives an LWPOLYLINE. `result` cannot be used with
`on_association: "preserve"`, which already keeps the first LINE.

### Edit a polyline or a spline

`set` edits an existing LWPOLYLINE, 2D POLYLINE or SPLINE in place, like PEDIT
and SPLINEDIT. Points
are `[x, y]` in the coordinates the object stores (for a polyline with normal
`(0,0,-1)` X is mirrored). Point numbers count from 0 in the order before the
operation, so an earlier operation in the same request
changes what they name.

| Field | Meaning |
| --- | --- |
| `closed` | Close (`true`) or open (`false`). Both kinds. |
| `reverse` | `true` reverses the direction. Both kinds. |
| `constant_width`, `plinegen` | Polyline: one width for all segments; linetype generation on or off. |
| `vertex_edits` | Polyline: a list of `{"index":n}` with `move`, `bulge`, `width` (`[start,end]`), or with `remove:true`, or with `insert:[x,y]` (before vertex `n`; `n` = vertex count appends). `bulge` and `width` belong to the segment that starts at the vertex; in an insert entry, to the new vertex. |
| `fit_point_edits` | Fit spline: a list of `{"index":n}` with `move`, `insert` or `remove`. |
| `control_point_edits` | Spline: a list of `{"index":n}` with `move` and/or `weight`. |
| `fit_tolerance` | Fit spline: the stored tolerance. The curve still passes through the fit points. |

```json
{"op":"set","handle_hex":"32","closed":true,"vertex_edits":[
  {"index":1,"move":[120,0],"bulge":0.5},
  {"index":2,"remove":true},
  {"index":3,"insert":[60,80]}]}
```

```js
const tx = cad.open("plan.dwg").beginEdit();
tx.set("41", { vertex_edits: [{ index: 1, move: [50, 100] }] });
tx.commit("edited.dwg");
```

One operation moves first, then removes and inserts, then sets bulges and widths,
then closes or opens, then reverses. Moves, widths, bulges, `closed` and `fit_tolerance` are
final values: sending them again changes nothing, unless closing dropped a
repeated vertex and an entry still names it. `insert`, `remove` and `reverse`
act each time they are sent.

A removed vertex leaves a straight segment with the outer widths of the two it
joins. An inserted vertex divides a straight segment and its taper; on an arc
segment, give the `bulge` of both parts (the insert entry and the vertex before
it). An end vertex of an open polyline that is removed and replaced by an
inserted one keeps the widths of the end segment. On a closed polyline, inserts
at `0` and at the vertex count both divide the closing segment, the appended
vertices coming first along it.

Closing a polyline whose last point repeats the first drops the repeat
(`removed_closing_vertex`); a `bulge` or `width` for that vertex is refused. An
edit that would make a new segment of zero length is refused. Both judge places
by exactly equal coordinates: points any distance apart stay two points.

A 2D POLYLINE whose vertices have no width of their own is drawn with its default
widths; after an edit each vertex states its width and the defaults are cleared.

Layer, handle, draw order, elevation, thickness, normal and extended data stay.
Widths and `plinegen` keep every link. A change of shape or direction moves an
associative hatch along where possible; a link that cannot follow, such as a
dimension on a polyline, is detached and reported in `degraded_reasons`, and
`commit(out, { strict: true })` refuses instead. Objects in blocks or on locked
layers are refused, as are 3D polylines, meshes, the vertices of curve-fit or
spline-fit polylines, PEDIT smoothing and conversion of a spline to a polyline.

For a spline, as with a polyline, two stored points or weights are one only when
they are exactly equal. A closed fit spline repeats its first point; numbers do
not count the repeat. A closed spline that stores some control point twice moves
both copies. Closing an open fit spline whose last point equals the first drops
the repeat (`removed_closing_vertex`). Control point edits drop the fit data
(`fit_data_dropped`).

A DXF stores a periodic spline as a clamped one with three more control points,
and point numbers count what is stored. A periodic spline with weights in the
periodic form of a DWG cannot be edited through its control points.

`reverse` turns the stored curve round without computing it again: points and
weights keep their values, and the knots are counted from the other end, so they
can differ in the last bits. A change of fit points or closure computes a fit
spline again from its fit points. If the stored curve is not exactly the one
computed from them (another program, parameterization, tolerance or weights),
this is reported as `spline_refit_replaced_stored_curve` in `degraded_reasons`,
and a strict edit refuses. A fit spline that an earlier `move` or other transform
has shifted can be reported the same way although only round-off differs. Closing
or opening is refused when it would lose uneven knots, and opening is refused
when the ends would still meet.

Opening a closed fit spline takes away the closing point and the end tangent that
belonged to it; the start tangent stays. A closed fit spline with end tangents
runs through its stored fit points, and has a closing segment only if the first
point is stored again at the end. Moving a point of a spline that is not level in
Z clears its planar flag.

A spline that `add` made from `fit_points` holds no fit data, only control points
with each inner knot three times. `fit_point_edits` and `fit_tolerance` are
refused on it; edit its control points. Closing it can be refused because its
knots are uneven, and one added closed without tangents cannot be opened,
because its ends would still meet.

### Split or rejoin an associated straight support

Pass `on_association: "preserve"` on each split or join in a strict DWG edit
(`allow_lossy: false`). The ordinary commands keep their existing behavior.
For example, suppose Model LINE `2F` runs from (0, 0) to (100, 0) and bounds
associative HATCH `33`. Supply the input snapshot version with this request.

```json
{
  "operations": [
    {"op":"break","id":"parts","handle_hex":"2F","at":[40,0],"on_association":"preserve"}
  ],
  "allow_lossy": false,
  "expected_changes": {"modified":["2F","33"],"added":["parts.1"]}
}
```

The first child keeps `2F`. The second gets a new handle. For the inverse
operation open the saved file, obtain its snapshot version and use the actual
second handle from the result (`79` here). Batch aliases expire after the edit.

```json
{
  "operations": [
    {"op":"join","handles":["2F","79"],"on_association":"preserve"}
  ],
  "allow_lossy": false,
  "expected_changes": {"modified":["2F","33"],"removed":["79"]}
}
```

Use an exact interior point in native drawing coordinates. A join needs
compatible collinear LINEs ordered end to start. It keeps the first LINE and
retires the second. Each edited hatch loop must have a distinct matching LINE
per straight edge. Linear and aligned DIMASSOC references can follow the
outer endpoints, including when the same LINE drives a hatch. Both directions
of each link are checked after saving. A join that removes a dimensioned
junction, a gap cut, an ambiguous edge or an unsupported reactor fails before
publication. Re-editing a dimension with solid arrows requires its original
display geometry to match the layout regenerated by acadrust.

### Adjust an associated LINE and edit it again

Use the current snapshot and `allow_lossy: false`. In a strict DWG edit,
you can combine `move` with `on_association: "reconnect"` and any of
`break`, `join`, `trim` or `extend` with `on_association: "preserve"`.
Each step uses the preceding geometry and updated dimensions.
A failed intermediate step aborts the whole sequence, even when the combined
displacement would be valid. The change list records each operation, while
`expected_changes` and `impact` describe the net result after readback.

For example, move a wall by 25 units and then back by 10 in one request.
The second operation can use the first operation's ID.

```json
[
  {"op":"move","etype":"LINE","handle_hex":"32","id":"wall","delta":[25,0],"on_association":"reconnect"},
  {"op":"move","etype":"LINE","ref":"wall","delta":[-10,0],"on_association":"reconnect"}
]
```

For a dimensioned LINE `32` from (0, 0) to (100, 0) with a vertical cutter
`44` crossing at (75, 0), the following sequence shortens it to 75 units.
The second segment exists only during the transaction. It counts toward
the creation budget and appears in the step receipts. Omit it from both
`added` and `removed` in the final change declaration.

```json
[
  {"op":"break","handle_hex":"32","id":"parts","at":[40,0],"on_association":"preserve"},
  {"op":"trim","ref":"parts.1","against":["44"],"pick":[90,0],"on_association":"preserve"},
  {"op":"join","handles":["parts.0","parts.1"],"on_association":"preserve"}
]
```

Keep other linked support operations in separate transactions. Open the
saved output again before starting the next transaction.

* `move` with `reconnect` offsets the infinite support line and intersects it
  with the two neighbouring supports. The two new corners can slide along
  the moved line. A tangential offset alone is rejected. The other ends of
  the neighbours stay fixed. The target and both neighbours must be
  LINEs on a simple loop with a distinct support per edge. The other
  edges can include fixed native counterclockwise ARCs of at most 180°.
  A common wall can drive multiple single-loop hatches. Each loop must
  independently give the shared LINE identical directed endpoints. All
  affected neighbours must belong exclusively to this set of hatches.
  To extend the move across connected rooms, list the additional collinear
  driving LINEs in `continuation_handles`, for example `["38","3B"]`.
  Each loop must have exactly one driver. Consecutive drivers must meet
  at an exact endpoint of a shared wall. The list may be unordered.
  The declared edges must form a single connected path. A branch, cycle,
  missing link or coincident wall with a different handle prevents publication.
  Conflicting endpoints, an ARC adjacent to the target, ambiguous corners,
  seed crossings, reversed edges, open paths and self-intersections abort
  the transaction.

  Direct endpoint associations on all changed LINEs are resolved together.
  A linear or aligned dimension can refer to two of those LINEs. Its
  measurement and display block update once using both final endpoints.
  A dimension attached only to a fixed endpoint keeps its display.
  For closed arrows with automatically centered DIMTIH text, moving one
  endpoint can tilt the dimension while the text remains horizontal.
  The original display block must match the native layout, and the rebuilt
  block must retain the same member types and handles.
  Declare the union of changed LINEs, all affected HATCHes and each
  changed Model dimension in `expected_changes.modified`. Omit unchanged dimensions and nested
  display block members.

  ```json
  {"op":"move","etype":"LINE","handle_hex":"2F","delta":[0,10],"on_association":"reconnect"}
  ```

* `repair_hatch` with `repair` closes one explicitly open, planar,
  straight-edged HATCH path. Supply every distinct LINE in traversal
  order. The final LINE extends forward on its own axis to the free end
  of the first LINE. Only the final LINE and the HATCH belong in
  `expected_changes.modified`. The original support links must agree in
  both directions. Extra gaps, retraction, other driving associations,
  self-intersection and a seed on the resulting boundary are rejected.
  Reopen the repaired output before a subsequent move.

  ```json
  {"op":"repair_hatch","handle_hex":"36","on_association":"repair","boundary_handles":["32","33","34","35"]}
  ```

* `trim` and `extend` with `preserve` retain a dimensioned LINE and change
  one endpoint. For `trim`, supply distinct straight cutters in any order.
  Every cutter must intersect the target. Pick an outer interval to remove.
  A pick on a cut or between two cuts is rejected. For `extend`, specify
  one straight limit. Linear or aligned dimensions attached directly to
  the edited endpoint follow it. Dimensions attached only to the fixed
  end keep their original display. Here the two cutters cross the
  horizontal target at x = 75 and x = 100 respectively.

  ```json
  {"op":"trim","handle_hex":"32","against":["45"],"pick":[90,0],"on_association":"preserve"}
  ```

  ```json
  {"op":"extend","handle_hex":"32","to":"46","end":"end","on_association":"preserve"}
  ```

  If the LINE also supports a hatch, supply `reconnect_handle` to
  authorize moving the adjacent wall that meets the edited endpoint.
  This moves the wall parallel to itself and adjusts its neighbours using
  the same rules as `move` with `reconnect`. All cutters must stay fixed.
  The reconnected LINE must exactly match the independent cut or extension.
  Include all changed supports, hatches and dimensions in the declaration.

  For example, LINE `33` runs from (0, 0) to (100, 0). With cutters at
  x = 25 and x = 75, pick (10, 0) to move the left wall `32` to x = 25.
  After reopening, extend back to limit `6A` at x = 0.

  ```json
  {"op":"trim","handle_hex":"33","against":["68","69"],"pick":[10,0],"on_association":"preserve","reconnect_handle":"32"}
  ```

  ```json
  {"op":"extend","handle_hex":"33","to":"6A","end":"start","on_association":"preserve","reconnect_handle":"32"}
  ```

* `delete` with `rebind` transfers supported hatch and direct endpoint
  references to an explicitly named, independent LINE with matching
  directed endpoints and compatible properties. The old handle is removed.
  Include the replacement and each affected HATCH in `expected_changes.modified`.
  A dimension that retains its geometry is unchanged at Model level.

  ```json
  {"op":"delete","etype":"LINE","handle_hex":"2F","on_association":"rebind","replacement_handle_hex":"79"}
  ```

  For a straight associative HATCH boundary, specify the first existing
  LINE and list the remaining LINEs in traversal order from the old start
  to the old end. Every LINE must be independent and have matching properties.
  Together they must cover the original segment exactly, with no gaps,
  turns or overlaps. Each HATCH retains its own winding. Endpoint dimensions
  follow the first and last LINE. Include all replacement LINEs and affected
  HATCHes in `expected_changes.modified` and the old LINE in `expected_changes.removed`.

  ```json
  {"op":"delete","etype":"LINE","handle_hex":"2F","on_association":"rebind","replacement_handle_hex":"79","continuation_handles":["7A","7B"]}
  ```

* Use `delete` with `merge_hatches` to remove a common LINE between two
  adjacent associative solid fills. Name both fills explicitly. Each must have
  one straight loop and matching properties. A dimension on the common LINE
  blocks deletion. The surviving HATCH inherits the other perimeter edges
  and seed points. Dimensions on those edges stay attached.

  Include the common LINE and `remove_hatch` in `expected_changes.removed`.
  Include `keep_hatch` and the transferred perimeter LINEs in
  `expected_changes.modified`. Submit this operation alone in a strict DWG edit.

  ```json
  {"op":"delete","etype":"LINE","handle_hex":"32","on_association":"merge_hatches","keep_hatch":"36","remove_hatch":"6B"}
  ```

### Resume from an earlier drawing

Keep each successful DWG under a separate name. To resume from an earlier
version, reopen that file, obtain its snapshot, and publish to a new path.
A stale snapshot, a failed change assertion or an existing destination
leaves the saved drawings intact. The caller manages this version history.
The edit API does not maintain a persistent undo stack.

### Add an associative fill to existing geometry

An edit can add a HATCH to one existing closed Model boundary. For example,
use the following operation with the handle of an XY circle.

```json
{"op":"add","type":"hatch","id":"fill","refs":["32"],"associative":true}
```

The boundary gains a reactor. Include `"32"` in `expected_changes.modified`
and `"fill"` in `expected_changes.added` when checking the change list.
The transaction verifies both directions of the link and the stored path.
Reopen the saved drawing before moving the support. A later command that
leaves the new path stale in the same transaction prevents publication.

## Number six doors independently

```sh
maiyulao-cad annotate --create examples/door-array.json -o doors.dwg --json
maiyulao-cad query doors.dwg --type INSERT --layout Model --no-rotate --json
```

The [array example](door-array.json) declares `attdef` objects in a single
block definition, assigns `attributes` to the seed INSERT and makes five
more placements. Every placement owns its own ATTRIB handles. Tags are
case-insensitive and must be unique, without spaces. Omitted values inherit
`default`; unknown tags are errors. `at`, `height` and optional `rotation_deg`
on the definition use block-local coordinates. Optional `prompt` and
`invisible` are supported. Query returns values under `attribs`.

```python
from pathlib import Path
import json
from cadpeek import create_drawing, edit_drawing

r = create_drawing(json.loads(Path("examples/door-array.json").read_text()), "six.dxf")
fifth = r["changes"][0]["result_handles"][4]
edit_drawing("six.dxf", {
    "snapshot_version": r["snapshot_version"],
    "operations": [{"op": "set", "handle_hex": fifth, "attributes": {"NUMBER": "D-15"}}]
}, "renumbered.dxf")
```

This updates just that existing tag. It does not rewrite the definition,
other tags or other placements. Attribute edits target unlocked, independent
single-line attributes on a top-level static INSERT, not a nested child.
The writer may normalize the DXF inline attribute owner from the containing
layout to the same parent INSERT.

Model points accept `[x,y]` or `{"snap":"midpoint","of":"edge"}` with optional
XY `offset`. Use `endpoint` with `end` start/end or `near`, `intersection`
with two references in `of`, `nearest` with `near`, and `perpendicular` or
`tangent` with `base` (defaults to the resolved `from`). Use `near` to choose
between multiple intersections or tangent points. A tie is an error. Use
`center` or `quadrant` (index 0..3 counterclockwise from +X) on circular
curves, and `vertex` with a zero-based `index` on LWPOLYLINE.

`midpoint` and `{"snap":"parameter","of":"path","index":1,"parameter":0.25}`
use fractions of a single native segment, not the chord of an arc. Specify
the segment index for multi-segment paths. CIRCLE starts at +X, CCW.
`snaps` on created entity rows and edit changes records the unshifted point
and source handles with segment parameters where applicable. `source_intervals`
on trim/break gives the retained ranges in segment-index-plus-fraction units
(a range can cross the closing seam). These are historical receipts, not links.

Open, continuous XY control-point SPLINEs support `endpoint`, `midpoint`
and `parameter` snaps on supported linear, quadratic and cubic knot spans.
Specify a zero-based span `index` for a multi-span midpoint or parameter.
For example, `{"snap":"parameter","of":"splineA","index":1,"parameter":0.5}`
evaluates halfway through the second span's parameter interval with its
native weights. The resulting point has no persistent constraint.

Curve operations use Model XY LINE, ARC, CIRCLE and LWPOLYLINE with circular
bulges. Cutting a circle produces a native ARC. Unsupported cases such as
coincident supporting circles, collapsed or multi-result offsets, variable-width
or vertex-ID remapping, and ambiguous picks fail instead of tessellating.

## Persistent one-way dimensions

The [parametric opening](parametric-opening.json) binds the dimension to the
right jamb, two wall endpoints, leaf, swing radius and a WIDTH attribute.
Only the driver handle, parameter name and snapshot are needed on reopening.

```sh
maiyulao-cad annotate --create examples/parametric-opening.json -o base.dwg --json > base.json
jq '{snapshot_version,operations:[{op:"set_parameter",parameter:"width",value:1000,handle_hex:.changes[-1].handle_hex}]}' base.json |
  maiyulao-cad annotate base.dwg --edit - -o wider.dwg --json
```

To widen the same opening from a script, use the `base.dwg` made by the first
command above. This sample has a single Model dimension. Get its handle and
the snapshot together, then pass the edit to `cad.edit`. Run
`maiyulao-cad eval --file widen.js` or send the script to `cad_eval`.

```js
// widen.js
const path = "base.dwg";
const q = cad.query(path, {layout: "Model", type: "DIMENSION"});
cad.assert(!q.truncated && !q.degraded && q.entities.length === 1, "Expected one width dimension");
return cad.edit(path, {
  snapshot_version: q.snapshot_version,
  operations: [{op: "set_parameter", handle_hex: q.entities[0].handle_hex,
                parameter: "width", value: 1000}],
  allow_lossy: false,
  include_changes: true
}, "wider-js.dwg");
```

In Python, use the driver handle returned by the binding operation.

```python
from pathlib import Path
import json
from cadpeek import create_drawing, edit_drawing

r = create_drawing(json.loads(Path("examples/parametric-opening.json").read_text()), "base.dxf")
edit = {"snapshot_version": r["snapshot_version"], "operations": [{
    "op": "set_parameter", "handle_hex": r["changes"][-1]["handle_hex"],
    "parameter": "width", "value": 1000
}]}
updated = edit_drawing("base.dxf", edit, "wider.dxf")
assert updated["associations_updated"]
```

This prototype stores `CADPEEK_PARAM_V1` XDATA on a private, horizontal or
vertical Model dimension without text overrides. It fixes the first witness
and moves the second along the measured axis. Each of 1..32 distinct targets
uses `of` and `field`. LINE `from`, `to` or `translate` adds the change
times `direction:[dx,dy]`. ARC/CIRCLE `radius` and INSERT `attribute` (with
`tag`) must already match the dimension and take the new value. Each target
can have only one driver. Stale target geometry, conflicting ownership or
a collapsed/reversed line aborts publication. The caller chooses the directions
and design limits. No automatic inference, two-way solver or third-party
CAD regeneration is implied. Keep the XDATA when processing files externally.

## Engineering dimensions

```json
[
  {"type":"dimension","mode":"aligned","from":[0,0],"to":[3000,4000],"offset":300},
  {"type":"dimension","mode":"radius","of":"swing","offset":120},
  {"type":"dimension","mode":"diameter","of":"rim","parameter":0.25}
]
```

`aligned` uses a signed normal offset, and accepts `of` an open single span
instead of `from` and `to`. Radial modes take a center and rim point via
`from` and `to` or an `of` reference to one circular span. The optional
parameter selects the rim point (default arc midpoint or circle +X).
`offset` is a nonnegative leader extension for radial modes. These references
are one-shot. Dimension styles also take `arrow_type` (`closed_filled` or
`architectural_tick`), `extension_length`, `extension_offset` and `text_gap`.
For ticks `arrow_size` sets DIMTSZ, the half length of the slash.

For block counts, `types:["INSERT"]` alone is equivalent to `instances:true`,
not a filter on expanded children. Do not mix it with other entity types.
Use `limit:0` for all rows, `count_only:true` for totals, or `group_by` set to
`layer`, `type` or `block_name` (implies instances). Counts use one layout,
ignore the page size and do not accept offset, text, source or symbol search.
Check `truncated` and `degraded` before relying on totals.

## Move a single block reference

Query once if you do not already have a receipt. The snapshot identifies the document contents. The handle identifies one placement, even if several placements share a block definition. This example picks the door by its original position in the sample, then moves just that symbol by 300 mm.

```python
import json
from pathlib import Path
from cadpeek import block_instances, edit_drawing

source = Path("apartment.dwg")
query = block_instances(source, layout="Model", auto_rotate=False)
door, = [i for i in query["instances"] if i["raw_block_name"] == "Door900"
         and (i["x"], i["y"]) == (3900, 180)]
spec = {
    "snapshot_version": query["snapshot_version"],
    "operations": [{"op": "move_insert", "handle_hex": door["handle_hex"],
                    "block": door["raw_block_name"], "delta": [300, 0]}],
}
Path("moves.json").write_text(json.dumps(spec), encoding="utf-8")
print(edit_drawing(source, spec, "moved-python.dwg"))
```

The CLI accepts the same specification as a file or via `--edit -` on stdin.

```sh
maiyulao-cad query apartment.dwg --instances --layout Model --no-rotate --json
maiyulao-cad annotate apartment.dwg --edit moves.json -o moved-cli.dwg --json
maiyulao-cad render moved-cli.dwg --bbox 3310,-250,5710,1310 -o door.jpg --max-px 800
```

To do both steps in one `cad_eval` call or with `maiyulao-cad eval --file move-door.js`,
use the `apartment.dwg` created from `examples/apartment.json` above.
Request `include_changes` in the transaction to get the original and final coordinates.

```js
// move-door.js
const path = "apartment.dwg";
const q = cad.query(path, {instances: true, layout: "Model", no_rotate: true, limit: 0});
const doors = q.instances.filter(i =>
  i.raw_block_name === "Door900" && i.x === 3900 && i.y === 180
);
cad.assert(!q.truncated && !q.degraded && doors.length === 1, "Expected one matching door");
const door = doors[0];
return cad.edit(path, {
  snapshot_version: q.snapshot_version,
  operations: [{op: "move_insert", handle_hex: door.handle_hex,
                block: door.raw_block_name, delta: [300, 0]}],
  allow_lossy: false,
  include_changes: true
}, "moved-js.dwg");
```

For `move_insert`, use distinct top-level Model INSERT handles from one snapshot. Supply a nonzero world XY displacement in drawing units. Disable automatic UCS rotation when deriving a displacement from query coordinates. Nested, dynamic, array, attributed, linked, tilted and locked targets are unsupported, as are drawings with external references. A stale snapshot or a failed operation stops the batch before publication. Re-query after an input change.

Check `changes` and `readback_verified`, then inspect the rendered result. The writer checks selected native properties after reopening the file. This check cannot certify every third-party CAD property or design constraint. The example deliberately leaves the wall opening in place. With `associations_updated: false`, the moved door no longer fits that opening. Review the surrounding geometry before using the result.

## Check dependencies and verify intent before publishing

Use `maiyulao-cad query drawing.dwg --dependencies 362 --json` or
`query_entities("drawing.dwg", dependencies="362")` in Python.
Use one of these entry points for dependency lookup. The script API
`cad.query` does not implement `dependencies`. This read-only lookup follows
a handle directly. `outgoing` follows
stored references; `incoming` lists records pointing back. A reactor can
point to an associative dependency that itself reads or writes this entity.
Inspect `owner_type`, `read`, `write`, and explicit parameter rules. A null
`transform_blocker` does not certify a batch or an incomplete source.
Native constraint groups are not solved. Reciprocal ordinary GROUP links
can survive in-place move, rotate and scale, not copy or deletion.

Pass the edit object to `annotate --edit`, `cad.edit` or Python's `edit_drawing`.
In a script, set `include_impact: true` in the transaction to request the detailed impact.
For example, after checking the target is a LINE, test the far endpoint and forbid extra changes.

```python
from cadpeek import edit_drawing, query_entities

links = query_entities("part.dwg", dependencies="38")
request = {
    "snapshot_version": links["snapshot_version"],
    "operations": [{"op": "move", "etype": "LINE", "handle_hex": "38", "delta": [100, 0]}],
    "assertions": [
        {"type": "changed_handles", "handles": ["38"]},
        {"type": "position", "point": "end", "handle_hex": "38",
         "expected": [400, 150], "tolerance": 1e-8},
    ],
}
preview = edit_drawing("part.dwg", dict(request, dry_run=True), "result.dwg")
print(preview["impact"])
# After reviewing, submit request without dry_run against the same source.
```

`dry_run` stages and reopens a temporary file, then discards it. It still
requires a fresh output path; `published` is false and the output snapshot
is null. Any failed assertion prevents publication. `position` checks XY
distance for LINE `start`/`end` or, by default, an INSERT point or ARC/CIRCLE
center. `radius` checks ARC/CIRCLE; `length` checks XY LINE, ARC, CIRCLE
and LWPOLYLINE including bulges. Tolerances are absolute native drawing units.
Use a handle or a batch ID. `changed_handles` checks the exact union of
added, removed and modified top-level entities of Model and the sheets, not individual steps
or private dimension graphics. `impact` lists those handles and up to 128
selected before/after fields. It is a same-transaction receipt, not an
identity assumption for `diff` on arbitrary drawings. Without assertions,
readback verifies fidelity, not compliance with an unstated design goal.

`snapshot_version` guards the whole document. To also guard the exact text a
`set` replaces, add `expected_old` with the current TEXT `value`, linear
DIMENSION `text_override` or INSERT `attributes` (tags are case-insensitive):

```json
{"op": "set", "handle_hex": "A3", "value": "ROOM_102", "expected_old": {"value": "ROOM_101"}}
```

Declare only fields the same `set` changes. Each value is compared before
the operation runs, against the entity as it stands at that point of the
batch: an earlier operation in the same batch on the same handle is already
applied. `""` and `"<>"` are equivalent for `text_override`. `value`
matches either the stored string or the decoded text `query` returns (for
example `%%c100` or `Ø100`); FIELD text and custom SHX fonts next to the
drawing are not decoded, so use the stored value from `impact` there. A
mismatch refuses the whole batch with
`InvalidArgs: operations[i]: expected_old mismatch: <field> expected ... got ...`
and publishes nothing. `impact.details` before/after entries now include
TEXT/MTEXT `text`, INSERT `attributes` (tag to value) and DIMENSION
`text_override` (null when none).

### Draw order

A new object is drawn on top. `draw_order` changes that for Model objects, including those added earlier in the same edit. This places a new hatch just behind its outline, as AutoCAD does by default:

```json
{"snapshot_version": "...",
 "operations": [{"op": "add", "id": "fill", "type": "hatch", "layer": "0", "pattern": "SOLID",
                 "points": [[200,200],[350,200],[350,300],[200,300]]},
                {"op": "draw_order", "refs": ["fill"], "below": ["2B"]}]}
```

- `"to": "back"` draws the objects before all others, `"to": "front"` after all others.
- `below` accepts several objects and uses the one that is drawn first.
- Objects moved together keep their order. `changed` is false when they are already in place.
- Objects on a locked layer are refused.
- `impact` does not list the objects, because only the drawing's `SORTENTSTABLE` changes. The saved order is checked, but `expected_changes` is refused with `CLOSED_WORLD_UNVERIFIED`, because `diff` does not compare the draw order.

### Closed-world check with `expected_changes`

Add `"expected_changes": {"modified": [...], "added": [...], "removed": [...]}` to an edit to declare every top-level entity of Model and the sheets that the edit changes. Items are handles or batch IDs; omitted lists are empty. After the edit is staged, `added` and `removed` must equal the top-level handles only in the staged file and only in the source. This is a handle-set difference and does not depend on geometry: deleting an entity and redrawing it in place, `join`, `explode` and entities on invisible layers all count by handle. `modified` must equal the handles that both the readback (`impact.modified`) and `diff` report as modified; a far move that diff lists as removed plus added under the same handle still counts as modified.

For the single-operation policies above, the transaction also checks the
saved support identities. A reconnect can pair adjacent changed lines in
a chain of spatial matches. An edited dimension endpoint can land on an
unchanged, exactly coincident LINE. The check uses the original source
handle and verifies the duplicate on readback. A successful `rebind`
reports `"basis":"readback+diff+references"`. Geometry alone cannot show
a reactor transfer. The surviving LINE and HATCH entities must match their
originals with only the specified reference substitutions.

If a set differs from the declaration, nothing is published, including for `dry_run`. The error code is `EXPECTED_CHANGES_MISMATCH` and one message lists all three sets, for example `ExpectedChangesMismatch: modified expected [] got [32]; added expected [] got []; removed expected [] got []`.

When the check cannot confirm the edit, nothing is published either and the error code is `CLOSED_WORLD_UNVERIFIED` (`ClosedWorldUnverified: ...`), whatever was declared:

- diff does not see a modification the readback reports (`ClosedWorldUnverified: readback modified [33] but diff modified []`): entities on off or frozen layers, moves smaller than diff's scale-adaptive tolerance, and edits that make diff pair coincident entities crosswise;
- diff could not resolve some curves;
- diff lists at most 500 changes: more than 500 modified entities, or a readback/diff disagreement while the list is truncated, refuse with `split the batch`; added and removed entities are not limited;
- diff itself fails, for example on drawings close to the memory budget.

Leave `expected_changes` out and use `changed_handles` for those edits.

On success the result carries `"closed_world": {"basis": "readback+diff", "modified": [...], "added": [...], "removed": [...], "representation_only": N}`. `representation_only` is reported but not compared.

Linked updates are changes too: dimensions, hatches and other dependents updated by association propagation must be listed in `expected_changes`. Run the edit with `dry_run` and without `expected_changes` first, and read `impact` to obtain the complete set.

The closed-world check reuses the readback and diff, which share the reader with the writer; it is an invariant, not an independent oracle (see scripts/eval/edit_oracle.py).

```json
{"snapshot_version": "...",
 "operations": [{"op": "set", "handle_hex": "A3", "value": "ROOM_102"},
                {"op": "add", "type": "line", "id": "edge", "from": [0, 0], "to": [100, 0]}],
 "expected_changes": {"modified": ["A3"], "added": ["edge"]}}
```

For Model `measure` and `measure --only lengths`, `length_basis.by_reason`
separates linear geometry, projected geometry, multiline and excluded rows
using the same selection as `total_linear_length` (before XCLIP). Counts
are scene rows, not unique physical parts. `linear_scale` is already applied.
For full measure and loops, use `meters_per_scaled_unit` with the scaled
area, not a second application of the drawing scale. When only formatted
dimension text suggests a unit or DIMPOST suffixes disagree, confirm the
unit before requesting square metres. `area_certainty` describes geometry
independently of unit calibration.

## Edit multiple native entities

Use `query --layout Model --no-rotate --json` for primitive handles or `--instances` for inserts. Choose source document 0 and an empty block path for model primitives. Use distinct handles from one snapshot. The default edit budget is 10,000 operations. Include the exact `etype` and `handle_hex` for each operation. For INSERT also supply `block` from `raw_block_name`. Use the same spec with `annotate --edit`, `cad.edit` and `edit_drawing`.

| Operation | Additional fields | Result |
| --- | --- | --- |
| move | delta | Translate in world XY |
| copy | delta | Keep the source and return new_handle_hex |
| rotate | center, angle_deg | Rotate counterclockwise about center |
| scale | center, factor | Uniform positive scale about center |
| delete | none | Remove the selected entity and its draw order entry from the new file |

The supported independent Model types are LINE, LWPOLYLINE (including rectangles), ARC, CIRCLE, ELLIPSE, SPLINE, TEXT, MTEXT, non-associative solid HATCH and static INSERT. Changes that produce no representable difference are refused. Use the output snapshot for further edits. Dimensions and viewport entities are excluded from these transforms.

`delete`, `move` and `copy` also take LEADER and MULTILEADER (as `etype`). A move takes the tips, landing, breaks, text place and XDATA positions along. Rotate, scale, mirror and array do not take them, although `query --dependencies` reports no `transform_blocker`. `set` changes `layer`, `color`, `linetype` and `lineweight` of both. A line, arrow or text with its own color inside a MULTILEADER keeps it. `set` with `value` replaces the text of a MULTILEADER as plain text, as for MTEXT. These are refused with a reason:

- `move` and `copy` of a LEADER with a linked text, because the text would not follow. The message names the text. `delete` removes only the LEADER, takes its link off the text and lists the text as modified.
- Every edit of an annotative MULTILEADER.
- `delete`, `move`, `copy` and `value` of a MULTILEADER with block or tolerance content, or of a leader with an extension dictionary.
- `move` and `copy` of a leader outside the XY plane.
- `value` where the new text would not meet its leader lines. The text keeps its stored corner, so it has to start at the lines: left aligned to their right or right aligned to their left, in the same direction, without an underline. A centered corner is refused, because the text would grow over the lines. `add` stored such a corner in 12.5.0 and before. Text attached at its middle or last line has to stay one line. Old text with its own height (`\H`) or a stacked fraction in its first line is only replaced when it is attached at its top.

Some drawings store a picture of a leader for programs that do not know the type. An edit of the leader removes it, because it would show the old state.

An edit can add dimension styles before its operations run. Give the same `dimension_styles` list as for a new drawing. Sizes are drawing sizes (`DIMSCALE` is 1); all other settings come from the drawing's `Standard` style. A name that already exists is refused.

```json
{"snapshot_version": "...",
 "dimension_styles": [{"name": "Plan", "text_height": 2.5, "decimals": 0}],
 "operations": [{"op": "add", "type": "dimension", "layer": "0", "axis": "x",
                 "from": [0,0], "to": [5000,0], "offset": 1000, "style": "Plan"}]}
```

An edit can add linetypes before its operations run. Give the same `linetypes` list as for a new drawing: dashes are positive, gaps negative and dots 0, in drawing units. A name that the drawing already has keeps its pattern, so the same request can be sent twice.

```json
{"snapshot_version": "...",
 "linetypes": [{"name": "HIDDEN", "pattern": [6, -3]}],
 "operations": [{"op": "set", "handle_hex": "38", "linetype": "HIDDEN"}]}
```

## Edit a sheet

The same edits work on objects of a layout sheet, such as a title block or a sheet note. A handle already tells which layout its object is on. A copy stays on that layout. To put a new object on a sheet, give `add` the name of an existing one. Without `layout` it goes to Model.

```json
{"snapshot_version": "...", "operations": [
  {"op": "set", "handle_hex": "2A4", "attributes": {"DATE": "2026-12-24"}},
  {"op": "add", "type": "text", "layout": "A-101", "at": [20, 15], "height": 3.5, "value": "ISSUED FOR REVIEW"}
]}
```

Coordinates on a sheet are paper units. One operation cannot use objects of two layouts: for example, an edge on one sheet cannot trim a line on another. Viewports are protected, `layout` does not create a sheet, and `bind_parameter` works in Model only. When an edit changes a sheet, `scope` is `layout_entities`, `impact.scope` is `top_level_layouts` and the rows in `impact.details` name the `layout`.

## Draw a detail sheet

```sh
maiyulao-cad annotate --create examples/detail-sheet.json -o detail.dwg --json
maiyulao-cad render detail.dwg --layout "Detail Sheet" -o detail.jpg --max-px 880
```

The [sample](detail-sheet.json) defines a named dimension style in `dimension_styles` with `name`, `text_height`, optional `arrow_size` and `decimals` (0–8). Choose it via `style` on a dimension. Each `layouts` entry sets a name, `paper_mm` width and height, and one or more rectangular viewports. In a viewport, `center` and `size` are paper millimetres. The `view_center` and `view_height` are model coordinates and model height in drawing units. The writer maintains an overall paper viewport and assigns the visible views IDs starting at 2. Layout1 is the default CAD sheet and can be configured by name. Limits are 128 styles, 64 requested layouts and 256 user viewports per drawing.

## Review existing geometry, then plot it

The [opening sheet](opening-sheet.json) is deliberately **unbound**. It has
a native three-point angle, baseline dimensions, two kinds of leader, an
attribute block for the level marker and a native table. No parameter IDs
need to be supplied when looking for candidate links.

```sh
maiyulao-cad annotate --create examples/opening-sheet.json -o plan.dwg --json > created.json
h=$(jq -r '.entities[] | select(.id=="width") | .handle_hex' created.json)
maiyulao-cad query plan.dwg --suggest-links "$h" --json > review.json
jq '{status,witnesses,sector,evidence,optional_attributes,proposal}' review.json
```

On other drawings, first find a linear dimension handle with `query --layout
Model --type DIMENSION`. `suggest_links` takes **one** handle, not a spatial
filter. It matches top-level XY geometry: aligned witnesses, a quarter arc
with matching radius, a radial segment, two transverse edges and four
outward segments. The first witness stays fixed. Coordinates, tolerance,
roles and handles are evidence, not proof of design intent. Competing
matches (`ambiguous`), missing roles (`incomplete`), unsafe bindings
(`blocked`) and existing bindings (`already_bound`) return no proposal.
External references and incomplete decodes are refused.

For `review_required`, review all five proposed targets. Equal-valued
attributes inside the sector appear separately in `optional_attributes`:
append a verified `target` to the binding's `targets` only if it represents
the same width. A nearby label or a schedule cell never binds automatically.
After confirmation, submit the **original** snapshot-bound request:

```sh
jq -e '.proposal // error("no unambiguous proposal")' review.json > bind.json &&
maiyulao-cad annotate plan.dwg --edit bind.json -o bound.dwg --json > bound.json
jq --arg h "$h" '{snapshot_version,operations:[{op:"set_parameter",parameter:"width",handle_hex:$h,value:1000}]}' bound.json |
  maiyulao-cad annotate bound.dwg --edit - -o revised.dwg --json
maiyulao-cad render revised.dwg --layout A4 --plot -o revised.pdf --json
```

Use the CLI above or Python for link suggestions and physical plotting.
In `cad_eval`, use `cad.edit("plan.dwg", reviewedRequest, "bound.dwg")`
with the reviewed proposal. `cad.query` does not implement `suggest_links`,
and `cad.render` rejects `plot: true`.
Python uses `cadpeek.query(path, suggest_links=h)`,
`cadpeek.edit(path, reviewed_request, out)` and
`cadpeek.render(out, "revised.pdf", layout="A4", plot=True)`.
Bindings are one-way XDATA evaluated by this engine, not constraints
executed by other CAD applications.

### Physical PDF output

Without `--plot`, PDF output still fits the preview to A3. With `--plot`,
select a named, unrotated, full-bleed millimetre layout at 1:1 (10 to
5000 mm per side), or `--layout all` for the nonempty paper sheets only.
Model, auto, crops, grid, dark theme and split frames are not plot modes.
`pages[].bbox` remains the content box; use `width_pt` and `height_pt`
for the physical page. Print at actual size, not "fit to page".

- `plot_offset_mm: [dx,dy]` shifts the sheet content right/up. A viewport
  must fit the page both before and after this offset. `locked: true`
  stores the native viewport lock.
- At `scale: 50`, a 1000 mm model line occupies 20 mm. Lineweights are
  independent: `lineweight: 50` prints at 0.50 mm. `plot_lineweights`
  defaults to true; false requests PDF hairlines. Geometric polyline
  widths continue to scale with geometry. Non-plot layers are hidden.
- `plot_style` stores a filename only. Supply the matching table explicitly
  with `--ctb pens.ctb` (ACI mapping) or `--ctb pens.stb --stb-layers
  '{"WALL":"Heavy"}'` (explicit named mapping). In Python, `export_pdf`
  accepts `ctb_path` and an `stb_layers` dict. The script method `cad.render`
  rejects `ctb` and `stb_layers`. The plotter does not follow paths embedded in drawings or infer
  STB assignments. Color, grayscale, screening and lineweight are supported,
  not the full set of vendor-specific plot settings. Check `degraded`,
  `missing_glyphs` and page receipts before delivery. Raster references
  remain raster content; vector geometry is not a screenshot.

## Geometry

Layers take `plot`, `lineweight` (50 or `"0.50mm"`) and `linetype`. Define
custom linetypes in `linetypes`, e.g. `[{"name":"DASHED","pattern":[12.7,-6.35]}]`.
Entities may override color, lineweight and linetype. `color` takes 1 to 255,
`"ByLayer"` or `"ByBlock"`; `lineweight` also takes these two names and
`"Default"`. TEXT `justify` (alias
`align`) takes L/C/R or TL/TC/TR, ML/MC/MR, BL/BC/BR. Polyline `bulges`
has one number per vertex; the last must be zero for open paths. A closed
two-vertex polyline can use an arc and a chord or two distinct arcs. HATCH
also accepts `pattern:"ANSI31"` with `pattern_scale`, `pattern_angle` in
degrees **added** to 45 degrees, and `origin`. On dimensions, `text_override`
does not change the measured distance. Use `chain:true` with `axis` to
continue the most recent dimension on that axis or `continue_from` with its
zero-based input index. A viewport accepts `scale:50` for 1:50 instead of
`view_height`, accounting for model units.

Set `units` to `mm`, `cm`, `m`, `in` or `ft`. Points use Model XY coordinates in those units. Angles run counterclockwise from positive X in degrees. The optional `layer` defaults to `0`. Declare other layers with a unique name and an AutoCAD color index from 1 to 255.

| type | Required fields | Details |
| --- | --- | --- |
| line | from, to | Distinct endpoints |
| rect | from, to | Opposite corners of an axis-aligned closed polyline |
| polyline | points | Set `closed: true` for a loop and omit the repeated last point |
| circle | center, radius | Positive radius |
| arc | center, radius, start_deg, end_deg | Counterclockwise sweep, less than a full turn |
| text | at, value, height | Single line, optional rotation_deg |
| insert | at, block | Optional rotation_deg and positive uniform scale |
| ellipse | center, major_axis, ratio | Semi-major vector from center, minor/major ratio in (0, 1] |
| spline | degree, control_points | Clamped spline of degree 1–10, degree + 1 to 4096 control points |
| hatch | points | Solid polygon, optional holes as an array of interior rings. Omit repeated closing vertices. Up to 4096 vertices and 256 holes |
| wipeout | points | Polygonal clipping mask enclosing non-zero area (3–4096 vertices), optional `show_frame` boolean (and document-level `wipeout_frame`) |
| mtext | at, value, height, width | Plain text with JSON newline escapes, optional rotation_deg |
| dimension | from, to, axis or rotation_deg, offset or dim_line_point | For x, dimension line y = from.y + offset. For y, line x = from.x + offset. For rotated linear dimensions, pass `rotation_deg` with `offset` or `dim_line_point`, plus optional `text_middle_point` and `ext_line_rotation_deg`. When `dim_line_point` is given, `offset` is ignored (aligned too) |
| dimension (angular) | mode:"angular", vertex, from, to, offset or dim_line_point | Angle between two non-collinear rays from `vertex`. With a positive `offset` alone the arc sits that far from `vertex` on the smaller sector. `dim_line_point` is the arc point instead: it picks the sector it lies in, the reflex one included, and its distance from `vertex` is the arc radius; a point exactly on a ray counts toward the sector counter-clockwise from `from` to `to`. When `dim_line_point` is given, `offset` is ignored. Inspect reports degrees; raw actual measurement is radians |
| dimension (baseline) | baseline_from, to, offset | Reuse the first witness, axis and default style of an earlier linear dimension by zero-based index. Not a persistent link |
| leader | points | 2–4096 vertices starting at the tip. Optional dimension `style` and `arrow` boolean. Use a separate text entity for a note |
| multileader | points, at, value, height | 1–32 tips sharing a junction at `at`; plain text to its right, or to its left when every tip is more than 0.4 × `height` to the right of `at`. Optional `arrow_size`. A drawing made with 12.5.0 or before has the text centered on the junction in AutoCAD: add the object again. Not an annotative style or block leader |
| table | at, cells, row_height or row_heights, column_width or column_widths | Top-left insertion, rectangular array of nonempty plain strings, up to 4096 cells. One height for every row or one per row, one width for every column or one per column |

Define reusable blocks in `blocks` with `name` and a nonempty `entities` list relative to [0,0]. Local entities may include linear dimensions, `attdef` and nested INSERTs of **earlier** definitions. Self-references and forward references fail. Use literal local coordinates, not Model aliases. Dimensions have cached display geometry and no associative constraint to other entities. Set `dimension_height` in drawing units to control the label size.

The CLI accepts up to 64 MiB of JSON for `--create` or `--edit`. A creation request can contain up to 120,000 entities and operations combined, including entities in block definitions. It also has separate limits of 1,024 layers, 1,024 blocks and 1,024 operations. Repeated inserts count toward the expansion limit. Creation checks the saved file before publishing it. `readback_verified` reports that check. Inspect and render the file to verify the intended geometry and label placement.

## More examples

The [example gallery](gallery/README.md) has sixteen complete drawings, from a two-bedroom floor plan and a spur gear to a road cross-section and a quantity takeoff. Each script returns the facts it measured, and a test runs them all.
