// Door and window schedule: a native table of types, sizes and counts, with an elevation block of each type inserted in a row.
// Run: maiyulao-cad eval --file examples/gallery/door-window-schedule.js --json
const d = new cad.Drawing({ units: "mm" });
d.linetype("DASHED", [60, -30], { description: "Dashed __ __ __" });
d.layer("A-DOOR-ELEV", { color: 42 })
  .layer("A-GLAZ-ELEV", { color: 4 })
  .layer("A-OPEN-IND", { color: 8, linetype: "DASHED" })
  .layer("A-FLOR", { color: 7, lineweight: 50 })
  .layer("A-ANNO-TABL", { color: 7 })
  .layer("A-ANNO-TEXT", { color: 2 })
  .layer("A-ANNO-DIMS", { color: 3 });
d.dimStyle("ARCH-50", { text_height: 100, arrow_size: 70, extension_offset: 50, extension_length: 80, text_gap: 30, decimals: 0 });

// Opening types: kind, leaf/pane layout, size, sill height and where they occur
const FRAME = 60;
const types = [
  { mark: "D1", desc: "Single leaf door", kind: "door", leaves: 1, w: 900, h: 2100, sill: 0, finish: "Timber, painted", rooms: ["Bedroom 1", "Bedroom 2", "Kitchen", "Study"] },
  { mark: "D2", desc: "Bathroom door", kind: "door", leaves: 1, w: 800, h: 2100, sill: 0, finish: "Timber, louvred", rooms: ["Bath", "WC"] },
  { mark: "D3", desc: "Double entrance door", kind: "door", leaves: 2, w: 1500, h: 2400, sill: 0, finish: "Steel, security", rooms: ["Entrance"] },
  { mark: "W1", desc: "Two-pane casement", kind: "window", leaves: 2, w: 1500, h: 1500, sill: 900, finish: "Alu, double glazed", rooms: ["Bedroom 1", "Bedroom 2", "Study"] },
  { mark: "W2", desc: "Three-pane casement", kind: "window", leaves: 3, w: 2400, h: 1500, sill: 900, finish: "Alu, double glazed", rooms: ["Living", "Dining"] },
  { mark: "W3", desc: "High-level hopper", kind: "window", leaves: 1, w: 900, h: 600, sill: 1600, finish: "Alu, obscure glass", rooms: ["Bath", "WC", "Kitchen"] },
];

// One elevation block per type, base point at the bottom-left of the frame
function opening(b, t) {
  const lay = t.kind === "door" ? "A-DOOR-ELEV" : "A-GLAZ-ELEV";
  b.rect(0, 0, t.w, t.h, { layer: lay });
  b.rect(FRAME, t.kind === "door" ? 0 : FRAME, t.w - 2 * FRAME, t.h - (t.kind === "door" ? FRAME : 2 * FRAME), { layer: lay });
  const lw = (t.w - 2 * FRAME) / t.leaves, y0 = t.kind === "door" ? 0 : FRAME, y1 = t.h - FRAME;
  for (let i = 0; i < t.leaves; i++) {
    const x0 = FRAME + i * lw, x1 = x0 + lw;
    if (i > 0) b.line(x0, y0, x0, y1, { layer: lay });
    if (t.kind === "window" && t.leaves === 1) {
      // hopper: hinged at the bottom, so the opening triangle points down to the hinge
      b.polyline([[x0, y1], [(x0 + x1) / 2, y0], [x1, y1]], { layer: "A-OPEN-IND" });
      continue;
    }
    const hingeLeft = i % 2 === 0;
    const hx = hingeLeft ? x0 : x1, ax = hingeLeft ? x1 : x0;
    b.polyline([[ax, y0], [hx, (y0 + y1) / 2], [ax, y1]], { layer: "A-OPEN-IND" }); // apex on the hinge side
    if (t.kind === "door") b.rect(hingeLeft ? x1 - 120 : x0 + 60, 1000, 60, 150, { layer: lay });
  }
  if (t.kind === "door" && t.leaves === 1) b.rect(FRAME + 150, 300, t.w - 2 * FRAME - 300, t.h - 900, { layer: lay });
}
for (const t of types) d.block("ELEV-" + t.mark, (b) => opening(b, t));

