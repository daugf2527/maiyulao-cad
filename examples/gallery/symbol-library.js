// Draws a library sheet of annotation symbols as attributed blocks (north arrow, section, level, grid, revision, detail) in a labelled grid.
// Run: maiyulao-cad eval --file examples/gallery/symbol-library.js --json
const OUT = "symbol-library.dxf";
const TH = 3.5;            // attribute text height (mm at plotted size)
const R = 7;               // bubble radius for grid, section and detail marks
const d = new cad.Drawing({ units: "mm" });
d.layer("SYMBOL", { color: 7, lineweight: 35 })
  .layer("SYMBOL-FILL", { color: 8 })
  .layer("ATTR", { color: 2 })
  .layer("LIB-GRID", { color: 9 })
  .layer("LIB-TEXT", { color: 3 });

// Attribute centred (approximately) on x, since attdef has no justification option.
function attr(b, tag, x, y, def, prompt, h = TH) {
  b.attdef(tag, x - def.length * h * 0.4, y - h / 2, { layer: "ATTR", height: h, default: def, prompt });
}
const triangle = (cx, cy, s) => [[cx - s / 2, cy - s * 0.29], [cx + s / 2, cy - s * 0.29], [cx, cy + s * 0.58]];

const SYMBOLS = [
  ["NORTH_ARROW", "North arrow", (b) => {
    b.circle(0, 0, 10, { layer: "SYMBOL" });
    b.polyline([[0, 12], [5, -8], [0, -4], [-5, -8]], { closed: true, layer: "SYMBOL" });
    b.hatch([[0, 12], [0, -4], [-5, -8]], { layer: "SYMBOL-FILL", pattern: "SOLID" });
    attr(b, "NORTH", 0, 16, "N", "North label");
  }, { NORTH: "N" }],
  ["SECTION_MARK", "Section mark", (b) => {
    b.circle(0, 0, R, { layer: "SYMBOL" });
    b.line(-R, 0, R, 0, { layer: "SYMBOL" });
    b.hatch([[R, 0], [R + 7, 0], [R, R]], { layer: "SYMBOL-FILL", pattern: "SOLID" });
    b.line(-R - 14, 0, -R, 0, { layer: "SYMBOL", lineweight: 70 });
    attr(b, "SECTION", 0, R / 2, "A", "Section letter");
    attr(b, "SHEET", 0, -R / 2, "A-301", "Drawn on sheet", 2.5);
  }, { SECTION: "B", SHEET: "A-302" }],
  ["LEVEL_MARK", "Level mark", (b) => {
    b.polyline([[0, 0], [-3, 4], [3, 4]], { closed: true, layer: "SYMBOL" });
    b.hatch([[0, 0], [-3, 4], [0, 4]], { layer: "SYMBOL-FILL", pattern: "SOLID" });
    b.line(-12, 0, 24, 0, { layer: "SYMBOL" });
    b.line(0, 4, 24, 4, { layer: "SYMBOL" });
    b.attdef("LEVEL", 4, 5.5, { layer: "ATTR", height: TH, default: "+0.000", prompt: "Level (m)" });
    b.attdef("NAME", 4, -5, { layer: "ATTR", height: 2.5, default: "FFL", prompt: "Level name" });
  }, { LEVEL: "+3.150", NAME: "LEVEL 1 FFL" }],
  ["GRID_BUBBLE", "Grid bubble", (b) => {
    b.circle(0, 0, R, { layer: "SYMBOL" });
    b.line(0, -R, 0, -R - 20, { layer: "SYMBOL", linetype: "CENTER" });
    attr(b, "GRID", 0, 0, "1", "Grid name");
  }, { GRID: "C" }],
  ["REV_TAG", "Revision tag", (b) => {
    b.polyline(triangle(0, 0, 12), { closed: true, layer: "SYMBOL" });
    attr(b, "REV", 0, -0.5, "A", "Revision");
  }, { REV: "B" }],
  ["DETAIL_CALLOUT", "Detail callout", (b) => {
    b.circle(0, 0, R + 1, { layer: "SYMBOL" });
    b.line(-R - 1, 0, R + 1, 0, { layer: "SYMBOL" });
    b.line(R + 1, 0, R + 15, 0, { layer: "SYMBOL" });
    attr(b, "DETAIL", 0, R / 2 + 0.5, "1", "Detail number");
    attr(b, "SHEET", 0, -R / 2 - 0.5, "A-501", "Drawn on sheet", 2.5);
  }, { DETAIL: "4", SHEET: "A-510" }],
];

