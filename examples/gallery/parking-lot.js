// Surface car park: 90-degree bays in four rows around two drive aisles, accessible bays, numbered stalls, landscape strip and islands.
// Run: maiyulao-cad eval --file examples/gallery/parking-lot.js --json
const d = new cad.Drawing({ units: "mm" });
d.linetype("CENTER", [1200, -300, 300, -300], { description: "Centre ____ _ ____" });
d.layer("C-PRKG-STRP", { color: 7 })
  .layer("C-PRKG-ACC", { color: 5 })
  .layer("C-PRKG-NUMB", { color: 2 })
  .layer("C-PRKG-STOP", { color: 8 })
  .layer("C-PVMT-EDGE", { color: 7, lineweight: 50 })
  .layer("C-ROAD-CNTR", { color: 1, linetype: "CENTER" })
  .layer("C-ROAD-ARRW", { color: 7 })
  .layer("L-PLNT", { color: 3 })
  .layer("L-PLNT-PATT", { color: 82 })
  .layer("C-PROP", { color: 6, lineweight: 35 })
  .layer("C-ANNO-TEXT", { color: 2 })
  .layer("C-ANNO-DIMS", { color: 4 });
d.dimStyle("CIVIL-200", { text_height: 450, arrow_size: 300, extension_offset: 200, extension_length: 300, text_gap: 120, decimals: 0 });

// Geometry standards (mm)
const BAY_W = 2500, BAY_D = 5000, AISLE = 6000, ACC_W = 3700, TRANSFER = 1200, STRIP = 3000;
const BAYS_PER_ROW = 20;
const X0 = AISLE, X1 = AISLE + BAYS_PER_ROW * BAY_W;       // bays sit between two cross aisles
const PAVE = [0, 0, X1 + AISLE, 4 * BAY_D + 2 * AISLE];     // paved area
const box = (x0, y0, x1, y1) => [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];

// Stall blocks: base point at the bottom-left; `aisleUp` puts the open end and number toward +y
function stallBlock(name, width, aisleUp, accessible) {
  d.block(name, (b) => {
    const lay = accessible ? "C-PRKG-ACC" : "C-PRKG-STRP";
    b.line(0, 0, 0, BAY_D, { layer: "C-PRKG-STRP" });
    b.line(width, 0, width, BAY_D, { layer: "C-PRKG-STRP" });
    const stopY = aisleUp ? 600 : BAY_D - 750;
    const bayW = accessible ? width - TRANSFER : width;
    b.rect(bayW / 2 - 900, stopY, 1800, 150, { layer: "C-PRKG-STOP" });
    if (accessible) {
      b.hatch(box(bayW, 0, width, BAY_D), { layer: lay, pattern: "ANSI31", scale: 40 });
      b.line(bayW, 0, bayW, BAY_D, { layer: lay });
      b.circle(bayW / 2, BAY_D / 2, 600, { layer: lay });
      b.text(bayW / 2, BAY_D / 2 - 150, "ACC", { layer: lay, height: 300, justify: "center" });
    }
    b.attdef("NO", bayW / 2 - 450, aisleUp ? BAY_D - 700 : 400, { layer: "C-PRKG-NUMB", height: 350, default: "A00", prompt: "Bay number" });
  });
}
for (const up of [true, false]) {
  stallBlock(up ? "BAY-N" : "BAY-S", BAY_W, up, false);
  stallBlock(up ? "ACC-N" : "ACC-S", ACC_W, up, true);
}
d.block("TREE", (b) => {
  b.circle(0, 0, 1500, { layer: "L-PLNT" });
  b.circle(0, 0, 150, { layer: "L-PLNT" });
  for (let i = 0; i < 6; i++) {
    const a = (i * Math.PI) / 3;
    b.line(150 * Math.cos(a), 150 * Math.sin(a), 1400 * Math.cos(a), 1400 * Math.sin(a), { layer: "L-PLNT" });
  }
});

