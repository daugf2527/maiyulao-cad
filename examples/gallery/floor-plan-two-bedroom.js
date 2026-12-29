// Two-bedroom apartment floor plan: double-line walls, door/window blocks, room names with net areas, chain and overall dimensions.
// Run: maiyulao-cad eval --file examples/gallery/floor-plan-two-bedroom.js --json
const d = new cad.Drawing({ units: "mm" });
d.layer("A-WALL", { color: 7, lineweight: 50 })
  .layer("A-WALL-PATT", { color: 8 })
  .layer("A-DOOR", { color: 42 })
  .layer("A-GLAZ", { color: 4 })
  .layer("A-AREA", { color: 3 })
  .layer("A-AREA-GROSS", { color: 9 })
  .layer("A-ANNO-TEXT", { color: 2 })
  .layer("A-ANNO-DIMS", { color: 1 });
d.dimStyle("ARCH-100", { text_height: 250, arrow_size: 150, extension_offset: 100, extension_length: 150, text_gap: 60, decimals: 0 });

const EXT = 240, INT = 120;                 // exterior / interior wall thickness
const XS = [0, 3300, 7500, 10800];          // wall centreline axes, west to east
const W = XS[3], H = 8400;

// Rooms by wall centrelines [x0, y0, x1, y1]
const rooms = [
  { name: "MASTER BEDROOM", c: [0, 0, 3300, 5400] },
  { name: "BATHROOM", c: [0, 5400, 3300, 8400] },
  { name: "LIVING / DINING", c: [3300, 0, 7500, 8400] },
  { name: "BEDROOM 2", c: [7500, 0, 10800, 4500] },
  { name: "KITCHEN", c: [7500, 4500, 10800, 8400] },
];

// Wall runs as centreline segments with thickness
const walls = [
  [0, 0, W, 0, EXT], [0, H, W, H, EXT], [0, 0, 0, H, EXT], [W, 0, W, H, EXT],
  [3300, 0, 3300, H, INT], [7500, 0, 7500, H, INT],
  [0, 5400, 3300, 5400, INT], [7500, 4500, W, 4500, INT],
];

// Openings: wall axis, position along it, width, kind
const doors = [
  { at: [3300, 4200], w: 900, rot: 90 },    // master bedroom, swings west
  { at: [3300, 6300], w: 800, rot: 90 },    // bathroom, swings west
  { at: [7500, 3300], w: 900, rot: 270 },   // bedroom 2, swings east
  { at: [7500, 6600], w: 900, rot: 270 },   // kitchen, swings east
  { at: [5100, H], w: 1000, rot: 180 },     // entrance, swings in
];
const windows = [
  { x: 900, y: 0, w: 1500 }, { x: 4500, y: 0, w: 1800 }, { x: 8400, y: 0, w: 1500 },
  { x: 1200, y: H, w: 900 }, { x: 8700, y: H, w: 1200 },
];

function wallRect(x0, y0, x1, y1, t) {
  const h = t / 2;
  return x0 === x1
    ? [[x0 - h, y0 - h], [x0 + h, y0 - h], [x0 + h, y1 + h], [x0 - h, y1 + h]]
    : [[x0 - h, y0 - h], [x1 + h, y0 - h], [x1 + h, y0 + h], [x0 - h, y0 + h]];
}
function box(x0, y0, x1, y1) { return [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]; }

// Door hole: hinge position and direction depend on rotation, opening spans w along the wall
function doorHole(dr) {
  const [x, y] = dr.at, t = 400;
  if (dr.rot === 180) return box(x, y - t, x + dr.w, y + t);
  return box(x - t / 2, y, x + t / 2, y + dr.w);
}

// Blocks: door leaf + swing (unit at hinge), window as 4-line frame per 1000 mm length
function doorBlock(w) {
  d.block("DOOR-" + w, (b) => {
    b.line(0, 0, 0, w, { layer: "A-DOOR" });
    b.line(40, 0, 40, w, { layer: "A-DOOR" });
    b.arc(0, 0, w, 0, 90, { layer: "A-DOOR" });
  });
}
for (const w of [800, 900, 1000]) doorBlock(w);
d.block("WIN-1000", (b) => {
  for (const y of [-120, -40, 40, 120]) b.line(0, y, 1000, y, { layer: "A-GLAZ" });
  b.line(0, -120, 0, 120, { layer: "A-GLAZ" });
  b.line(1000, -120, 1000, 120, { layer: "A-GLAZ" });
});

