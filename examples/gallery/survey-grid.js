// Site survey sheet on a local coordinate grid: spot-level POINTs, boundary with computed bearings and distances, coordinate schedule and north arrow.
// Run: maiyulao-cad eval --file examples/gallery/survey-grid.js --json
const d = new cad.Drawing({ units: "mm", point_display_mode: 3, point_display_size: 300 });

d.layer("V-GRID", { color: 9 })
  .layer("V-GRID-TEXT", { color: 8 })
  .layer("V-POINT", { color: 2 })
  .layer("V-LEVEL", { color: 3 })
  .layer("V-BOUNDARY", { color: 1, lineweight: 50 })
  .layer("V-BRG", { color: 1 })
  .layer("V-FEATURE", { color: 4 })
  .layer("V-TEXT", { color: 7 });

// Site grid datum: E 5000.000 m, N 3000.000 m sits at drawing origin; drawing units are mm.
const E0 = 5000, N0 = 3000, GRID = 10, GRID_E = 70, GRID_N = 60;
const X = (e) => (e - E0) * 1000;
const Y = (n) => (n - N0) * 1000;

// Survey observations: id, Easting m, Northing m, reduced level m, code.
const POINTS = [
  ["B1", 5004.200, 3005.100, 101.245, "BND"], ["B2", 5052.750, 3002.400, 100.870, "BND"],
  ["B3", 5056.300, 3031.850, 101.930, "BND"], ["B4", 5041.100, 3046.600, 102.615, "BND"],
  ["B5", 5012.650, 3044.200, 102.380, "BND"], ["B6", 5003.100, 3027.350, 101.760, "BND"],
  ["S1", 5015.000, 3012.000, 101.310, "SL"], ["S2", 5028.000, 3010.500, 101.120, "SL"],
  ["S3", 5041.500, 3011.200, 100.985, "SL"], ["S4", 5013.400, 3025.600, 101.840, "SL"],
  ["S5", 5027.200, 3024.900, 101.655, "SL"], ["S6", 5043.800, 3023.700, 101.470, "SL"],
  ["S7", 5021.600, 3037.300, 102.210, "SL"], ["S8", 5036.900, 3036.100, 102.045, "SL"],
  ["S9", 5049.200, 3034.000, 101.990, "SL"], ["MH1", 5030.400, 3007.500, 100.950, "MH"],
  ["T1", 5009.800, 3035.900, 102.050, "TREE"], ["T2", 5045.000, 3038.500, 102.300, "TREE"],
  ["BM1", 5060.000, 3010.000, 100.500, "BM"],
];
const BOUNDARY = ["B1", "B2", "B3", "B4", "B5", "B6"];

// Grid with coordinate labels along the bottom and left edges.
for (let e = 0; e <= GRID_E; e += GRID) {
  d.line(e * 1000, 0, e * 1000, GRID_N * 1000, { layer: "V-GRID" });
  d.text(e * 1000, -1200, `E ${E0 + e}`, { layer: "V-GRID-TEXT", height: 600, justify: "center" });
}
for (let n = 0; n <= GRID_N; n += GRID) {
  d.line(0, n * 1000, GRID_E * 1000, n * 1000, { layer: "V-GRID" });
  d.text(-800, n * 1000 - 300, `N ${N0 + n}`, { layer: "V-GRID-TEXT", height: 600, justify: "right" });
}

// Point symbols per code; every observation is also a POINT entity at its true position.
d.block("TREE", (b) => {
  b.circle(0, 0, 1500, { layer: "V-FEATURE" });
  for (let k = 0; k < 8; k++) {
    const a = (k * Math.PI) / 4;
    b.line(Math.cos(a) * 400, Math.sin(a) * 400, Math.cos(a) * 1500, Math.sin(a) * 1500, { layer: "V-FEATURE" });
  }
});
d.block("MANHOLE", (b) => {
  b.centeredRect(0, 0, 1200, 1200, { layer: "V-FEATURE" });
  b.circle(0, 0, 450, { layer: "V-FEATURE" });
});
d.block("BENCHMARK", (b) => {
  b.polyline([[0, 700], [-600, -350], [600, -350]], { layer: "V-FEATURE", closed: true });
});
const SYMBOL = { TREE: "TREE", MH: "MANHOLE", BM: "BENCHMARK" };
const byId = {};
for (const [id, e, n, rl, code] of POINTS) {
  const x = X(e), y = Y(n);
  byId[id] = [x, y];
  d.point(x, y, { layer: "V-POINT" });
  if (SYMBOL[code]) d.insert(SYMBOL[code], x, y, { layer: "V-FEATURE" });
  d.text(x + 400, y + 250, rl.toFixed(3), { layer: "V-LEVEL", height: 450 });
  d.text(x + 400, y - 600, id, { layer: "V-POINT", height: 350 });
}

