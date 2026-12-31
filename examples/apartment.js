// Equivalent JS/TS example to examples/apartment.json for `maiyulao-cad eval` / MCP `cad_eval`.
// Run: maiyulao-cad eval --file examples/apartment.js --json
const d = new cad.Drawing({ units: "mm", dimension_height: 168 });

d.layer("WALL", { color: 7 })
  .layer("FURN", { color: 153 })
  .layer("LABEL", { color: 7 })
  .layer("DIM", { color: 32 })
  .layer("AREA", { color: 8 })
  .layer("GLASS", { color: 4 })
  .layer("SHEET", { color: 9 })
  .layer("DOOR", { color: 42 });

d.block("Door900", (b) => {
  b.line(0, 0, 0, 900, { layer: "DOOR" });
  b.line(45, 0, 45, 899, { layer: "DOOR" });
  b.arc(0, 0, 900, 0, 90, { layer: "DOOR" });
});

d.block("Window1800", (b) => {
  b.rect(0, 30, 1800, 120, { layer: "GLASS" });
  b.line(0, 90, 1800, 90, { layer: "GLASS" });
  b.line(900, 30, 900, 150, { layer: "GLASS" });
});

d.block("Chair", (b) => {
  b.rect(-190, -160, 380, 320, { layer: "FURN" });
  b.line(-190, -105, 190, -105, { layer: "FURN" });
});

function wallH(x0, y0, x1, y1) {
  d.rect(x0, y0, x1 - x0, y1 - y0, { layer: "WALL" });
  d.line(x0, y0 + 60, x1, y0 + 60, { layer: "WALL" });
  d.line(x0, y0 + 120, x1, y0 + 120, { layer: "WALL" });
}

function wallV(x0, y0, x1, y1) {
  d.rect(x0, y0, x1 - x0, y1 - y0, { layer: "WALL" });
  d.line(x0 + 60, y0, x0 + 60, y1, { layer: "WALL" });
  d.line(x0 + 120, y0, x0 + 120, y1, { layer: "WALL" });
}

// Gross exterior outline on a dedicated AREA layer (72 m2 including walls)
d.rect(0, 0, 10000, 7200, { layer: "AREA" });

// South exterior wall + openings
wallH(0, 0, 650, 180);
d.insert("Window1800", 650, 0, { layer: "GLASS" });
wallH(2450, 0, 3900, 180);
d.insert("Door900", 3900, 180, { layer: "DOOR" });
wallH(4800, 0, 6900, 180);
d.insert("Window1800", 6900, 0, { layer: "GLASS" });
wallH(8700, 0, 10000, 180);

// North exterior wall + windows
wallH(0, 7020, 900, 7200);
d.insert("Window1800", 900, 7020, { layer: "GLASS" });
wallH(2700, 7020, 3650, 7200);
d.insert("Window1800", 3650, 7020, { layer: "GLASS" });
wallH(5450, 7020, 6950, 7200);
d.insert("Window1800", 6950, 7020, { layer: "GLASS" });
wallH(8750, 7020, 10000, 7200);

// West and East exterior walls
wallV(0, 180, 180, 7020);
wallV(9820, 180, 10000, 7020);

// Interior partition walls + doors
for (const [y0, y1] of [[180, 1330], [2230, 3720], [4620, 7020]]) {
  d.rect(5800, y0, 150, y1 - y0, { layer: "WALL" });
  d.line(5875, y0, 5875, y1, { layer: "WALL" });
}
d.insert("Door900", 5950, 2230, { layer: "DOOR", rotation_deg: 270 });
d.insert("Door900", 5950, 4620, { layer: "DOOR", rotation_deg: 270 });
d.rect(5950, 3030, 3870, 150, { layer: "WALL" });
d.line(5950, 3105, 9820, 3105, { layer: "WALL" });

// Key furniture
d.rect(1330, 1190, 1530, 830, { layer: "FURN" });
for (const [x, y, rot] of [[1720, 945, 0], [1720, 2265, 180], [2470, 945, 0], [2470, 2265, 180]]) {
  d.insert("Chair", x, y, { layer: "FURN", rotation_deg: rot });
}
d.rect(7250, 4800, 1840, 2100, { layer: "FURN" });
d.rect(7070, 360, 1790, 700, { layer: "FURN" });
d.insert("Chair", 7970, 1380, { layer: "FURN", rotation_deg: 180 });

// Room labels
for (const [x, y, name] of [
  [3130, 3820, "客厅"],
  [1850, 2660, "餐厅"],
  [7840, 3770, "卧室"],
  [7770, 2220, "书房"],
  [4500, 1360, "玄关"],
]) {
  d.text(x, y, name, { layer: "LABEL", height: 240 });
}

// Linear dimensions (derived from the coordinates above — internal consistency only)
d.linearDim([0, 7200], [10000, 7200], { layer: "DIM", axis: "x", offset: 740 });
d.linearDim([0, 0], [0, 7200], { layer: "DIM", axis: "y", offset: -680 });
d.linearDim([0, 0], [5800, 0], { layer: "DIM", axis: "x", offset: -610 });
d.linearDim([5800, 0], [10000, 0], { layer: "DIM", axis: "x", offset: -610 });
d.linearDim([10000, 0], [10000, 3030], { layer: "DIM", axis: "y", offset: 630 });
d.linearDim([10000, 3030], [10000, 7200], { layer: "DIM", axis: "y", offset: 630 });

// Save to a fresh output file and verify AREA loop immediately in the same script
const outPath = "apartment-js.dwg";
const saved = d.save(outPath);
const areaLoops = cad.measure(outPath, { loops: true, layer: "AREA" });
return { saved, areaLoops };
