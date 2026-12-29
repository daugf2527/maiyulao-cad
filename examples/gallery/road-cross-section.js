// Typical cross-section of a two-lane urban road: cambered carriageway, kerbs, footpaths, hatched pavement layers, level marks and dimensions.
// Run: maiyulao-cad eval --file examples/gallery/road-cross-section.js --json
const d = new cad.Drawing({ units: "mm", dimension_height: 120 });

d.linetype("CENTER", [1200, -300, 300, -300], { description: "Centre ____ _ ____" });
d.layer("C-CL", { color: 1, linetype: "CENTER" })
  .layer("C-PAVE", { color: 7 })
  .layer("C-HATCH", { color: 8 })
  .layer("C-KERB", { color: 4 })
  .layer("C-EARTH", { color: 34 })
  .layer("C-LEVEL", { color: 3 })
  .layer("C-DIM", { color: 32 })
  .layer("C-TEXT", { color: 7 });

// Design inputs (mm, %). Finished level at the centreline is RL 100.000.
const LANE = 3500, LANES_EACH_SIDE = 1, CROSSFALL = 2.5;
const KERB_W = 150, KERB_UP = 150, FOOT_W = 2000, FOOT_FALL = 2.0, OVERSITE = 300;
const RL0 = 100.0;
const ROAD_LAYERS = [
  { name: "Asphalt wearing course AC14", t: 40, pattern: "AR-SAND", scale: 2 },
  { name: "Asphalt binder course AC20", t: 60, pattern: "DOTS", scale: 8 },
  { name: "Crushed stone base", t: 200, pattern: "GRAVEL", scale: 6 },
  { name: "Granular sub-base", t: 250, pattern: "ANSI31", scale: 40 },
];
const FOOT_LAYERS = [
  { name: "Concrete paving blocks", t: 60, pattern: "AR-HBONE", scale: 1 },
  { name: "Sand bedding", t: 30, pattern: "AR-SAND", scale: 2 },
];

// Derived geometry.
const halfC = LANE * LANES_EACH_SIDE;
const edgeY = -halfC * CROSSFALL / 100;
const kerbTop = edgeY + KERB_UP;
const footBackY = kerbTop + FOOT_W * FOOT_FALL / 100;
const xKerb = halfC + KERB_W, xBack = xKerb + FOOT_W, xBox = xKerb + OVERSITE;
const surfDepth = ROAD_LAYERS[0].t + ROAD_LAYERS[1].t;
const pavementT = ROAD_LAYERS.reduce((s, l) => s + l.t, 0);
const totalWidth = 2 * xBack;

const rl = (y) => (RL0 + y / 1000).toFixed(3);
const shift = (pts, dy) => pts.map(([x, y]) => [x, y + dy]);
const mirror = (pts) => pts.map(([x, y]) => [-x, y]);
// Closed band between a profile shifted down by `a` and by `b`.
const band = (profile, a, b) => [...shift(profile, -a), ...shift(profile, -b).reverse()];

// Carriageway profile (crown at CL). Base and sub-base run on under the kerbs at the edge level.
const carriage = [[-halfC, edgeY], [0, 0], [halfC, edgeY]];
const boxed = [[-xBox, edgeY], ...carriage, [xBox, edgeY]];
const areaByLayer = {};
let depth = 0;
ROAD_LAYERS.forEach((l, i) => {
  const poly = band(i < 2 ? carriage : boxed, depth, depth + l.t);
  d.polyline(poly, { layer: "C-PAVE", closed: true });
  d.hatch(poly, { layer: "C-HATCH", pattern: l.pattern, scale: l.scale });
  l.top = depth;
  depth += l.t;
});

// Kerbs, footpaths and footpath sub-base on both sides.
for (const side of [1, -1]) {
  const m = (pts) => (side > 0 ? pts : mirror(pts));
  const kerb = m([[halfC, edgeY - surfDepth], [xKerb, edgeY - surfDepth], [xKerb, kerbTop - 20], [xKerb - 20, kerbTop], [halfC, kerbTop]]);
  d.polyline(kerb, { layer: "C-KERB", closed: true });
  d.hatch(kerb, { layer: "C-HATCH", pattern: "AR-CONC", scale: 0.5 });
  const foot = m([[xKerb, kerbTop], [xBack, footBackY]]);
  let fd = 0;
  for (const l of FOOT_LAYERS) {
    const poly = band(foot, fd, fd + l.t);
    d.polyline(poly, { layer: "C-PAVE", closed: true });
    d.hatch(poly, { layer: "C-HATCH", pattern: l.pattern, scale: l.scale });
    fd += l.t;
  }
  const sub = [...shift(foot, -fd), ...m([[xBack, edgeY - surfDepth], [xKerb, edgeY - surfDepth]])];
  d.polyline(sub, { layer: "C-PAVE", closed: true });
  d.hatch(sub, { layer: "C-HATCH", pattern: "GRAVEL", scale: 6 });
}

