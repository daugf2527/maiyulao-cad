// Draws a column-grid plan with an A3 layout and 1:100 viewport, then adds the ISO 5457 border, zone marks, attributed title block and revision table on the sheet.
// Run: maiyulao-cad eval --file examples/gallery/a3-title-sheet.js --json
const MODEL = "a3-title-sheet-model.dxf", OUT = "a3-title-sheet.dxf";
const SHEET = "A3", PW = 420, PH = 297;           // ISO A3 landscape (mm)
const ML = 20, MO = 10;                           // binding margin left, other margins
const ZW = 50;                                    // nominal zone size
const BAYS_X = [6000, 6000, 6000], BAYS_Y = [5000, 5000], SCALE = 100;
const TB_W = 180, TB_H = 56;                      // title block size on paper

// ---------- 1. model + sheet definition ----------
const d = new cad.Drawing({ units: "mm", dimension_height: 250 });
d.layer("GRID", { color: 1, linetype: "CENTER" })
  .layer("COLUMN", { color: 7, lineweight: 50 })
  .layer("DIM", { color: 32 })
  .layer("SHEET-BORDER", { color: 7, lineweight: 70 })
  .layer("SHEET-ZONE", { color: 8, lineweight: 25 })
  .layer("SHEET-TITLE", { color: 7, lineweight: 35 })
  .layer("SHEET-TEXT", { color: 2 });
d.linetype("CENTER", [1200, -300, 200, -300], { description: "Center, model scale 1:100" });
d.dimStyle("Plan", { text_height: 250, arrow_size: 150, decimals: 0 });

d.block("COL400", (b) => {
  b.rect(-200, -200, 400, 400, { layer: "COLUMN" });
  b.hatch([[-200, -200], [200, -200], [200, 200], [-200, 200]], { layer: "COLUMN", pattern: "SOLID" });
});
// Title block in paper mm: fields as attributes so the sheet set can be re-stamped.
const FIELDS = [
  // tag, label, x, y, width of cell, default
  ["PROJECT", "PROJECT", 0, 40, 180, "PROJECT NAME"],
  ["TITLE", "DRAWING TITLE", 0, 24, 180, "TITLE"],
  ["DWG_NO", "DRAWING NO.", 0, 8, 70, "A-000"],
  ["SCALE", "SCALE", 70, 8, 35, "1:1"],
  ["DATE", "DATE", 105, 8, 45, "YYYY-MM-DD"],
  ["REV", "REV", 150, 8, 30, "-"],
  ["DRAWN", "DRAWN", 0, 0, 90, "-"],
  ["CHECKED", "CHECKED", 90, 0, 90, "-"],
];
d.block("TITLE_A3", (b) => {
  b.rect(0, 0, TB_W, TB_H, { layer: "SHEET-TITLE" });
  for (const y of [8, 24, 40]) b.line(0, y, TB_W, y, { layer: "SHEET-TITLE" });
  for (const [, , x, y, w] of FIELDS) {
    if (x > 0) b.line(x, y, x, y + (y === 0 ? 8 : 16), { layer: "SHEET-TITLE" });
  }
  for (const [tag, label, x, y, , def] of FIELDS) {
    const big = y > 0;
    b.text(x + 1.5, y + (big ? 12.5 : 5.5), label, { layer: "SHEET-TEXT", height: 1.8 });
    b.attdef(tag, x + 2, y + (big ? 3 : 1.2), { layer: "SHEET-TEXT", height: big ? (y >= 24 ? 5 : 3.5) : 2.5, default: def, prompt: label });
  }
});

d.block("GRID_TAG", (b) => {
  b.circle(0, 0, 400, { layer: "GRID" });
  b.attdef("GRID", -130, -170, { layer: "DIM", height: 350, default: "1", prompt: "Grid name" });
});
// Column grid: grid lines with overhang, a column at every intersection, chain dimensions.
const grid = d.axisGrid({ xSpans: BAYS_X, ySpans: BAYS_Y, origin: [0, 0], overhang: 1500 });
grid.drawAxes(d, { layer: "GRID" });
for (const [x, y] of grid.intersections) d.insert("COL400", x, y, { layer: "COLUMN" });
grid.xs.slice(1).forEach((x, i) => d.linearDim([grid.xs[i], 0], [x, 0], { layer: "DIM", axis: "x", offset: -2200, style: "Plan" }));
grid.ys.slice(1).forEach((y, i) => d.linearDim([0, grid.ys[i]], [0, y], { layer: "DIM", axis: "y", offset: -2200, style: "Plan" }));
// Grid bubbles beyond the overhang: numbers along X (top), letters along Y (right).
grid.xs.forEach((x, i) => d.insert("GRID_TAG", x, grid.ys[grid.ys.length - 1] + 1900, { layer: "GRID", attrs: { GRID: String(i + 1) } }));
grid.ys.forEach((y, i) => d.insert("GRID_TAG", grid.xs[grid.xs.length - 1] + 1900, y, { layer: "GRID", attrs: { GRID: String.fromCharCode(65 + i) } }));
const spanX = BAYS_X.reduce((a, b) => a + b), spanY = BAYS_Y.reduce((a, b) => a + b);

