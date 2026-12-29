// Plumbing plan of a small house: cold water, hot water and drainage runs with fittings, valves, flow arrows and pipe tags.
// Run: maiyulao-cad eval --file examples/gallery/pipe-layout.js --json
const d = new cad.Drawing({ units: "mm", dimension_height: 150 });

// One layer per system; pipe width on plan exaggerates the nominal size so systems read apart.
const SYSTEMS = {
  CW: { layer: "P-CW", color: 5, dn: 25, width: 40, name: "Cold water" },
  HW: { layer: "P-HW", color: 1, dn: 20, width: 40, name: "Hot water" },
  DR: { layer: "P-DR", color: 34, dn: 100, width: 90, name: "Drainage (fall 1:50)" },
};
d.layer("A-WALL", { color: 8 })
  .layer("A-FIXT", { color: 9 })
  .layer("P-FITT", { color: 2 })
  .layer("P-FLOW", { color: 3 })
  .layer("P-TAG", { color: 7 })
  .layer("P-DIM", { color: 32 });
for (const s of Object.values(SYSTEMS)) d.layer(s.layer, { color: s.color });

// Fitting symbols, all drawn along +X so an insert rotation aligns them with the pipe.
d.block("ELBOW", (b) => {
  b.circle(0, 0, 70, { layer: "P-FITT" });
  b.line(-50, -50, 50, 50, { layer: "P-FITT" });
});
d.block("TEE", (b) => {
  b.line(0, -110, 0, 110, { layer: "P-FITT" });
  b.circle(0, 0, 45, { layer: "P-FITT" });
});
d.block("VALVE", (b) => {
  b.polyline([[-120, -80], [120, 80], [120, -80], [-120, 80]], { layer: "P-FITT", closed: true });
  b.line(0, 0, 0, 160, { layer: "P-FITT" });
  b.line(-60, 160, 60, 160, { layer: "P-FITT" });
});
d.block("FLOW", (b) => {
  b.hatch([[90, 0], [-90, 60], [-90, -60]], { pattern: "SOLID", layer: "P-FLOW" });
});

// Building shell and fixtures for context.
d.rect(0, 0, 12000, 8000, { layer: "A-WALL" });
d.rect(200, 200, 11600, 7600, { layer: "A-WALL" });
for (const [x0, y0, x1, y1] of [[2400, 200, 2600, 5000], [5000, 4600, 5200, 7800], [8200, 4000, 8400, 7800]]) {
  d.rect(x0, y0, x1 - x0, y1 - y0, { layer: "A-WALL" });
}
const FIXTURES = [
  ["SINK", 3300, 4300], ["BASIN", 6000, 5600], ["WC", 6700, 5600], ["WM", 10300, 5200], ["HEATER", 11200, 1400],
];
for (const [label, x, y] of FIXTURES) {
  d.centeredRect(x, y, 600, 450, { layer: "A-FIXT" });
  d.text(x, y - 60, label, { layer: "A-FIXT", height: 120, justify: "center" });
}

// Pipe runs drawn in flow direction. Branch starts or ends on another run become tees. `tag` offsets the pipe tag.
const RUNS = [
  { sys: "CW", pts: [[-1000, 1000], [600, 1000], [600, 7000], [10500, 7000], [10500, 5500]], tag: [-3000, 400] },
  { sys: "CW", pts: [[600, 3000], [3500, 3000], [3500, 4000]], tag: [-1200, 500] },
  { sys: "CW", pts: [[6000, 7000], [6000, 5900]], tag: [-2600, -650] },
  { sys: "CW", pts: [[6700, 7000], [6700, 5900]], tag: [-3300, -1000] },
  { sys: "HW", pts: [[11200, 1700], [11200, 6600], [3100, 6600], [3100, 4000]], tag: [-3650, 130] },
  { sys: "HW", pts: [[5700, 6600], [5700, 5900]], tag: [-2300, -100] },
  { sys: "HW", pts: [[10100, 6600], [10100, 5500]], tag: [-1550, -50] },
  { sys: "DR", pts: [[3300, 4000], [3300, 500], [13000, 500]] },
  { sys: "DR", pts: [[6400, 5300], [6400, 500]] },
  { sys: "DR", pts: [[10300, 4900], [10300, 500]] },
];
const VALVES = [[-400, 1000], [600, 2200], [11200, 2200], [9000, 7000]];

