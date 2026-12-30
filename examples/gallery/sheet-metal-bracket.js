// Sheet-metal L bracket: flat pattern with dashed bend lines and holes, bend allowance from thickness/radius/K-factor, plus a small front and top view.
// Run: maiyulao-cad eval --file examples/gallery/sheet-metal-bracket.js --json
const t = 2;          // sheet thickness, mm (S235 / DC01)
const R = 2;          // inside bend radius
const K = 0.44;       // K-factor (neutral axis position)
const angle = 90;     // bend angle, degrees
const A = 60;         // base leg, outside dimension
const B = 40;         // upright leg, outside dimension
const W = 50;         // bracket width
const round3 = (v) => Math.round(v * 1000) / 1000;

// Bend maths (outside-dimensioned legs)
const theta = (angle * Math.PI) / 180;
const BA = theta * (R + K * t);                     // bend allowance: arc length of the neutral axis
const OSSB = Math.tan(theta / 2) * (R + t);         // outside setback
const BD = 2 * OSSB - BA;                           // bend deduction
const flatUp = B - (R + t), flatBase = A - (R + t); // straight flat lengths
const FL = flatUp + BA + flatBase;                  // flat length

// Holes in folded coordinates: upright holes 15 below its top edge, base holes 40 from the outside corner
const holeY = [12, W - 12];
const holes = [
  ...holeY.map((y) => ({ dia: 5.5, xFlat: 15, y, leg: "up" })),
  ...holeY.map((y) => ({ dia: 6.5, xFlat: FL - (A - 40), y, leg: "base" })),
];

const d = new cad.Drawing({ units: "mm" });
d.linetype("DASHED", [5, -2.5]);
d.linetype("CENTER", [12, -3, 2, -3], { description: "Center ____ _ ____" });
d.layer("FLAT", { color: 7, lineweight: 35 })
  .layer("BEND", { color: 2, linetype: "DASHED" })
  .layer("HOLE", { color: 4 })
  .layer("CL", { color: 1, linetype: "CENTER" })
  .layer("VIEW", { color: 7, lineweight: 50 })
  .layer("DIM", { color: 30 })
  .layer("NOTE", { color: 3 });
d.dimStyle("SM", { text_height: 2.5, arrow_size: 2, extension_offset: 1, text_gap: 0.8, decimals: 2 });

// A hole block per size: circle and centre mark
const holeBlock = (dia) => `HOLE_D${String(dia).replace(".", "_")}`;
for (const dia of [...new Set(holes.map((h) => h.dia))]) {
  d.block(holeBlock(dia), (b) => {
    b.circle(0, 0, dia / 2, { layer: "HOLE" });
    b.line(-(dia / 2 + 2), 0, dia / 2 + 2, 0, { layer: "CL" });
    b.line(0, -(dia / 2 + 2), 0, dia / 2 + 2, { layer: "CL" });
  });
}

// ---- Flat pattern (upright leg on the left, base on the right) ----
d.rect(0, 0, round3(FL), W, { layer: "FLAT" });
const b0 = flatUp, b1 = flatUp + BA;
for (const x of [b0, b1]) d.line(round3(x), 0, round3(x), W, { layer: "BEND" });
const bc = (b0 + b1) / 2;
d.line(round3(bc), -4, round3(bc), W + 4, { layer: "CL" });
d.text(bc + 1.5, W + 2, `UP ${angle}° R${R}`, { layer: "NOTE", height: 2.5 });
for (const h of holes) d.insert(holeBlock(h.dia), round3(h.xFlat), h.y, { layer: "HOLE" });
d.text(0, W + 16, "FLAT PATTERN", { layer: "NOTE", height: 3.5 });

// Flat pattern dimensions
d.linearDim([0, 0], [FL, 0], { layer: "DIM", axis: "x", offset: -16, style: "SM" });
d.linearDim([0, 0], [b0, 0], { layer: "DIM", axis: "x", offset: -8, style: "SM" });
d.linearDim([b0, 0], [b1, 0], { layer: "DIM", axis: "x", offset: -8, style: "SM", text: `BA ${round3(BA)}` });
d.linearDim([b1, 0], [FL, 0], { layer: "DIM", axis: "x", offset: -8, style: "SM" });
d.linearDim([FL, 0], [FL, W], { layer: "DIM", axis: "y", offset: 8, style: "SM" });
d.linearDim([0, W], [15, W], { layer: "DIM", axis: "x", offset: 6, style: "SM" });
d.linearDim([FL - (A - 40), W], [FL, W], { layer: "DIM", axis: "x", offset: 6, style: "SM" });
d.linearDim([0, 0], [0, holeY[0]], { layer: "DIM", axis: "y", offset: -6, style: "SM" });
d.linearDim([0, holeY[0]], [0, holeY[1]], { layer: "DIM", axis: "y", offset: -6, style: "SM" });
d.text(15 + 4, holeY[1] + 4, "2x Ø5.5", { layer: "NOTE", height: 2.5 });
d.text(FL - 20 + 5, holeY[1] + 4, "2x Ø6.5", { layer: "NOTE", height: 2.5 });