// Subgrade below the formation, with a 500 mm verge beyond each footpath.
const formY = edgeY - pavementT, formCL = -pavementT, groundBot = formY - 600;
const earthRight = [[0, formCL], [halfC, formY], [xBox, formY], [xBox, edgeY - surfDepth], [xBack, edgeY - surfDepth], [xBack, footBackY], [xBack + 500, footBackY], [xBack + 500, groundBot]];
const earth = [...mirror(earthRight).reverse(), ...earthRight.slice(1)];
d.hatch(earth, { layer: "C-EARTH", pattern: "EARTH", scale: 10 });
d.polyline(earth.slice(1, -1), { layer: "C-EARTH" });

// Centreline and level marks.
d.line(0, 900, 0, groundBot - 200, { layer: "C-CL", linetype_scale: 1 });
d.text(0, 950, "CL", { layer: "C-TEXT", height: 150, justify: "center" });
d.block("LEVEL", (b) => {
  b.polyline([[0, 0], [-60, 100], [60, 100]], { layer: "C-LEVEL", closed: true });
  b.line(-60, 100, 300, 100, { layer: "C-LEVEL" });
  b.attdef("RL", 0, 130, { layer: "C-LEVEL", height: 90, default: "0.000" });
});
// Symmetric section: the edge level is shown on the left, the top of kerb on the right.
const levels = [[0, 0, ""], [-halfC, edgeY, ""], [halfC + KERB_W / 2, kerbTop, "TK "],
  [-xBack, footBackY, ""], [xBack, footBackY, ""], [1500, -1500 * CROSSFALL / 100 - pavementT, "FL "]];
for (const [x, y, prefix] of levels) d.insert("LEVEL", x, y, { layer: "C-LEVEL", attrs: { RL: prefix + rl(y) } });

// Slope arrows pointing downhill.
function slope(x0, y0, x1, y1, label) {
  const deg = (Math.atan2(y1 - y0, x1 - x0) * 180) / Math.PI;
  const up = 250;
  d.leader([[x1, y1 + up], [x0, y0 + up]], { layer: "C-TEXT", arrow: true });
  const rot = Math.abs(deg) > 90 ? deg - 180 : deg;
  d.text((x0 + x1) / 2, (y0 + y1) / 2 + up + 40, label, { layer: "C-TEXT", height: 100, rotation_deg: rot, justify: "center" });
}
slope(600, -15, 2600, -65, `${CROSSFALL}%`);
slope(-600, -15, -2600, -65, `${CROSSFALL}%`);
slope(xBack - 400, footBackY - 8, xKerb + 400, kerbTop + 8, `${FOOT_FALL}%`);
slope(-(xBack - 400), footBackY - 8, -(xKerb + 400), kerbTop + 8, `${FOOT_FALL}%`);

// Width and thickness dimensions.
const stations = [-xBack, -xKerb, -halfC, 0, halfC, xKerb, xBack];
for (let i = 1; i < stations.length; i++) {
  d.linearDim([stations[i - 1], 0], [stations[i], 0], { layer: "C-DIM", axis: "x", dim_line_point: [0, 1300] });
}
d.linearDim([-xBack, 0], [xBack, 0], { layer: "C-DIM", axis: "x", dim_line_point: [0, 1700] });
d.linearDim([0, 0], [0, formCL], { layer: "C-DIM", axis: "y", dim_line_point: [-1100, 0] });

// Layer callouts and schedule.
const sched = [["LAYER", "THICKNESS mm", "PATTERN"]];
ROAD_LAYERS.forEach((l, i) => {
  const x = 2300 + i * 300;
  const y = -x * CROSSFALL / 100 - l.top - l.t / 2;
  d.multileader([[x, y]], [6400, -800 - i * 250], `${l.name} ${l.t}`, { layer: "C-TEXT", height: 90, arrow_size: 60 });
  sched.push([l.name, String(l.t), l.pattern]);
});
for (const l of FOOT_LAYERS) sched.push([`Footpath: ${l.name}`, String(l.t), l.pattern]);
sched.push(["Total carriageway pavement", String(pavementT), ""]);
d.table([-xBack, -2100], sched, { layer: "C-TEXT", row_height: 220, column_widths: [3600, 1500, 1300], text_height: 100 });
d.text(-xBack, 2200, "TYPICAL ROAD CROSS-SECTION  1:50", { layer: "C-TEXT", height: 220 });

const saved = d.save("road-cross-section.dxf");

// Hatch areas per metre of road, measured back from the saved file.
const doc = cad.open("road-cross-section.dxf");
const hatches = doc.entities({ type: "HATCH", layer: "C-HATCH" });
const asphaltArea = hatches.filter((h) => h.bbox[2] <= halfC + 1 && h.bbox[0] >= -halfC - 1 && h.bbox[1] > edgeY - surfDepth - 1)
  .reduce((s, h) => s + h.area, 0);
return {
  saved,
  facts: {
    total_width_mm: totalWidth,
    carriageway_width_mm: 2 * halfC,
    edge_drop_mm: -edgeY,
    wearing_course_mm: ROAD_LAYERS[0].t,
    binder_course_mm: ROAD_LAYERS[1].t,
    base_mm: ROAD_LAYERS[2].t,
    subbase_mm: ROAD_LAYERS[3].t,
    pavement_total_mm: pavementT,
    asphalt_m3_per_m: +(asphaltArea / 1e6).toFixed(4),
    edge_rl: rl(edgeY),
    footpath_back_rl: rl(footBackY),
  },
};