const seg = (a, b) => Math.hypot(b[0] - a[0], b[1] - a[1]);
const ang = (a, b) => (Math.atan2(b[1] - a[1], b[0] - a[0]) * 180) / Math.PI;
const runLength = (pts) => pts.slice(1).reduce((s, p, i) => s + seg(pts[i], p), 0);
function onSegment(p, a, b) {
  const cross = (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
  const dot = (p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1]);
  return Math.abs(cross) < 1e-6 && dot > 0 && dot < seg(a, b) ** 2;
}
// Returns the host segment angle when point p lies inside a segment of another run of the same system.
function hostAngle(p, run) {
  for (const other of RUNS) {
    if (other === run || other.sys !== run.sys) continue;
    for (let i = 1; i < other.pts.length; i++) {
      if (onSegment(p, other.pts[i - 1], other.pts[i])) return ang(other.pts[i - 1], other.pts[i]);
    }
  }
  return null;
}

const lengths = { CW: 0, HW: 0, DR: 0 };
const counts = { ELBOW: 0, TEE: 0, VALVE: 0 };
function fit(block, p, rot) {
  d.insert(block, p[0], p[1], { layer: "P-FITT", rotation_deg: rot });
  counts[block]++;
}

for (const run of RUNS) {
  const s = SYSTEMS[run.sys];
  const pts = run.pts;
  d.polyline(pts, { layer: s.layer, width: s.width });
  lengths[run.sys] += runLength(pts);
  for (let i = 1; i < pts.length - 1; i++) fit("ELBOW", pts[i], ang(pts[i - 1], pts[i]));
  for (const end of [pts[0], pts[pts.length - 1]]) {
    const host = hostAngle(end, run);
    if (host !== null) fit("TEE", end, host);
  }
  // Flow arrow at the middle of the longest segment; the tag is offset per run so tags stay clear.
  let best = 1;
  for (let i = 2; i < pts.length; i++) if (seg(pts[i - 1], pts[i]) > seg(pts[best - 1], pts[best])) best = i;
  const a = pts[best - 1], b = pts[best];
  const mid = [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2];
  d.insert("FLOW", mid[0], mid[1], { layer: "P-FLOW", rotation_deg: ang(a, b) });
  const off = run.tag || [450, 450];
  d.multileader([mid], [mid[0] + off[0], mid[1] + off[1]],
    `${run.sys} DN${s.dn} L=${(runLength(pts) / 1000).toFixed(2)} m`, { layer: "P-TAG", height: 120, arrow_size: 80 });
}
for (const v of VALVES) {
  const run = RUNS.find((r) => r.pts.some((p, i) => i > 0 && onSegment(v, r.pts[i - 1], p)));
  const i = run.pts.findIndex((p, k) => k > 0 && onSegment(v, run.pts[k - 1], p));
  fit("VALVE", v, ang(run.pts[i - 1], run.pts[i]));
}

// Key dimensions and legend.
d.linearDim([0, 8000], [12000, 8000], { layer: "P-DIM", axis: "x", offset: 600 });
d.linearDim([0, 0], [0, 8000], { layer: "P-DIM", axis: "y", offset: -1600 });
const legend = [["SYSTEM", "LAYER", "SIZE", "LENGTH (m)"]];
for (const [k, s] of Object.entries(SYSTEMS)) {
  legend.push([`${k} ${s.name}`, s.layer, `DN${s.dn}`, (lengths[k] / 1000).toFixed(2)]);
}
legend.push(["Fittings", "P-FITT", `${counts.ELBOW} elbows ${counts.TEE} tees`, `${counts.VALVE} valves`]);
d.table([13500, 8000], legend, { layer: "P-TAG", row_height: 400, column_widths: [2800, 1200, 2200, 1500], text_height: 140 });
d.text(0, -1200, "PLUMBING LAYOUT - GROUND FLOOR  1:50", { layer: "P-TAG", height: 250 });

const saved = d.save("pipe-layout.dxf");

// Measure pipe lengths back from the saved file per system layer.
const doc = cad.open("pipe-layout.dxf");
const measured = {};
for (const [k, s] of Object.entries(SYSTEMS)) {
  measured[k] = doc.entities({ layer: s.layer }).reduce((sum, e) => sum + e.length, 0);
}
cad.assert(Object.keys(lengths).every((k) => Math.abs(measured[k] - lengths[k]) < 1), "measured pipe length matches");
return {
  saved,
  facts: {
    cw_length_m: +(measured.CW / 1000).toFixed(3),
    hw_length_m: +(measured.HW / 1000).toFixed(3),
    dr_length_m: +(measured.DR / 1000).toFixed(3),
    runs: RUNS.length,
    elbows: counts.ELBOW,
    tees: counts.TEE,
    valves: counts.VALVE,
  },
};
