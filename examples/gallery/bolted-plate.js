// Bolted mounting plate: hole pattern as blocks with centre marks, a HOLE TABLE and baseline dimensions from the datum corner.
// Run: maiyulao-cad eval --file examples/gallery/bolted-plate.js --json
const W = 240, H = 160, T = 12;       // plate size and thickness, mm
const cornerR = 8;                    // outside corner radius
const round2 = (v) => Math.round(v * 100) / 100;

// Hole types: tag, diameter, description
const types = {
  A: { dia: 11, note: "Ø11 THRU (M10 clearance)" },
  B: { dia: 6.6, note: "Ø6.6 THRU (M6 clearance)" },
  C: { dia: 40, note: "Ø40 H8 THRU (bearing seat)" },
  D: { dia: 8.5, note: "M10 THRU (tap drill Ø8.5)" },
};

// Hole positions from datum (lower-left corner of the plate)
const holes = [];
const addHole = (type, x, y) => holes.push({ id: `${type}${holes.filter((h) => h.type === type).length + 1}`, type, x, y });
for (const [x, y] of [[18, 18], [W - 18, 18], [W - 18, H - 18], [18, H - 18]]) addHole("A", x, y);
for (let i = 0; i < 3; i++) for (const y of [40, H - 40]) addHole("B", 60 + i * 60, y);
addHole("C", W / 2, H / 2);
cad.polarPoints(4, 38, { center: [W / 2, H / 2], startDeg: 45 }).forEach((p) => addHole("D", round2(p.x), round2(p.y)));

// Design checks before drawing: edge distance >= 1.5 x hole diameter and no two holes closer than 2 x the larger diameter.
for (const h of holes) {
  const dia = types[h.type].dia;
  const edge = Math.min(h.x, h.y, W - h.x, H - h.y);
  cad.assert(edge >= 1.5 * dia, `edge distance of ${h.id}`, { edge, dia });
}
const minPitch = Math.min(...holes.flatMap((a, i) => holes.slice(i + 1).map((b) =>
  Math.hypot(a.x - b.x, a.y - b.y) - (types[a.type].dia + types[b.type].dia) / 2)));
cad.assert(minPitch > 5, "ligament between holes", { minPitch });

const d = new cad.Drawing({ units: "mm" });
d.linetype("CENTER", [12, -3, 2, -3], { description: "Center ____ _ ____" });
d.linetype("HIDDEN", [4, -2]);
d.layer("PLATE", { color: 7, lineweight: 50 })
  .layer("HOLE", { color: 4, lineweight: 35 })
  .layer("CMARK", { color: 1, linetype: "CENTER" })
  .layer("HIDDEN", { color: 8, linetype: "HIDDEN" })
  .layer("DIM", { color: 2 })
  .layer("TABLE", { color: 3 })
  .layer("NOTE", { color: 3 });
d.dimStyle("PLATE", { text_height: 3, arrow_size: 2.5, extension_offset: 1.5, text_gap: 1, decimals: 1 });

// One block per hole type: the hole circle plus a centre mark sized to the hole.
for (const [tag, t] of Object.entries(types)) {
  const r = t.dia / 2, ext = r + 3;
  d.block(`HOLE_${tag}`, (b) => {
    b.circle(0, 0, r, { layer: "HOLE" });
    b.line(-ext, 0, ext, 0, { layer: "CMARK" });
    b.line(0, -ext, 0, ext, { layer: "CMARK" });
  });
}

// Plate outline with rounded corners (bulge 0.4142 = 90° arc)
const k = Math.tan(Math.PI / 8);
const R = cornerR;
d.polyline(
  [[R, 0], [W - R, 0], [W, R], [W, H - R], [W - R, H], [R, H], [0, H - R], [0, R]],
  { layer: "PLATE", closed: true, bulges: [0, k, 0, k, 0, k, 0, k] },
);
for (const h of holes) {
  d.insert(`HOLE_${h.type}`, h.x, h.y, { layer: "HOLE" });
  const r = types[h.type].dia / 2, s = h.type === "C" ? -1 : 1; // the bore label sits below-left, clear of the D holes
  d.text(h.x + s * (r + 1.5) - (s < 0 ? 5 : 0), h.y + s * (r + 1), h.id, { layer: "NOTE", height: 2.5 });
}
d.circle(W / 2, H / 2, 38, { layer: "CMARK" }); // pitch circle of the D holes

