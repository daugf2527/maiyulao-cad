// Parametric flange + ConstructionIR + native curve raw() example for `maiyulao-cad eval` / MCP `cad_eval`.
// Run: maiyulao-cad eval --file examples/flange-sketch-ir.js --json
const d = new cad.Drawing({ units: "mm" });

d.layer("OUTER", { color: 7 })
  .layer("HOLES", { color: 4 })
  .layer("HATCH", { color: 8 })
  .layer("NOTES", { color: 3 });

// Bolt flange using polarArray
const outerR = 100;
const boltCircleR = 80;
const boltCount = 8;
d.circle(0, 0, outerR, { layer: "OUTER" });
d.circle(0, 0, 35, { layer: "OUTER" });
d.polarArray(boltCount, boltCircleR, (i, x, y) => {
  d.circle(x, y, 9, { layer: "HOLES" });
});

// Entities supported by the Rust writer but not yet wrapped as Drawing methods go via .raw()
d.raw({
  type: "spline",
  layer: "NOTES",
  degree: 3,
  control_points: [[-120, -130], [-60, -155], [60, -110], [120, -130]],
});

const saved = d.save("flange-js.dxf");

// Parametric ConstructionIR example (incremental parameter patch with assertion rollback)
const ir = new cad.ConstructionIR({ units: "mm" });
ir.params({ r_outer: 100, r_bore: 35, bolt_r: 80, bolt_n: 8 });
ir.primitive("outer", { type: "circle", center: [0, 0], radius: "$r_outer" }, { layer: "OUTER" });
ir.primitive("bore", { type: "circle", center: [0, 0], radius: "$r_bore" }, { layer: "OUTER" });
ir.primitive("seed_hole", { type: "circle", center: ["$bolt_r", 0], radius: 9 }, { layer: "HOLES" });
// The seed is already the first hole at (bolt_r, 0). Rotate it about the
// origin for the other positions. A nonzero pattern radius adds a translation.
ir.polarPattern("bolts", {
  source_node: "seed_hole",
  count: "$bolt_n - 1",
  radius: 0,
  rotate: true,
  startDeg: "360 / $bolt_n",
  stepDeg: "360 / $bolt_n",
}, { layer: "HOLES" });
ir.assert("bore_positive", { check: "param_range", param: "r_bore", min: 10, max: 60 });
ir.evaluate();
const patch = ir.patchParams({ bolt_n: 12 });
const irSaved = ir.compileTo("flange-ir.dxf");

return { saved, patch, irSaved };