// Drawing area left of the title block column; viewport framed on the grid at 1:100.
const VP = { center: [ML + 130, 160], size: [250, 180] };
d.layout(SHEET, [PW, PH], [{ center: VP.center, size: VP.size, view_center: [spanX / 2 - 200, spanY / 2 - 1000], scale: SCALE, locked: true }]);
const base = d.save(MODEL);
d.close();

// ---------- 2. sheet furniture on paper space ----------
const doc = cad.open(MODEL, { layout: SHEET });
const tx = doc.beginEdit();
const P = (spec) => tx.add(Object.assign({ layout: SHEET }, spec));
const fx0 = ML, fy0 = MO, fx1 = PW - MO, fy1 = PH - MO;  // drawing frame
P({ type: "rect", from: [fx0, fy0], to: [fx1, fy1], layer: "SHEET-BORDER" });
P({ type: "rect", from: [fx0 - 5, fy0 - 5], to: [fx1 + 5, fy1 + 5], layer: "SHEET-ZONE" });

// Zone marks: columns numbered from the left, rows lettered from the top, centred on the frame.
const zones = (lo, hi) => {
  const n = Math.round((hi - lo) / ZW), step = (hi - lo) / n;
  return Array.from({ length: n }, (_, i) => lo + i * step).concat([hi]);
};
const zx = zones(fx0, fx1), zy = zones(fy0, fy1);
zx.slice(1, -1).forEach((x) => { for (const y of [fy0, fy1]) P({ type: "line", from: [x, y], to: [x, y + (y === fy0 ? -5 : 5)], layer: "SHEET-ZONE" }); });
zy.slice(1, -1).forEach((y) => { for (const x of [fx0, fx1]) P({ type: "line", from: [x, y], to: [x + (x === fx0 ? -5 : 5), y], layer: "SHEET-ZONE" }); });
zx.slice(1).forEach((x, i) => {
  const cx = (zx[i] + x) / 2;
  for (const y of [fy0 - 3.8, fy1 + 1.2]) P({ type: "text", at: [cx - 0.9, y], value: String(i + 1), height: 2.5, layer: "SHEET-ZONE" });
});
zy.slice(1).forEach((y, i) => {
  const cy = (zy[i] + y) / 2, letter = String.fromCharCode(65 + zy.length - 2 - i);
  for (const x of [fx0 - 3.8, fx1 + 1.3]) P({ type: "text", at: [x, cy - 1.25], value: letter, height: 2.5, layer: "SHEET-ZONE" });
});

const TB = [fx1 - TB_W, fy0];
const stamp = { PROJECT: "RIVERSIDE OFFICE BLOCK", TITLE: "LEVEL 1 COLUMN GRID", DWG_NO: "S-101",
  SCALE: "1:" + SCALE, DATE: "2026-12-29", REV: "B", DRAWN: "SP", CHECKED: "MY" };
P({ type: "insert", block: "TITLE_A3", at: TB, attributes: stamp, layer: "SHEET-TITLE" });
const REVS = [["REV", "DATE", "DESCRIPTION", "BY"], ["A", "2026-11-30", "FIRST ISSUE FOR COORDINATION", "SP"], ["B", "2026-12-29", "GRID C COLUMNS REVISED", "SP"]];
P({ type: "table", at: [TB[0], fy0 + TB_H + 6 * REVS.length + 4], cells: REVS, row_height: 6, column_widths: [15, 30, 115, 20], text_height: 2.5, layer: "SHEET-TITLE" });
P({ type: "text", at: [VP.center[0] - VP.size[0] / 2, VP.center[1] - VP.size[1] / 2 - 7], value: "LEVEL 1 COLUMN GRID  1:" + SCALE, height: 5, layer: "SHEET-TEXT" });
const sheet = tx.commit(OUT, { allow_lossy: false });

// ---------- 3. read the sheet back ----------
const out = cad.open(OUT, { layout: SHEET });
const vp = out.viewports({ layout: SHEET });
const tb = out.inserts({ block: "TITLE_A3" });
cad.assert(vp.length === 1 && tb.length === 1, "Expected one viewport and one title block");
for (const [k, v] of Object.entries(stamp)) cad.assert(tb[0].attrs[k] === v, "Attribute " + k + " did not read back");

return {
  saved: [base, sheet],
  facts: {
    sheet_size: PW + "x" + PH,
    frame_size: (fx1 - fx0) + "x" + (fy1 - fy0),
    zones: (zx.length - 1) + "x" + (zy.length - 1),
    viewport_scale: vp[0].scale_ratio,
    attribute_tags: FIELDS.map(([t]) => t).join(","),
    revisions: REVS.length - 1,
    columns: grid.intersections.length,
    grid_tags: out.inserts({ block: "GRID_TAG" }).length,
  },
};
