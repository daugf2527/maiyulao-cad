// Draws a small bedroom plan, then reopens it and relocates the door 600 mm east in one transaction, updating walls, dimension and labels.
// Run: maiyulao-cad eval --file examples/gallery/revise-drawing.js --json
const W = 4200, H = 3600, T = 200;          // room outer size and wall thickness (mm)
const DOOR = 900, DOOR_X = 900, SHIFT = 600; // door leaf, original jamb x, relocation
const SRC = "revise-drawing-source.dxf", OUT = "revise-drawing.dxf";

// ---------- 1. source drawing ----------
const d = new cad.Drawing({ units: "mm", dimension_height: 120 });
d.layer("WALL", { color: 7, lineweight: 50 })
  .layer("DOOR", { color: 42 })
  .layer("WINDOW", { color: 4 })
  .layer("DIM", { color: 32 })
  .layer("TEXT", { color: 2 })
  .layer("REV", { color: 1 });
d.dimStyle("Plan", { text_height: 120, arrow_size: 80, decimals: 0 });

d.block("Door900", (b) => {
  b.line(0, 0, 0, DOOR, { layer: "DOOR" });
  b.arc(0, 0, DOOR, 0, 90, { layer: "DOOR" });
});
d.block("Window1500", (b) => {
  b.rect(0, 0, 1500, T, { layer: "WINDOW" });
  b.line(0, T / 2, 1500, T / 2, { layer: "WINDOW" });
});

// A horizontal wall run: outer face at y0, inner face at y1, inner face stopping at the side walls.
function wallRun(x0, x1, y0, y1) {
  d.line(x0, y0, x1, y0, { layer: "WALL" });
  d.line(Math.max(x0, T), y1, Math.min(x1, W - T), y1, { layer: "WALL" });
}
function jamb(x, y) { d.line(x, y, x, y + T, { layer: "WALL" }); }

// South wall with door opening, north wall with window opening.
wallRun(0, DOOR_X, 0, T);
wallRun(DOOR_X + DOOR, W, 0, T);
jamb(DOOR_X, 0); jamb(DOOR_X + DOOR, 0);
wallRun(0, 1350, H, H - T);
wallRun(2850, W, H, H - T);
jamb(1350, H - T); jamb(2850, H - T);
d.insert("Window1500", 1350, H - T, { layer: "WINDOW" });
// West and east walls as closed rectangles.
for (const x of [0, W - T]) d.rect(x, T, T, H - 2 * T, { layer: "WALL" });

// Door hinged on the west jamb, shown open 90 degrees into the room.
d.insert("Door900", DOOR_X, T, { layer: "DOOR" });

// Dimensions: overall width, height, and door offset from the west inner face.
d.linearDim([0, 0], [W, 0], { layer: "DIM", axis: "x", offset: -600, style: "Plan" });
d.linearDim([W, 0], [W, H], { layer: "DIM", axis: "y", offset: 600, style: "Plan" });
d.linearDim([T, 0], [DOOR_X, 0], { layer: "DIM", axis: "x", offset: -300, style: "Plan" });

d.text(W / 2, H / 2, "BEDROOM 1", { layer: "TEXT", height: 200, justify: "MC" });
d.text(W / 2, H / 2 - 300, "DOOR D01 900", { layer: "TEXT", height: 120, justify: "MC" });
const source = d.save(SRC);
d.close();

// ---------- 2. reopen and revise ----------
const doc = cad.open(SRC, { layout: "Model" });
cad.assert(doc.summary().insunits_code === 4, "Expected a millimetre drawing");
const one = (rows, label) => {
  cad.assert(rows.length === 1, label + ": expected one match", { got: rows.length });
  return rows[0];
};
const near = (a, b) => Math.abs(a - b) < 1e-6;

