// Stepped drive shaft: side view with end chamfers, keyway slot and centre line, section A-A with hatch, diameter and length dimensions, title note.
// Run: maiyulao-cad eval --file examples/gallery/stepped-shaft.js --json
// Shaft steps from left to right: [length, diameter] in mm
const steps = [
  [22, 25], // bearing seat
  [38, 30], // seal
  [64, 40], // gear seat with keyway
  [12, 50], // collar
  [48, 35], // bearing seat
  [36, 28], // pulley seat
];
const chamfer = 1.5;                         // 45° chamfer at both ends
const key = { b: 12, t1: 5, len: 45 };       // DIN 6885 A 12x8 shaft keyway on the Ø40 step
const keyStep = 2;
const round2 = (v) => Math.round(v * 100) / 100;

const d = new cad.Drawing({ units: "mm" });
d.linetype("CENTER", [12, -3, 2, -3], { description: "Center ____ _ ____" });
d.linetype("HIDDEN", [4, -2]);
d.layer("SHAFT", { color: 7, lineweight: 50 })
  .layer("CL", { color: 1, linetype: "CENTER" })
  .layer("HIDDEN", { color: 8, linetype: "HIDDEN" })
  .layer("HATCH", { color: 8 })
  .layer("CUT", { color: 1, lineweight: 50 })
  .layer("DIM", { color: 2 })
  .layer("NOTE", { color: 3 });
d.dimStyle("SHAFT", { text_height: 3, arrow_size: 2.5, extension_offset: 1, text_gap: 1, decimals: 1 });

// Station x of every shoulder
const xs = [0];
for (const [len] of steps) xs.push(xs[xs.length - 1] + len);
const L = xs[xs.length - 1];

// Upper half profile (left to right), chamfers at the two ends
const upper = [];
steps.forEach(([len, dia], i) => {
  const r = dia / 2, x0 = xs[i], x1 = xs[i + 1];
  if (i === 0) upper.push([x0, r - chamfer], [x0 + chamfer, r]);
  else upper.push([x0, r]);
  if (i === steps.length - 1) upper.push([x1 - chamfer, r], [x1, r - chamfer]);
  else upper.push([x1, r]);
});
const lower = upper.map(([x, y]) => [x, -y]).reverse();
d.polyline([...upper, ...lower], { layer: "SHAFT", closed: true });

// Shoulder and chamfer edges seen across the smaller diameter
for (let i = 1; i < steps.length; i++) {
  const r = Math.min(steps[i - 1][1], steps[i][1]) / 2;
  d.line(xs[i], -r, xs[i], r, { layer: "SHAFT" });
}
for (const [x, dia] of [[chamfer, steps[0][1]], [L - chamfer, steps[steps.length - 1][1]]]) {
  d.line(x, -(dia / 2), x, dia / 2, { layer: "SHAFT" });
}
d.line(-8, 0, L + 8, 0, { layer: "CL" });

// Keyway slot seen from the side: rounded slot centred on the gear seat, floor as hidden line on the top edge
const kx0 = xs[keyStep] + (steps[keyStep][0] - key.len) / 2;
const kx1 = kx0 + key.len;
const kr = key.b / 2;
d.polyline([[kx0 + kr, -kr], [kx1 - kr, -kr], [kx1 - kr, kr], [kx0 + kr, kr]], { layer: "SHAFT", closed: true, bulges: [0, 1, 0, 1] });
const rKey = steps[keyStep][1] / 2;
d.line(kx0, rKey - key.t1, kx1, rKey - key.t1, { layer: "HIDDEN" });

// Section cutting plane A-A through the keyway
const cx = (kx0 + kx1) / 2;
const sTop = rKey + 10;
for (const s of [1, -1]) {
  d.line(cx, s * sTop, cx, s * (sTop - 6), { layer: "CUT" });
  d.leader([[cx - 7, s * sTop], [cx, s * sTop]], { layer: "CUT", arrow: true });
  d.text(cx - 12, s * sTop - 1.5, "A", { layer: "NOTE", height: 3.5 });
}