// ---- Front view (profile of the folded part), right of the flat pattern ----
const fx = FL + 40, fy = 0;
const k = Math.tan(theta / 4);
const P = (x, y) => [round3(fx + x), round3(fy + y)];
d.polyline([P(0, B), P(0, R + t), P(R + t, 0), P(A, 0), P(A, t), P(R + t, t), P(t, R + t), P(t, B)],
  { layer: "VIEW", closed: true, bulges: [0, k, 0, 0, 0, -k, 0, 0] });
d.linearDim(P(0, 0), P(A, 0), { layer: "DIM", axis: "x", offset: -8, style: "SM" });
d.linearDim(P(0, 0), P(0, B), { layer: "DIM", axis: "y", offset: -8, style: "SM" });
d.linearDim(P(A, 0), P(A, t), { layer: "DIM", axis: "y", offset: 6, style: "SM", text: `t=${t}` });
d.radialDim(P(R + t, R + t), P(R + t - R * Math.SQRT1_2, R + t - R * Math.SQRT1_2), { layer: "DIM", style: "SM", text: `R${R}` });
d.text(fx, fy + B + 5, "FRONT VIEW", { layer: "NOTE", height: 3.5 });

// ---- Top view (projected below the front view): base with holes, upright leg edge ----
const ty = -(W + 20);
d.rect(fx, ty, A, W, { layer: "VIEW" });
d.line(fx + t, ty, fx + t, ty + W, { layer: "VIEW" });          // inside face of the upright
d.line(fx + R + t, ty, fx + R + t, ty + W, { layer: "VIEW" });  // bend tangent line
for (const h of holes.filter((hh) => hh.leg === "base")) d.insert(holeBlock(h.dia), fx + 40, ty + h.y, { layer: "HOLE" });
d.linearDim([fx, ty], [fx + 40, ty], { layer: "DIM", axis: "x", offset: -8, style: "SM" });
d.linearDim([fx + A, ty], [fx + A, ty + W], { layer: "DIM", axis: "y", offset: 8, style: "SM" });
d.text(fx, ty - 22, "TOP VIEW", { layer: "NOTE", height: 3.5 });

// ---- Bend data table and notes ----
d.table([0, -30], [
  ["BEND DATA", ""],
  ["Thickness t", `${t}`],
  ["Inside radius R", `${R}`],
  ["K-factor", `${K}`],
  ["Bend angle", `${angle}°`],
  ["Bend allowance BA", `${round3(BA)}`],
  ["Bend deduction BD", `${round3(BD)}`],
  ["Flat length", `${round3(FL)}`],
], { layer: "NOTE", row_height: 6, column_widths: [36, 20], text_height: 2.2 });
d.mtext(64, -30, "MATERIAL: DC01 t=2\nBEND LINES SHOWN DASHED\nBA = θ·(R + K·t)\nDEBURR AFTER LASER CUT",
  { layer: "NOTE", height: 2.5, width: 60, attach: "top_left" });

const saved = d.save("sheet-metal-bracket.dxf");

// Read the flat length back from the saved flat outline.
const doc = cad.open("sheet-metal-bracket.dxf");
const flat = doc.entities({ type: "LWPOLYLINE", layer: "FLAT" })[0];
const measured = round3(flat.bbox[2] - flat.bbox[0]);
cad.assert(Math.abs(measured - FL) < 0.01, "flat outline equals the computed flat length", { measured, FL });
cad.assert(Math.abs(FL - (A + B - BD)) < 1e-9, "flat length = A + B - BD");

return {
  saved,
  facts: {
    thickness: t,
    inside_radius: R,
    k_factor: K,
    bend_allowance: round3(BA),
    bend_deduction: round3(BD),
    flat_length: measured,
    flat_area_mm2: round3(flat.area - holes.reduce((s, h) => s + Math.PI * (h.dia / 2) ** 2, 0)),
    flat_hole_count: doc.inserts({ layer: "HOLE" }).filter((i) => i.x < FL).length,
  },
};