// Walls = union of runs minus openings; outline + poché hatch
const runs = walls.map((r) => wallRect(...r));
const holes = doors.map(doorHole).concat(windows.map((wn) => box(wn.x, wn.y - 200, wn.x + wn.w, wn.y + 200)));
const wallBody = cad.booleanPolygons("difference", cad.booleanPolygons("union", runs, []), holes);
for (const p of wallBody.polygons) {
  d.polyline(p.exterior, { layer: "A-WALL", closed: true });
  for (const hole of p.holes) d.polyline(hole, { layer: "A-WALL", closed: true });
}
d.hatch(wallBody, { layer: "A-WALL-PATT", pattern: "ANSI31", scale: 15 });

// Door and window inserts at the wall face
for (const dr of doors) {
  const [x, y] = dr.at;
  const face = dr.rot === 90 ? [x - INT / 2, y] : dr.rot === 270 ? [x + INT / 2, y + dr.w] : [x + dr.w, y - EXT / 2];
  d.insert("DOOR-" + dr.w, face[0], face[1], { layer: "A-DOOR", rotation_deg: dr.rot });
}
for (const wn of windows) d.insert("WIN-1000", wn.x, wn.y, { layer: "A-GLAZ", scale_x: wn.w / 1000, scale_y: 1 });

// Net room boundaries at the inside faces of the walls, labels with computed area
function halfWall(v, lo, hi) { return v === lo || v === hi ? EXT / 2 : INT / 2; }
for (const r of rooms) {
  const [x0, y0, x1, y1] = r.c;
  r.net = [x0 + halfWall(x0, 0, W), y0 + halfWall(y0, 0, H), x1 - halfWall(x1, 0, W), y1 - halfWall(y1, 0, H)];
  r.area = ((r.net[2] - r.net[0]) * (r.net[3] - r.net[1])) / 1e6;
  d.polyline(box(...r.net), { layer: "A-AREA", closed: true });
  const cx = (x0 + x1) / 2, cy = (y0 + y1) / 2;
  d.text(cx, cy + 180, r.name, { layer: "A-ANNO-TEXT", height: 250, justify: "center" });
  d.text(cx, cy - 220, r.area.toFixed(2) + " m2", { layer: "A-ANNO-TEXT", height: 180, justify: "center" });
}
const G = EXT / 2;
d.polyline(box(-G, -G, W + G, H + G), { layer: "A-AREA-GROSS", closed: true });

// Dimensions: chain on axes (inner line), overall to outer faces (outer line)
const dim = (p1, p2, axis, offset) => d.linearDim(p1, p2, { layer: "A-ANNO-DIMS", axis, offset, style: "ARCH-100" });
for (let i = 0; i < XS.length - 1; i++) dim([XS[i], -G], [XS[i + 1], -G], "x", -900);
dim([-G, -G], [W + G, -G], "x", -1500);
const westYs = [0, 5400, H], eastYs = [0, 4500, H];
for (let i = 0; i < 2; i++) {
  dim([-G, westYs[i]], [-G, westYs[i + 1]], "y", -900);
  dim([W + G, eastYs[i]], [W + G, eastYs[i + 1]], "y", 900);
}
dim([-G, -G], [-G, H + G], "y", -1500);
for (const wn of windows.filter((v) => v.y === 0)) dim([wn.x, -G], [wn.x + wn.w, -G], "x", -450);
d.text(W / 2, -2600, "TWO-BEDROOM APARTMENT - FLOOR PLAN 1:100", { layer: "A-ANNO-TEXT", height: 350, justify: "center" });

const saved = d.save("floor-plan-two-bedroom.dxf");

// Measure the room areas back from the saved file and check them against the labels
const doc = cad.open("floor-plan-two-bedroom.dxf");
const loops = doc.loops({ layer: "A-AREA" });
const areas = {};
for (const r of rooms) {
  const hit = loops.filter((l) => l.centroid[0] > r.net[0] && l.centroid[0] < r.net[2] && l.centroid[1] > r.net[1] && l.centroid[1] < r.net[3]);
  cad.assert(hit.length === 1, "one loop per room", { room: r.name });
  cad.assert(Math.abs(hit[0].area / 1e6 - r.area) < 1e-6, "label matches measured area", { room: r.name });
  areas[r.name] = Math.round(hit[0].area / 1e4) / 100;
}
const gross = doc.loops({ layer: "A-AREA-GROSS" })[0].area / 1e6;
const net = Object.values(areas).reduce((a, b) => a + b, 0);
return {
  saved,
  facts: {
    rooms: rooms.length,
    master_bedroom_m2: areas["MASTER BEDROOM"],
    bedroom2_m2: areas["BEDROOM 2"],
    living_dining_m2: areas["LIVING / DINING"],
    kitchen_m2: areas["KITCHEN"],
    bathroom_m2: areas["BATHROOM"],
    net_area_m2: Math.round(net * 100) / 100,
    gross_area_m2: Math.round(gross * 100) / 100,
    doors: doc.inserts({ layer: "A-DOOR" }).length,
    windows: doc.inserts({ layer: "A-GLAZ" }).length,
  },
};