d.linetype("CENTER", [6, -2, 1.5, -2], { description: "Center ____ _ ____" });
for (const [name, , build] of SYMBOLS) d.block(name, build, { base_point: [0, 0] });

// Library grid: 3 columns x 2 rows of 70 x 60 mm cells, symbol in the middle, name and tags below.
const COLS = 3, CW = 70, CH = 60, X0 = 10, Y0 = 10;
const ROWS = Math.ceil(SYMBOLS.length / COLS);
SYMBOLS.forEach(([name, title, , sample], i) => {
  const col = i % COLS, row = ROWS - 1 - Math.floor(i / COLS);
  const x = X0 + col * CW, y = Y0 + row * CH;
  d.rect(x, y, CW, CH, { layer: "LIB-GRID" });
  d.line(x, y + 14, x + CW, y + 14, { layer: "LIB-GRID" });
  d.insert(name, x + CW / 2, y + 36, { layer: "SYMBOL", attrs: sample });
  d.text(x + CW / 2, y + 9, title.toUpperCase(), { layer: "LIB-TEXT", height: 3.5, justify: "MC" });
  d.text(x + CW / 2, y + 4, name + "  [" + Object.keys(sample).join(", ") + "]", { layer: "LIB-TEXT", height: 2, justify: "MC" });
});
d.rect(X0, Y0 + ROWS * CH, COLS * CW, 14, { layer: "LIB-GRID" });
d.text(X0 + 4, Y0 + ROWS * CH + 5, "ANNOTATION SYMBOL LIBRARY  -  PLOTTED SIZE, SCALE INSERTS BY DRAWING SCALE", { layer: "LIB-TEXT", height: 3.5 });
// Attribute legend beside the grid: one row per tag with its prompt and default, read from the definitions.
const legend = [["BLOCK", "TAG", "PROMPT", "DEFAULT"]];
for (const [name, , build] of SYMBOLS) {
  const rec = { attdef: (tag, x, y, o) => legend.push([name, tag, o.prompt, o.default]) };
  for (const k of ["circle", "line", "polyline", "hatch"]) rec[k] = () => rec;
  build(rec);
}
d.table([X0 + COLS * CW + 10, Y0 + ROWS * CH + 14], legend, { row_height: 6, column_widths: [34, 18, 32, 18], text_height: 2.2, layer: "LIB-TEXT" });
const saved = d.save(OUT);
d.close();

// Read the library back: every block must be inserted once with its sample attributes.
const doc = cad.open(OUT, { layout: "Model" });
const blocks = doc.summary().blocks.filter((b) => SYMBOLS.some(([n]) => n === b.name));
const inserts = doc.inserts({ layer: "SYMBOL" });
let tags = 0;
for (const [name, , , sample] of SYMBOLS) {
  const ins = inserts.filter((r) => r.block === name);
  cad.assert(ins.length === 1, "Expected one sample insert of " + name);
  for (const [tag, value] of Object.entries(sample)) {
    cad.assert(ins[0].attrs[tag] === value, name + "." + tag + " did not read back", { attrs: ins[0].attrs });
    tags++;
  }
}

return {
  saved,
  facts: {
    block_names: SYMBOLS.map(([n]) => n).join(","),
    block_count: blocks.length,
    sample_inserts: inserts.length,
    attribute_tags: tags,
    legend_rows: legend.length - 1,
    grid: COLS + "x" + ROWS,
  },
};