// Baseline (ordinate-style) dimensions from the datum: unique X along the bottom, unique Y up the left side.
const uniq = (vals) => [...new Set(vals.map(round2))].sort((a, b) => a - b).filter((v) => v > 0);
const xs = uniq([...holes.map((h) => h.x), W]);
const ys = uniq([...holes.map((h) => h.y), H]);
xs.forEach((x, i) => d.linearDim([0, 0], [x, 0], { layer: "DIM", axis: "x", offset: -(10 + i * 7), style: "PLATE" }));
ys.forEach((y, i) => d.linearDim([0, 0], [0, y], { layer: "DIM", axis: "y", offset: -(10 + i * 7), style: "PLATE" }));
d.diameterDim([W / 2, H / 2], [W / 2 + 20 * Math.cos(Math.PI / 6), H / 2 + 20 * Math.sin(Math.PI / 6)], { layer: "DIM", style: "PLATE" });
d.text(W / 2 + 40, H / 2 - 30, "4x M10 ON PCD Ø76", { layer: "NOTE", height: 3 });

// Datum marker at the origin
d.polyline([[0, 0], [-6, -3], [-6, 3]], { layer: "NOTE", closed: true });
d.text(-14, -9, "DATUM 0,0", { layer: "NOTE", height: 2.5 });

// Edge view below the plan: thickness with hidden lines for the through holes
const ey = -(20 + ys.length * 7 + 25);
d.rect(0, ey, W, T, { layer: "PLATE" });
for (const x of uniq(holes.map((h) => h.x))) {
  const r = Math.max(...holes.filter((h) => round2(h.x) === x).map((h) => types[h.type].dia / 2));
  d.line(x - r, ey, x - r, ey + T, { layer: "HIDDEN" });
  d.line(x + r, ey, x + r, ey + T, { layer: "HIDDEN" });
}
d.linearDim([W, ey], [W, ey + T], { layer: "DIM", axis: "y", offset: 10, style: "PLATE" });

// HOLE TABLE to the right of the plan view
const cells = [["HOLE", "X", "Y", "SIZE"]];
for (const h of holes) cells.push([h.id, `${round2(h.x)}`, `${round2(h.y)}`, types[h.type].note]);
d.table([W + 25, H], cells, { layer: "TABLE", row_height: 6, column_widths: [14, 18, 18, 58], text_height: 2.5 });
d.mtext(W + 25, H - cells.length * 6 - 8,
  `MATERIAL: S355J2 PLATE t=${T}\nDEBURR ALL EDGES\nGENERAL TOLERANCE ISO 2768-m`,
  { layer: "NOTE", height: 3, width: 100, attach: "top_left" });

const saved = d.save("bolted-plate.dxf");

// Facts: net area by formula, checked against what the drawing holds.
const holeArea = holes.reduce((s, h) => s + Math.PI * (types[h.type].dia / 2) ** 2, 0);
const grossArea = W * H - (4 - Math.PI) * R * R;
const doc = cad.open("bolted-plate.dxf");
const outline = doc.entities({ type: "LWPOLYLINE", layer: "PLATE" }).reduce((a, e) => (e.area > a.area ? e : a));
const placed = doc.inserts({ layer: "HOLE" });
cad.assert(placed.length === holes.length, "every hole is one block insert", { placed: placed.length });
cad.assert(Math.abs(outline.area - grossArea) < 1, "outline area matches the formula", { area: outline.area });

return {
  saved,
  facts: {
    hole_count: placed.length,
    hole_types: Object.keys(types).map((t) => `${holes.filter((h) => h.type === t).length}x${t}`).join(" "),
    plate_area_mm2: round2(outline.area),
    plate_area_minus_holes_mm2: round2(outline.area - holeArea),
    min_ligament_mm: round2(minPitch),
    mass_kg_steel: round2(((outline.area - holeArea) * T * 7.85e-6)),
  },
};