// Boundary traverse: whole-circle bearings from grid north, distances, area and perimeter.
function dms(deg) {
  let s = Math.round(deg * 3600);
  const D = Math.floor(s / 3600); s -= D * 3600;
  const M = Math.floor(s / 60); s -= M * 60;
  return `${D}%%d${String(M).padStart(2, "0")}'${String(s).padStart(2, "0")}"`;
}
const ring = BOUNDARY.map((id) => POINTS.find((p) => p[0] === id));
d.polyline(BOUNDARY.map((id) => byId[id]), { layer: "V-BOUNDARY", closed: true });
const shoelace = ring.reduce((s, a, i) => {
  const b = ring[(i + 1) % ring.length];
  return s + a[1] * b[2] - b[1] * a[2];
}, 0);
const area = Math.abs(shoelace) / 2;
const outward = shoelace > 0 ? 1 : -1; // the right-hand normal points out of an anticlockwise ring
const legs = [];
let perimeter = 0;
for (let i = 0; i < ring.length; i++) {
  const [ida, ea, na] = ring[i];
  const [idb, eb, nb] = ring[(i + 1) % ring.length];
  const dE = eb - ea, dN = nb - na;
  const dist = Math.hypot(dE, dN);
  const brg = ((Math.atan2(dE, dN) * 180) / Math.PI + 360) % 360;
  legs.push([`${ida}-${idb}`, dms(brg), dist.toFixed(3)]);
  perimeter += dist;
  // Label outside the boundary, rotated to read along the leg.
  let rot = (Math.atan2(dN, dE) * 180) / Math.PI;
  if (rot > 90) rot -= 180;
  if (rot < -90) rot += 180;
  const mx = (X(ea) + X(eb)) / 2, my = (Y(na) + Y(nb)) / 2;
  const off = outward * 1200;
  d.text(mx + (dN / dist) * off, my - (dE / dist) * off, `${dms(brg)}  ${dist.toFixed(3)} m`,
    { layer: "V-BRG", height: 500, rotation_deg: rot, justify: "middle_center" });
}

// North arrow and schedules.
d.block("NORTH", (b) => {
  b.polyline([[0, 3000], [-900, -1200], [0, -400]], { layer: "V-TEXT", closed: true });
  b.hatch([[0, 3000], [900, -1200], [0, -400]], { layer: "V-TEXT", pattern: "SOLID" });
  b.polyline([[0, 3000], [900, -1200], [0, -400]], { layer: "V-TEXT", closed: true });
  b.text(0, 3500, "N", { layer: "V-TEXT", height: 1000, justify: "center" });
});
d.insert("NORTH", 66000, 52000, { layer: "V-TEXT" });

const coordRows = [["PT", "EASTING", "NORTHING", "RL"]];
for (const [id, e, n, rl] of ring) coordRows.push([id, e.toFixed(3), n.toFixed(3), rl.toFixed(3)]);
d.table([75000, 60000], coordRows, { layer: "V-TEXT", row_height: 1200, column_widths: [2500, 5000, 5000, 4000], text_height: 500 });
d.table([75000, 49000], [["LEG", "BEARING", "DISTANCE m"], ...legs], { layer: "V-TEXT", row_height: 1200, column_widths: [3500, 6000, 5000], text_height: 500 });
d.mtext(75000, 38000, `SITE AREA ${area.toFixed(2)} m2 (${(area / 10000).toFixed(4)} ha)\nPERIMETER ${perimeter.toFixed(3)} m\nLEVELS IN m ABOVE SITE DATUM, BM1 = 100.500`, { layer: "V-TEXT", height: 600, width: 18000 });
d.text(0, -3500, "SITE SURVEY - BOUNDARY AND SPOT LEVELS  1:500", { layer: "V-TEXT", height: 1200 });

const saved = d.save("survey-grid.dxf");

// Measure the closed boundary back from the file and check it against the coordinate computation.
const doc = cad.open("survey-grid.dxf");
const loop = doc.loops({ layer: "V-BOUNDARY" })[0];
cad.assert(Math.abs(loop.area / 1e6 - area) < 0.01, "boundary area matches shoelace", { loop: loop.area, area });
const rls = POINTS.map((p) => p[3]);
return {
  saved,
  facts: {
    points: doc.entities({ type: "POINT" }).length,
    boundary_area_m2: +(loop.area / 1e6).toFixed(3),
    boundary_perimeter_m: +(loop.perimeter / 1000).toFixed(3),
    computed_area_m2: +area.toFixed(3),
    lowest_rl: Math.min(...rls),
    highest_rl: Math.max(...rls),
  },
};
