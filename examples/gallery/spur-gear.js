// Spur gear front view: involute teeth from module, tooth count and pressure angle, bore with DIN 6885 keyway, dimensions.
// Run: maiyulao-cad eval --file examples/gallery/spur-gear.js --json
const m = 3;              // module, mm
const z = 24;             // tooth count
const alphaDeg = 20;      // pressure angle
const bore = 30;          // shaft bore diameter
const key = { b: 8, t2: 3.3 }; // DIN 6885 A 8x7 hub keyway: width, depth in hub
const hubD = 56;          // hub / web relief circle

const alpha = (alphaDeg * Math.PI) / 180;
const rp = (m * z) / 2;               // pitch radius
const rb = rp * Math.cos(alpha);      // base radius
const ra = rp + m;                    // tip (addendum) radius
const rf = rp - 1.25 * m;             // root (dedendum) radius
const pitch = Math.PI * m;            // circular pitch
const inv = (a) => Math.tan(a) - a;   // involute function
const halfPitchAngle = Math.PI / (2 * z); // half tooth thickness angle on pitch circle
const round3 = (v) => Math.round(v * 1000) / 1000;

const d = new cad.Drawing({ units: "mm" });
d.linetype("CENTER", [12, -3, 2, -3], { description: "Center ____ _ ____" });
d.layer("GEAR", { color: 7, lineweight: 50 })
  .layer("PITCH", { color: 1, linetype: "CENTER" })
  .layer("ROOT", { color: 5 })
  .layer("TIP", { color: 3 })
  .layer("BASE", { color: 8, linetype: "CENTER" })
  .layer("CL", { color: 1, linetype: "CENTER" })
  .layer("DIM", { color: 2 })
  .layer("NOTE", { color: 3 });
d.dimStyle("GEAR", { text_height: 3, arrow_size: 2.5, extension_offset: 1, text_gap: 1, decimals: 2 });

const polar = (r, a) => [r * Math.cos(a), r * Math.sin(a)];

// Half-thickness angle of the tooth at radius r (measured from tooth centre line).
function halfAngleAt(r) {
  const ar = Math.acos(Math.min(1, rb / r));
  return halfPitchAngle + inv(alpha) - inv(ar);
}

// One tooth flank sampled from the root (or base circle) to the tip; side = +1 / -1.
function flank(centerAngle, side, steps) {
  const pts = [];
  const r0 = Math.max(rb, rf);
  if (rf < rb) pts.push(polar(rf, centerAngle + side * halfAngleAt(rb))); // radial run below base circle
  for (let i = 0; i <= steps; i++) {
    const r = r0 + ((ra - r0) * i) / steps;
    pts.push(polar(r, centerAngle + side * halfAngleAt(r)));
  }
  return pts;
}

// Whole gear outline as one closed polyline: right flank up, tip land, left flank down, root land.
const outline = [];
const step = (2 * Math.PI) / z;
for (let k = 0; k < z; k++) {
  const c = k * step;
  const right = flank(c, -1, 10);
  const left = flank(c, +1, 10).reverse();
  outline.push(...right);
  const tipA0 = c - halfAngleAt(ra), tipA1 = c + halfAngleAt(ra);
  for (let i = 1; i < 4; i++) outline.push(polar(ra, tipA0 + ((tipA1 - tipA0) * i) / 4));
  outline.push(...left);
  const rootA0 = c + halfAngleAt(Math.max(rb, rf)), rootA1 = c + step - halfAngleAt(Math.max(rb, rf));
  for (let i = 1; i < 4; i++) outline.push(polar(rf, rootA0 + ((rootA1 - rootA0) * i) / 4));
}
d.polyline(outline.map(([x, y]) => [round3(x), round3(y)]), { layer: "GEAR", closed: true });

// Reference circles on their own layers
d.circle(0, 0, rp, { layer: "PITCH" });
d.circle(0, 0, rb, { layer: "BASE" });
d.circle(0, 0, ra, { layer: "TIP" });
d.circle(0, 0, hubD / 2, { layer: "GEAR" });

