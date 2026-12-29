// Draws a ground-floor slab plan with rooms on AREA and finish hatches per layer, then reopens it and measures a quantity takeoff.
// Run: maiyulao-cad eval --file examples/gallery/quantity-takeoff.js --json
const OUT = "quantity-takeoff.dxf";
const SLAB_W = 12000, SLAB_H = 8400, EDGE = 150; // slab outline and edge zone outside the rooms (mm)
const FINISHES = {
  "FIN-TILE": { color: 4, pattern: "ANSI37", scale: 95 },
  "FIN-TIMBER": { color: 30, pattern: "ANSI32", scale: 20 },
  "FIN-VINYL": { color: 6, pattern: "ANSI31", scale: 40 },
};
// Room schedule: name, x, y, w, h (finished-floor extents inside walls), finish layer.
const ROOMS = [
  ["LIVING", 150, 150, 5700, 4500, "FIN-TIMBER"],
  ["KITCHEN", 6000, 150, 3600, 3000, "FIN-TILE"],
  ["WC", 9750, 150, 2100, 1800, "FIN-TILE"],
  ["LAUNDRY", 9750, 2100, 2100, 1050, "FIN-VINYL"],
  ["HALL", 6000, 3300, 5850, 1350, "FIN-VINYL"],
  ["BED 1", 150, 4800, 4200, 3450, "FIN-TIMBER"],
  ["BED 2", 4500, 4800, 3600, 3450, "FIN-TIMBER"],
  ["BATH", 8250, 4800, 3600, 3450, "FIN-TILE"],
];

const d = new cad.Drawing({ units: "mm", dimension_height: 180 });
d.layer("SLAB", { color: 8, lineweight: 50 })
  .layer("AREA", { color: 3 })
  .layer("LABEL", { color: 7 })
  .layer("DIM", { color: 32 });
for (const [name, f] of Object.entries(FINISHES)) d.layer(name, { color: f.color });
d.dimStyle("Plan", { text_height: 180, arrow_size: 120, decimals: 0 });

const rectPts = (x, y, w, h) => [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];

// Slab edge with a 1200 x 600 service void in the hall.
const VOID = [7200, 3450, 1200, 600];
d.polyline(rectPts(0, 0, SLAB_W, SLAB_H), { closed: true, layer: "SLAB" });
d.polyline(rectPts(...VOID), { closed: true, layer: "SLAB" });
d.hatch(rectPts(...VOID), { layer: "SLAB", pattern: "SOLID" });

for (const [name, x, y, w, h, fin] of ROOMS) {
  const pts = rectPts(x, y, w, h);
  d.polyline(pts, { closed: true, layer: "AREA" });
  const f = FINISHES[fin];
  // The hall finish stops at the stair void.
  const holes = name === "HALL" ? [rectPts(...VOID)] : [];
  d.hatch({ points: pts, holes }, { layer: fin, pattern: f.pattern, pattern_scale: f.scale });
  d.text(x + w / 2, y + h / 2 + 120, name, { layer: "LABEL", height: 200, justify: "MC" });
  d.text(x + w / 2, y + h / 2 - 200, fin.slice(4), { layer: "LABEL", height: 120, justify: "MC" });
}

// Design schedule from the room list (gross room areas, before the void), checked later against the measured drawing.
const schedule = [["ROOM", "FINISH", "AREA m2"]].concat(ROOMS.map(([n, , , w, h, fin]) => [n, fin.slice(4), (w * h / 1e6).toFixed(2)]));
d.table([SLAB_W + 800, SLAB_H], schedule, { row_height: 450, column_widths: [1800, 1500, 1500], text_height: 200, layer: "LABEL" });

// Overall slab dimensions.
d.linearDim([0, 0], [SLAB_W, 0], { layer: "DIM", axis: "x", offset: -800, style: "Plan" });
d.linearDim([0, 0], [0, SLAB_H], { layer: "DIM", axis: "y", offset: -800, style: "Plan" });
const saved = d.save(OUT);
d.close();

// ---------- reopen and measure ----------
const doc = cad.open(OUT, { layout: "Model" });
cad.assert(doc.summary().insunits_code === 4, "Takeoff expects millimetres");
const m2 = (a) => Math.round(a / 1e4) / 100;     // mm2 -> m2, 2 decimals
const m = (l) => Math.round(l / 10) / 100;       // mm -> m, 2 decimals

// Rooms: closed loops on AREA, named by the label that falls inside each loop.
const loops = doc.loops({ layer: "AREA" });
const labels = doc.texts({ layer: "LABEL" }).filter((t) => !t.text.startsWith("FIN") && t.height === 200);
const rooms = {};
for (const t of labels) {
  const hit = loops.find((l) => t.x > l.bbox[0] && t.x < l.bbox[2] && t.y > l.bbox[1] && t.y < l.bbox[3]);
  cad.assert(!!hit, "Label outside every room: " + t.text);
  rooms[t.text] = { area_m2: m2(hit.area), perimeter_m: m(hit.perimeter) };
}
// Every scheduled area must match the measured AREA loop.
const mismatched = schedule.slice(1).filter(([n, , a]) => Math.abs(rooms[n].area_m2 - Number(a)) > 0.01).map(([n]) => n);
cad.assert(mismatched.length === 0, "Schedule disagrees with drawing", { mismatched });

// Finishes: hatch area and loop perimeter (skirting length basis) per finish layer.
const finishes = {};
for (const layer of Object.keys(FINISHES)) {
  const hatches = doc.entities({ type: "HATCH", layer });
  const net = cad.booleanPolygons("union", hatches, []);
  finishes[layer] = {
    count: hatches.length,
    area_m2: m2(net.area),
    skirting_mm: hatches.reduce((s, h) => s + h.perimeter.outer, 0),
  };
}

// Slab: outline minus voids, and the edge strip not covered by any room.
const slabOutline = doc.loops({ layer: "SLAB" }).sort((a, b) => b.area - a.area);
const gross = slabOutline[0].area;
const voids = slabOutline.slice(1).reduce((s, l) => s + l.area, 0);
const roomSum = loops.reduce((s, l) => s + l.area, 0);
const finishSum = Object.values(finishes).reduce((s, f) => s + f.area_m2, 0);
cad.assert(Math.abs(finishSum - m2(roomSum - voids)) < 0.05, "Finish areas do not reconcile with rooms", { finishSum });

return {
  saved,
  facts: {
    room_count: loops.length,
    slab_gross_m2: m2(gross),
    slab_net_m2: m2(gross - voids),
    slab_perimeter_m: m(slabOutline[0].perimeter),
    rooms_total_m2: m2(roomSum),
    walls_and_edge_m2: m2(gross - roomSum),
    tile_m2: finishes["FIN-TILE"].area_m2,
    timber_m2: finishes["FIN-TIMBER"].area_m2,
    vinyl_m2: finishes["FIN-VINYL"].area_m2,
    skirting_total_m: m(Object.values(finishes).reduce((s, f) => s + f.skirting_mm, 0)),
    living_m2: rooms["LIVING"].area_m2,
    bath_m2: rooms["BATH"].area_m2,
    schedule_mismatches: mismatched.length,
  },
};