const door = one(doc.inserts({ block: "Door900" }), "Door");
const segs = doc.segments({ layer: "WALL" });
const horiz = (s) => near(s.y1, s.y2) && (near(s.y1, 0) || near(s.y1, T));
// Wall faces that end at the west jamb, start at the east jamb, and the two jamb lines.
const westFaces = segs.filter((s) => horiz(s) && near(Math.max(s.x1, s.x2), DOOR_X));
const eastFaces = segs.filter((s) => horiz(s) && near(Math.min(s.x1, s.x2), DOOR_X + DOOR));
const jambs = segs.filter((s) => near(s.x1, s.x2) && (near(s.x1, DOOR_X) || near(s.x1, DOOR_X + DOOR)) &&
  Math.max(s.y1, s.y2) <= T);
cad.assert(westFaces.length === 2 && eastFaces.length === 2 && jambs.length === 2, "Opening geometry not found");

const offsetDim = one(doc.dimensions({ layer: "DIM" }).filter((m) => near(m.actual_measurement, DOOR_X - T)), "Door offset dimension");
const doorNote = one(doc.texts({ layer: "TEXT", regex: "^DOOR D01" }), "Door note");

const tx = doc.beginEdit();
tx.move(door.handle, SHIFT, 0);
tx.move(jambs.map((s) => s.handle), SHIFT, 0);
for (const s of westFaces) tx.set(s.handle, { to: [DOOR_X + SHIFT, s.y1] });
for (const s of eastFaces) tx.set(s.handle, { from: [DOOR_X + DOOR + SHIFT, s.y1] });
tx.set(offsetDim.handle, { to: [DOOR_X + SHIFT, 0] });
tx.set(doorNote.handle, { value: "DOOR D01 900 (REV A)" });
// Revision cloud (scalloped arcs) around the moved opening, plus the revision note.
const cx = DOOR_X + SHIFT + DOOR / 2, ARC = 200;
const cloud = [];
for (const [ax, ay, bx, by] of [[-700, -200, 700, -200], [700, -200, 700, 400], [700, 400, -700, 400], [-700, 400, -700, -200]]) {
  const n = Math.round(Math.hypot(bx - ax, by - ay) / ARC);
  for (let i = 0; i < n; i++) cloud.push([cx + ax + (bx - ax) * i / n, ay + (by - ay) * i / n]);
}
tx.polyline(cloud, { closed: true, bulges: cloud.map(() => 0.6), layer: "REV" });
tx.text(cx - 700, -1100, "REV A: DOOR D01 MOVED 600 EAST", { layer: "REV", height: 120 });
const revised = tx.commit(OUT, { allow_lossy: false });

// ---------- 3. verify ----------
const after = cad.open(OUT, { layout: "Model" });
const movedDoor = one(after.inserts({ block: "Door900" }), "Moved door");
const newDim = one(after.dimensions({ layer: "DIM" }).filter((m) => near(m.actual_measurement, DOOR_X + SHIFT - T)), "Updated dimension");
cad.assert(near(movedDoor.x, door.x + SHIFT), "Door did not move");
// The opening must still be exactly one door wide, and the south wall length must be unchanged.
const southFaces = after.segments({ layer: "WALL" }).filter((s) => near(s.y1, 0) && near(s.y2, 0));
const xs = southFaces.flatMap((s) => [s.x1, s.x2]).sort((a, b) => a - b);
const opening = xs[2] - xs[1];
const wallLen = southFaces.reduce((t, s) => t + s.length, 0);
cad.assert(near(opening, DOOR) && near(wallLen, W - DOOR), "Opening or wall length changed", { opening, wallLen });
const audit = after.dimensions({ layer: "DIM" }).filter((m) => m.is_overridden || Math.abs(m.mismatch_delta) > 0.5);
cad.assert(audit.length === 0, "Dimension text no longer matches geometry", { audit });

return {
  saved: [source, revised],
  facts: {
    handles_changed: revised.impact_summary.modified_count,
    handles_added: revised.impact_summary.added_count,
    changes_count: revised.changes_count,
    door_x_before: door.x,
    door_x_after: movedDoor.x,
    offset_dim_before: offsetDim.actual_measurement,
    offset_dim_after: newDim.actual_measurement,
    opening_width: opening,
    south_wall_length: wallLen,
  },
};