// Rows: y of the bay base, which side the aisle is on, accessible bays at the entrance end, island slots
const ISLAND = 10;                                          // slot index replaced by a landscape island
const rows = [
  { letter: "A", y: 0, up: true, acc: 4, island: false },
  { letter: "B", y: BAY_D + AISLE, up: false, acc: 0, island: true },
  { letter: "C", y: 2 * BAY_D + AISLE, up: true, acc: 0, island: true },
  { letter: "D", y: 3 * BAY_D + 2 * AISLE, up: false, acc: 2, island: false },
];
const islands = [];
function fillRow(row) {
  let x = X0, n = 0, slot = 0;
  const label = () => row.letter + String(++n).padStart(2, "0");
  for (let i = 0; i < row.acc; i++, x += ACC_W) d.insert(row.up ? "ACC-N" : "ACC-S", x, row.y, { layer: "C-PRKG-ACC", attrs: { NO: label() } });
  slot = Math.ceil((x - X0) / BAY_W);
  x = X0 + slot * BAY_W;                                    // continue on the standard bay grid
  for (; slot < BAYS_PER_ROW; slot++, x += BAY_W) {
    if (row.island && slot === ISLAND) { islands.push([x, row.y]); continue; }
    d.insert(row.up ? "BAY-N" : "BAY-S", x, row.y, { layer: "C-PRKG-STRP", attrs: { NO: label() } });
  }
  return n;
}
const perRow = rows.map(fillRow);

// Pavement and landscape: site minus paved area (incl. entrance) is the planting strip
const entrance = box(-STRIP - 10, BAY_D, 0, BAY_D + AISLE);
const pave = cad.booleanPolygons("union", [box(...PAVE), entrance], []);
const site = box(-STRIP, -STRIP, PAVE[2] + STRIP, PAVE[3] + STRIP);
const islandUnion = cad.booleanPolygons("union", islands.map(([x, y]) => box(x, y, x + BAY_W, y + BAY_D)), []);
const islandPolys = islandUnion.polygons;
const strip = cad.booleanPolygons("difference", [site], pave);
for (const p of pave.polygons) d.polyline(p.exterior, { layer: "C-PVMT-EDGE", closed: true });
for (const p of islandPolys) d.polyline(p.exterior, { layer: "C-PVMT-EDGE", closed: true });
d.hatch(strip, { layer: "L-PLNT-PATT", pattern: "DOTS", scale: 300 });
d.hatch(islandUnion, { layer: "L-PLNT-PATT", pattern: "DOTS", scale: 300 });
d.polyline(site, { layer: "C-PROP", closed: true });
for (const p of islandPolys) {
  const xs = p.exterior.map((v) => v[0]), ys = p.exterior.map((v) => v[1]);
  const cx = (Math.min(...xs) + Math.max(...xs)) / 2;
  for (const f of [0.25, 0.75]) d.insert("TREE", cx, Math.min(...ys) + f * (Math.max(...ys) - Math.min(...ys)), { layer: "L-PLNT", scale: 0.8 });
}
for (let x = 6000; x < PAVE[2]; x += 10000) for (const y of [-STRIP / 2, PAVE[3] + STRIP / 2]) d.insert("TREE", x, y, { layer: "L-PLNT", scale: 0.9 });

// Drive aisles: dashed centrelines and two-way flow arrows
const aisleYs = [BAY_D + AISLE / 2, 3 * BAY_D + 1.5 * AISLE];
for (const y of aisleYs) d.line(AISLE / 2, y, PAVE[2] - AISLE / 2, y, { layer: "C-ROAD-CNTR" });
for (const x of [AISLE / 2, PAVE[2] - AISLE / 2]) d.line(x, aisleYs[0], x, aisleYs[1], { layer: "C-ROAD-CNTR" });
d.line(-STRIP, aisleYs[0], AISLE / 2, aisleYs[0], { layer: "C-ROAD-CNTR" });
function arrow(x, y, dir) {
  d.polyline([[x - dir * 1500, y], [x, y]], { layer: "C-ROAD-ARRW", width: 150 });
  d.polyline([[x, y], [x + dir * 900, y]], { layer: "C-ROAD-ARRW", widths: [[700, 0], [0, 0]] });
}
for (const y of aisleYs) for (const x of [X0 + 12500, X1 - 12500]) { arrow(x, y + 1500, 1); arrow(x, y - 1500, -1); }
d.text(-STRIP / 2, BAY_D + AISLE + 600, "IN / OUT", { layer: "C-ANNO-TEXT", height: 500, justify: "center" });