// Elevations in a row on a common floor line, each with its mark and size dimensions
const GAP = 900;
let x = 0;
for (const t of types) {
  t.x = x;
  d.insert("ELEV-" + t.mark, x, t.sill, { layer: t.kind === "door" ? "A-DOOR-ELEV" : "A-GLAZ-ELEV" });
  d.linearDim([x, t.sill + t.h], [x + t.w, t.sill + t.h], { layer: "A-ANNO-DIMS", axis: "x", offset: 250, style: "ARCH-50" });
  d.linearDim([x + t.w, t.sill], [x + t.w, t.sill + t.h], { layer: "A-ANNO-DIMS", axis: "y", offset: 250, style: "ARCH-50" });
  if (t.sill > 0) d.linearDim([x + t.w, 0], [x + t.w, t.sill], { layer: "A-ANNO-DIMS", axis: "y", offset: 250, style: "ARCH-50" });
  d.circle(x + t.w / 2, -450, 220, { layer: "A-ANNO-TEXT" });
  d.text(x + t.w / 2, -510, t.mark, { layer: "A-ANNO-TEXT", height: 140, justify: "center" });
  d.text(x + t.w / 2, -900, t.desc.toUpperCase(), { layer: "A-ANNO-TEXT", height: 90, justify: "center" });
  x += t.w + GAP;
}
const rowEnd = x - GAP;
d.line(-300, 0, rowEnd + 600, 0, { layer: "A-FLOR" });
d.text(-300, 3400, "ELEVATIONS OF OPENING TYPES (VIEWED FROM OUTSIDE) 1:50", { layer: "A-ANNO-TEXT", height: 160 });

// Schedule table
const m2 = (t) => (t.w * t.h) / 1e6;
const header = ["MARK", "DESCRIPTION", "W x H (mm)", "SILL", "COUNT", "AREA m2", "LOCATION", "FINISH"];
const rows = types.map((t) => [
  t.mark, t.desc, t.w + " x " + t.h, String(t.sill), String(t.rooms.length),
  (m2(t) * t.rooms.length).toFixed(2), t.rooms.join(", "), t.finish,
]);
const doors = types.filter((t) => t.kind === "door"), windows = types.filter((t) => t.kind === "window");
const count = (list) => list.reduce((n, t) => n + t.rooms.length, 0);
const area = (list) => list.reduce((s, t) => s + m2(t) * t.rooms.length, 0);
rows.push(["", "TOTAL DOORS", "", "", String(count(doors)), area(doors).toFixed(2), "", ""]);
rows.push(["", "TOTAL WINDOWS", "", "", String(count(windows)), area(windows).toFixed(2), "", ""]);
const colW = [700, 2100, 1300, 600, 700, 900, 3000, 1900];
d.table([-300, -1500], [header].concat(rows), { layer: "A-ANNO-TABL", row_height: 380, column_widths: colW, text_height: 110 });
d.text(-300, -1250, "DOOR AND WINDOW SCHEDULE", { layer: "A-ANNO-TEXT", height: 160 });

const notes = [
  "NOTES",
  "1. All sizes are structural opening sizes in mm; verify on site before ordering.",
  "2. Elevations viewed from outside. Dashed triangle points to the hinge side.",
  "3. Sill heights measured from finished floor level.",
  "4. Glazing to bathrooms and WC obscure; safety glass below 800 mm above floor.",
  "5. Entrance door D3: three-point lock, fire rating EI30.",
];
d.mtext(colW.reduce((a, b) => a + b, 0) + 300, -1500, notes.join("\n"), { layer: "A-ANNO-TEXT", height: 100, width: 3200, attach: "top_left", line_spacing: 1.4 });

const saved = d.save("door-window-schedule.dxf");

// Read the elevations back: one insert per type, every block present
const doc = cad.open("door-window-schedule.dxf");
const ins = doc.inserts();
cad.assert(ins.length === types.length, "one elevation per type", { found: ins.length });
cad.assert(types.every((t) => ins.some((i) => i.block === "ELEV-" + t.mark)), "every type has its block");
const glazing = windows.reduce((s, t) => s + ((t.w - 2 * FRAME) * (t.h - 2 * FRAME) / 1e6) * t.rooms.length, 0);
return {
  saved,
  facts: {
    door_types: doors.length,
    window_types: windows.length,
    doors_total: count(doors),
    windows_total: count(windows),
    door_area_m2: Math.round(area(doors) * 100) / 100,
    window_area_m2: Math.round(area(windows) * 100) / 100,
    clear_glazing_m2: Math.round(glazing * 100) / 100,
    elevations_inserted: ins.length,
  },
};
