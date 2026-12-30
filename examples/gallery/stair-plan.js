// Dog-leg (half-turn) stair plan: two flights and a landing in a walled stairwell, treads by loop, walking line arrow, riser/going dimensions.
// Run: maiyulao-cad eval --file examples/gallery/stair-plan.js --json
const d = new cad.Drawing({ units: "mm" });
d.layer("A-WALL", { color: 7, lineweight: 50 })
  .layer("A-WALL-PATT", { color: 8 })
  .layer("A-STAIR", { color: 4 })
  .layer("A-STAIR-TREAD", { color: 4 })
  .layer("A-STAIR-RAIL", { color: 6 })
  .layer("A-STAIR-WALK", { color: 1 })
  .layer("A-ANNO-TEXT", { color: 2 })
  .layer("A-ANNO-DIMS", { color: 3 });
d.dimStyle("ARCH-50", { text_height: 120, arrow_size: 80, extension_offset: 60, extension_length: 80, text_gap: 30, decimals: 0 });

// Design inputs
const FLOOR_HEIGHT = 3000;   // finished floor to finished floor
const MAX_RISER = 175;       // code limit
const WIDTH = 1200;          // clear flight width
const WELL = 100;            // gap between the two flights
const WALL = 200;

// Riser count and height from the floor height, going from the 2R + G = 630 comfort rule
const risers = 2 * Math.ceil(FLOOR_HEIGHT / MAX_RISER / 2);          // even, so both flights match
const riserHeight = FLOOR_HEIGHT / risers;
const going = Math.min(300, Math.max(250, Math.floor((630 - 2 * riserHeight) / 10) * 10));
const risersPerFlight = risers / 2;
const treadsPerFlight = risersPerFlight - 1;                         // the landing is the last tread
const flightLen = treadsPerFlight * going;
const landing = WIDTH + 100;
const inner = [2 * WIDTH + WELL, flightLen + landing];               // clear stairwell size
const x2 = WIDTH + WELL;                                             // second flight starts here

function box(x0, y0, x1, y1) { return [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]; }

// Stairwell walls (three sides closed, open side at the bottom where the flights start)
const wallRuns = [
  box(-WALL, -600, 0, inner[1] + WALL),
  box(inner[0], -600, inner[0] + WALL, inner[1] + WALL),
  box(-WALL, inner[1], inner[0] + WALL, inner[1] + WALL),
];
const walls = cad.booleanPolygons("union", wallRuns, []);
for (const p of walls.polygons) d.polyline(p.exterior, { layer: "A-WALL", closed: true });
d.hatch(walls, { layer: "A-WALL-PATT", pattern: "ANSI31", scale: 8 });

// Flights: outline + one line per riser nosing, drawn in a loop
function flight(x0, dir, firstTread) {
  const y0 = dir > 0 ? 0 : flightLen;
  d.polyline(box(x0, 0, x0 + WIDTH, flightLen), { layer: "A-STAIR", closed: true });
  for (let i = 1; i < risersPerFlight; i++) {
    const y = y0 + dir * i * going;
    d.line(x0, y, x0 + WIDTH, y, { layer: "A-STAIR-TREAD" });
  }
  for (let i = 0; i < treadsPerFlight; i++) {
    const y = y0 + dir * (i + 0.5) * going;
    d.text(x0 + WIDTH / 2 + (dir > 0 ? 300 : -300), y - 40, String(firstTread + i), { layer: "A-ANNO-TEXT", height: 80, justify: "center" });
  }
}
flight(0, 1, 1);
flight(x2, -1, treadsPerFlight + 1);
d.polyline(box(0, flightLen, inner[0], inner[1]), { layer: "A-STAIR", closed: true });
d.text(inner[0] / 2, flightLen + landing - 250, "LANDING", { layer: "A-ANNO-TEXT", height: 120, justify: "center" });
d.text(inner[0] / 2, flightLen + landing - 420, "+" + (FLOOR_HEIGHT / 2).toFixed(0), { layer: "A-ANNO-TEXT", height: 100, justify: "center" });

// Handrails along the well, joined around the landing with a half-round
const cxWell = WIDTH + WELL / 2;
d.polyline([[WIDTH - 50, 0], [WIDTH - 50, flightLen], [x2 + 50, flightLen], [x2 + 50, 0]],
  { layer: "A-STAIR-RAIL", bulges: [0, 1, 0, 0] });
d.circle(cxWell, flightLen, 30, { layer: "A-STAIR-RAIL" });

// Walking line: up the centre of flight 1, round the landing, down flight 2, arrow at the top step
const wl = WIDTH / 2;
d.polyline([[wl, going / 2], [wl, flightLen], [x2 + WIDTH / 2, flightLen], [x2 + WIDTH / 2, going]],
  { layer: "A-STAIR-WALK", bulges: [0, -1, 0, 0] });
d.polyline([[x2 + WIDTH / 2, going], [x2 + WIDTH / 2, going - 250]], { layer: "A-STAIR-WALK", widths: [[120, 0], [0, 0]] });
d.circle(wl, going / 2, 40, { layer: "A-STAIR-WALK" });
d.text(wl, -250, "UP", { layer: "A-ANNO-TEXT", height: 150, justify: "center" });

// Dimensions
const dim = (p1, p2, axis, offset, text) => d.linearDim(p1, p2, { layer: "A-ANNO-DIMS", axis, offset, style: "ARCH-50", text_override: text });
dim([0, 0], [0, flightLen], "y", -WALL - 350, treadsPerFlight + " x " + going + " = " + flightLen);
dim([0, flightLen], [0, inner[1]], "y", -WALL - 350);
dim([-WALL, -600], [-WALL, inner[1] + WALL], "y", -1100);
dim([0, -600], [WIDTH, -600], "x", -350);
dim([WIDTH, -600], [x2, -600], "x", -350);
dim([x2, -600], [inner[0], -600], "x", -350);
dim([-WALL, -600], [inner[0] + WALL, -600], "x", -700);

d.mtext(inner[0] + WALL + 400, inner[1], [
  "STAIR S1 - DOG-LEG",
  "FLOOR TO FLOOR " + FLOOR_HEIGHT,
  risers + " RISERS @ " + riserHeight.toFixed(1),
  2 * treadsPerFlight + " TREADS @ " + going + " GOING",
  "CLEAR WIDTH " + WIDTH,
  "2R+G = " + (2 * riserHeight + going).toFixed(1),
].join("\n"), { layer: "A-ANNO-TEXT", height: 110, width: 2200, attach: "top_left" });
d.text(inner[0] / 2, -2100, "STAIR PLAN 1:50", { layer: "A-ANNO-TEXT", height: 200, justify: "center" });

const saved = d.save("stair-plan.dxf");

// Count the nosing lines back from the saved file
const doc = cad.open("stair-plan.dxf");
const nosings = doc.segments({ layer: "A-STAIR-TREAD" });
cad.assert(nosings.length === 2 * treadsPerFlight, "one nosing per tread", { found: nosings.length });
cad.assert(nosings.every((s) => Math.abs(s.length - WIDTH) < 1e-6), "nosings span the flight width");
return {
  saved,
  facts: {
    floor_height: FLOOR_HEIGHT,
    risers,
    riser_height: Math.round(riserHeight * 100) / 100,
    tread_count: nosings.length,
    going,
    flight_length: flightLen,
    landing_depth: landing,
    comfort_2r_plus_g: Math.round((2 * riserHeight + going) * 10) / 10,
  },
};