// Section A-A: Ø40 disc with the keyway notch, hatched
const sx = L + 55;
const ky = Math.sqrt(rKey * rKey - kr * kr);
const sweep = 360 - 2 * ((Math.atan2(kr, ky) * 180) / Math.PI);
const bulge = Math.tan(((sweep * Math.PI) / 180) / 4);
const notch = [[sx + kr, ky], [sx + kr, rKey - key.t1], [sx - kr, rKey - key.t1], [sx - kr, ky]];
d.polyline(notch, { layer: "SHAFT", closed: true, bulges: [0, 0, 0, bulge] });
d.hatch({ points: notch, bulges: [0, 0, 0, bulge] }, { layer: "HATCH", pattern: "ANSI31", scale: 0.8 });
d.line(sx - rKey - 5, 0, sx + rKey + 5, 0, { layer: "CL" });
d.line(sx, -rKey - 5, sx, rKey + 5, { layer: "CL" });
d.text(sx - 10, -rKey - 14, "SECTION A-A", { layer: "NOTE", height: 3.5 });
d.linearDim([sx - kr, rKey], [sx + kr, rKey], { layer: "DIM", axis: "x", offset: 8, style: "SHAFT", text: `${key.b} P9` });
d.linearDim([sx + rKey, -rKey], [sx + rKey, rKey - key.t1], { layer: "DIM", axis: "y", offset: 10, style: "SHAFT", text: `${round2(2 * rKey - key.t1)}` });

// Diameter dimensions inside each step: mid-step, or mid-way between keyway end and shoulder on the keyed step
steps.forEach(([len, dia], i) => {
  const xDim = i === keyStep ? (kx1 + xs[i + 1]) / 2 : xs[i] + len / 2;
  const x = xs[i] + 1;
  d.linearDim([x, -dia / 2], [x, dia / 2], { layer: "DIM", axis: "y", offset: xDim - x, style: "SHAFT", text: `Ø${dia}${i === 0 || i === 4 ? " k6" : ""}` });
});

// Chain of step lengths below and the overall length
const yLow = -(Math.max(...steps.map((s) => s[1])) / 2);
steps.forEach((_, i) => {
  d.linearDim([xs[i], yLow], [xs[i + 1], yLow], { layer: "DIM", axis: "x", offset: -10, style: "SHAFT" });
});
d.linearDim([0, yLow], [L, yLow], { layer: "DIM", axis: "x", offset: -20, style: "SHAFT" });
d.linearDim([kx0, rKey], [kx1, rKey], { layer: "DIM", axis: "x", offset: 16, style: "SHAFT" });
d.linearDim([xs[keyStep], rKey], [kx0, rKey], { layer: "DIM", axis: "x", offset: 16, style: "SHAFT" });
d.text(L - 10, steps[steps.length - 1][1] / 2 + 6, `${chamfer}x45°`, { layer: "NOTE", height: 2.5 });

// Title note
d.mtext(0, yLow - 32,
  `STEPPED DRIVE SHAFT - TOTAL LENGTH ${L} mm\nMATERIAL: C45E (1.1191), QT\nUNTOLERANCED DIMENSIONS ISO 2768-m\nBREAK ALL SHARP EDGES 0.3`,
  { layer: "NOTE", height: 3, width: 140, attach: "top_left" });

const saved = d.save("stepped-shaft.dxf");

// Read the length back from the drawn outline and count the shoulders.
const doc = cad.open("stepped-shaft.dxf");
const outline = doc.entities({ type: "LWPOLYLINE", layer: "SHAFT" }).reduce((a, e) => (e.area > a.area ? e : a));
const measuredL = round2(outline.bbox[2] - outline.bbox[0]);
cad.assert(measuredL === L, "outline length equals the sum of the steps", { measuredL, L });
const hatchArea = doc.entities({ type: "HATCH", layer: "HATCH" })[0].area;

return {
  saved,
  facts: {
    total_length: measuredL,
    step_count: steps.length,
    shoulder_count: steps.length - 1,
    max_diameter: Math.max(...steps.map((s) => s[1])),
    section_area_mm2: round2(hatchArea),
    volume_cm3: round2(steps.reduce((v, [len, dia]) => v + (Math.PI * dia * dia * len) / 4, 0) / 1000),
  },
};