// Dimensions: bay width and depth, aisle width, overall paved area
const dim = (p1, p2, axis, offset) => d.linearDim(p1, p2, { layer: "C-ANNO-DIMS", axis, offset, style: "CIVIL-200" });
const right = PAVE[2] + STRIP;
dim([right, 0], [right, BAY_D], "y", 1500);
dim([right, BAY_D], [right, BAY_D + AISLE], "y", 1500);
dim([right, BAY_D + AISLE], [right, 3 * BAY_D + AISLE], "y", 1500);
dim([right, 3 * BAY_D + AISLE], [right, 3 * BAY_D + 2 * AISLE], "y", 1500);
dim([right, 3 * BAY_D + 2 * AISLE], [right, PAVE[3]], "y", 1500);
dim([right, 0], [right, PAVE[3]], "y", 3500);
const xTop = X1 - 2 * BAY_W;
dim([xTop, PAVE[3] + STRIP], [xTop + BAY_W, PAVE[3] + STRIP], "x", 1500);
dim([0, PAVE[3] + STRIP], [PAVE[2], PAVE[3] + STRIP], "x", 3500);

// Schedule note from the row fill, then save and count the stalls back from the inserts
const plannedTotal = perRow.reduce((a, b) => a + b, 0);
const plannedAcc = rows.reduce((n, r) => n + r.acc, 0);
const required = Math.ceil(plannedTotal / 25);              // 1 accessible bay per 25 (or part)
cad.assert(plannedAcc >= required, "enough accessible bays", { plannedAcc, required });
d.mtext(0, -STRIP - 1500, [
  "SURFACE CAR PARK 1:500",
  "BAYS " + BAY_W + " x " + BAY_D + " @ 90 DEG, AISLES " + AISLE + " TWO-WAY",
  "STANDARD " + (plannedTotal - plannedAcc) + " / ACCESSIBLE " + plannedAcc + " / TOTAL " + plannedTotal,
].join("\n"), { layer: "C-ANNO-TEXT", height: 600, width: 40000, attach: "top_left" });

const saved = d.save("parking-lot.dxf");
const doc = cad.open("parking-lot.dxf");
const count = (names) => names.reduce((n, b) => n + doc.inserts({ block: b }).length, 0);
const standard = count(["BAY-N", "BAY-S"]), accessible = count(["ACC-N", "ACC-S"]);
cad.assert(standard + accessible === plannedTotal && accessible === plannedAcc, "saved stalls match the row fill");
const numbers = doc.inserts({ block: "BAY-N" }).concat(doc.inserts({ block: "BAY-S" })).map((i) => i.attrs.NO);
cad.assert(new Set(numbers).size === standard, "bay numbers are unique");
const pavedArea = (pave.area - islandUnion.area) / 1e6, plantedArea = (strip.area + islandUnion.area) / 1e6;
return {
  saved,
  facts: {
    rows: rows.length,
    bays_per_row: perRow.join("/"),
    standard_bays: standard,
    accessible_bays: accessible,
    accessible_required: required,
    total_bays: standard + accessible,
    landscape_islands: islandPolys.length,
    paved_area_m2: Math.round(pavedArea),
    planted_area_m2: Math.round(plantedArea),
    paved_m2_per_bay: Math.round((pavedArea / plannedTotal) * 10) / 10,
  },
};