// Bore with keyway (keyway on +Y): straight sides from the bore circle up to the keyway floor.
const rBore = bore / 2;
const kx = key.b / 2;
const ky = Math.sqrt(rBore * rBore - kx * kx);
const kTop = rBore + key.t2;
const a0 = (Math.atan2(ky, kx) * 180) / Math.PI;
const boreArcSweep = 360 - 2 * (90 - a0);
const boreBulge = Math.tan(((boreArcSweep * Math.PI) / 180) / 4);
d.polyline([[kx, ky], [kx, kTop], [-kx, kTop], [-kx, ky]], { layer: "GEAR", closed: true, bulges: [0, 0, 0, boreBulge] });

// Centre lines through the whole gear
const cl = ra + 6;
d.line(-cl, 0, cl, 0, { layer: "CL" });
d.line(0, -cl, 0, cl, { layer: "CL" });

// Dimensions: tip and pitch diameter horizontal, root as diameter, bore and keyway
d.linearDim([-ra, 0], [ra, 0], { layer: "DIM", axis: "x", offset: -(ra + 14), style: "GEAR", text: `Ø${round3(2 * ra)}` });
d.linearDim([-rp, 0], [rp, 0], { layer: "DIM", axis: "x", offset: -(ra + 6), style: "GEAR", text: `Ø${round3(2 * rp)} PCD` });
const rootRef = d.addCircle(0, 0, rf, { layer: "ROOT" });
d.diameterDim(rootRef, { layer: "DIM", style: "GEAR", parameter: 0.375 });
d.linearDim([-rBore, 0], [rBore, 0], { layer: "DIM", axis: "x", offset: -(rBore + 4), style: "GEAR", text: `Ø${bore} H7` });
d.linearDim([-kx, kTop], [kx, kTop], { layer: "DIM", axis: "x", offset: 6, style: "GEAR", text: `${key.b} JS9` });
d.linearDim([0, -rBore], [0, kTop], { layer: "DIM", axis: "y", offset: rBore + 10, style: "GEAR", text: `${round3(rBore + kTop)}` });

// Gear data table (standard practice beside the view)
const rows = [
  ["GEAR DATA", ""],
  ["Module m", `${m}`],
  ["Number of teeth z", `${z}`],
  ["Pressure angle", `${alphaDeg}°`],
  ["Pitch diameter", `${round3(2 * rp)}`],
  ["Tip diameter", `${round3(2 * ra)}`],
  ["Root diameter", `${round3(2 * rf)}`],
  ["Base diameter", `${round3(2 * rb)}`],
  ["Circular pitch", `${round3(pitch)}`],
];
d.table([ra + 30, ra], rows, { layer: "NOTE", row_height: 7, column_widths: [42, 24], text_height: 2.5 });
d.text(-ra, -(ra + 30), `SPUR GEAR m${m} z${z} - INVOLUTE ${alphaDeg}° - ALL DIMENSIONS IN mm`, { layer: "NOTE", height: 3.5 });

const saved = d.save("spur-gear.dxf");

// Measure the drawn outline back: the tooth profile loop must reach the tip circle.
const doc = cad.open("spur-gear.dxf");
const gearPoly = doc.entities({ type: "LWPOLYLINE", layer: "GEAR" }).reduce((a, e) => (e.area > a.area ? e : a));
const measuredTip = round3(gearPoly.bbox[2] - gearPoly.bbox[0]);
cad.assert(Math.abs(measuredTip - 2 * ra) < 0.5, "outline should span the tip diameter", { measuredTip });

return {
  saved,
  facts: {
    module: m,
    teeth: z,
    pressure_angle_deg: alphaDeg,
    pitch_diameter: round3(2 * rp),
    tip_diameter: round3(2 * ra),
    root_diameter: round3(2 * rf),
    base_diameter: round3(2 * rb),
    outline_area_mm2: Math.round(gearPoly.area),
  },
};
