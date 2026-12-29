// Electrical single-line diagram of a 400/230 V distribution board: incomer, meter, main breaker, busbar, outgoing breakers with attributes, cable tags, schedule and legend.
// Run: maiyulao-cad eval --file examples/gallery/single-line-diagram.js --json
const d = new cad.Drawing({ units: "mm" });

d.layer("E-FRAME", { color: 8 })
  .layer("E-BUS", { color: 1, lineweight: 70 })
  .layer("E-CABLE", { color: 7 })
  .layer("E-DEVICE", { color: 4 })
  .layer("E-EARTH", { color: 3 })
  .layer("E-TEXT", { color: 7 })
  .layer("E-TABLE", { color: 2 });

// Circuit-breaker symbol, drawn downwards from its top terminal at the base point.
d.block("BREAKER", (b) => {
  b.line(0, 0, 0, -5, { layer: "E-DEVICE" });
  b.line(-1.2, -3.8, 1.2, -6.2, { layer: "E-DEVICE" });
  b.line(-1.2, -6.2, 1.2, -3.8, { layer: "E-DEVICE" });
  b.line(0, -5, -4, -12, { layer: "E-DEVICE" });
  b.line(0, -12, 0, -17, { layer: "E-DEVICE" });
  b.attdef("CCT", 2.5, -4, { layer: "E-TEXT", height: 2.2, default: "C?" });
  b.attdef("RATING", 2.5, -7.5, { layer: "E-TEXT", height: 2, default: "0A" });
  b.attdef("POLES", 2.5, -10.5, { layer: "E-TEXT", height: 2, default: "1P" });
  b.attdef("CURVE", 2.5, -13.5, { layer: "E-TEXT", height: 2, default: "C" });
});
d.block("METER", (b) => {
  b.circle(0, -6, 6, { layer: "E-DEVICE" });
  b.text(0, -7, "kWh", { layer: "E-DEVICE", height: 2.5, justify: "center" });
});
d.block("EARTH", (b) => {
  b.line(0, 0, 0, -4, { layer: "E-EARTH" });
  for (let i = 0; i < 3; i++) b.line(-3 + i, -4 - i * 1.5, 3 - i, -4 - i * 1.5, { layer: "E-EARTH" });
});

// Outgoing circuits: rating A, poles, cable mm2, connected load kW.
const CIRCUITS = [
  ["C1", "Lighting ground floor", 10, 1, 1.5, 0.8],
  ["C2", "Lighting first floor", 10, 1, 1.5, 0.6],
  ["C3", "Sockets kitchen", 20, 1, 2.5, 2.0],
  ["C4", "Sockets living", 20, 1, 2.5, 1.5],
  ["C5", "Sockets bedrooms", 20, 1, 2.5, 1.5],
  ["C6", "Water heater", 20, 1, 4, 3.0],
  ["C7", "Air-con unit 1", 16, 1, 2.5, 1.8],
  ["C8", "Air-con unit 2", 16, 1, 2.5, 1.8],
  ["C9", "Cooker", 32, 1, 6, 4.5],
  ["C10", "EV charger", 32, 3, 6, 11.0],
  ["C11", "Spare", 16, 1, 2.5, 0],
];
const MAIN = { rating: 63, poles: 4 };
const X0 = 60, PITCH = 30, BUS_Y = 200;
const busX1 = X0 + PITCH * (CIRCUITS.length - 1) + 15;

// Incoming supply, meter and main breaker.
const inX = 40;
d.text(inX - 25, 284, "FROM UTILITY 400/230 V 3PH+N 50 Hz", { layer: "E-TEXT", height: 2.5 });
d.line(inX, 280, inX, 262, { layer: "E-CABLE" });
d.insert("METER", inX, 262, { layer: "E-DEVICE" });
d.line(inX, 250, inX, 240, { layer: "E-CABLE" });
d.insert("BREAKER", inX, 240, { layer: "E-DEVICE", scale: 1.3, attrs: { CCT: "MAIN", RATING: `${MAIN.rating}A`, POLES: `${MAIN.poles}P`, CURVE: "MCCB 25kA" } });
d.line(inX, 240 - 17 * 1.3, inX, BUS_Y, { layer: "E-CABLE" });
d.text(inX + 3, 244, "4x16 mm2 Cu XLPE + 10 mm2 E", { layer: "E-TEXT", height: 2 });

// Busbar and earth bar.
d.polyline([[inX - 5, BUS_Y], [busX1, BUS_Y]], { layer: "E-BUS", width: 1.2 });
d.text(busX1 + 2, BUS_Y - 1, `BUSBAR ${MAIN.rating}A TPN`, { layer: "E-TEXT", height: 2.2 });
d.line(inX - 5, 110, busX1, 110, { layer: "E-EARTH" });
d.insert("EARTH", inX - 5, 110, { layer: "E-EARTH" });
d.text(busX1 + 2, 109, "MAIN EARTH BAR", { layer: "E-TEXT", height: 2.2 });

// Phase allocation: three-phase circuits load all three phases first, then each
// single-phase circuit, largest first, goes to the least-loaded phase.
const phaseKw = { L1: 0, L2: 0, L3: 0 };
const phaseOf = {};
for (const [cct, , , poles, , kw] of CIRCUITS.filter((c) => c[3] === 3)) {
  phaseOf[cct] = "L123";
  for (const p of Object.keys(phaseKw)) phaseKw[p] += kw / 3;
}
for (const [cct, , , , , kw] of CIRCUITS.filter((c) => c[3] === 1).sort((a, b) => b[5] - a[5])) {
  const p = Object.keys(phaseKw).reduce((a, b) => (phaseKw[b] < phaseKw[a] ? b : a));
  phaseOf[cct] = p;
  phaseKw[p] += kw;
}
const schedule = [["CCT", "DESCRIPTION", "MCB", "POLES", "PHASE", "CABLE", "LOAD kW"]];
CIRCUITS.forEach(([cct, desc, amps, poles, mm2, kw], i) => {
  const x = X0 + i * PITCH;
  const phase = phaseOf[cct];
  const cores = poles === 3 ? 5 : 3;
  const cable = `${cores}C ${mm2} mm2`;
  d.line(x, BUS_Y, x, 190, { layer: "E-CABLE" });
  d.insert("BREAKER", x, 190, { layer: "E-DEVICE", attrs: { CCT: cct, RATING: `${amps}A`, POLES: `${poles}P`, CURVE: amps >= 32 ? "C" : "B" } });
  d.line(x, 173, x, 130, { layer: "E-CABLE" });
  d.text(x - 1.5, 135, `${cct}-${cable}`, { layer: "E-TEXT", height: 2, rotation_deg: 90 });
  d.line(x + 6, 116, x + 6, 110, { layer: "E-EARTH" });
  d.circle(x, 126, 4, { layer: "E-DEVICE" });
  d.text(x, 125.2, phase, { layer: "E-TEXT", height: 1.8, justify: "center" });
  d.text(x, 118, desc, { layer: "E-TEXT", height: 1.6, justify: "center" });
  schedule.push([cct, desc, `${amps}A`, `${poles}P`, phase, cable, kw.toFixed(1)]);
});

const totalKw = CIRCUITS.reduce((s, c) => s + c[5], 0);
schedule.push(["", "TOTAL CONNECTED", "", "", "", "", totalKw.toFixed(1)]);
d.table([15, 100], schedule, { layer: "E-TABLE", row_height: 6, column_widths: [12, 46, 14, 14, 15, 24, 18], text_height: 2.2 });

const legend = [
  ["SYMBOL", "MEANING"],
  ["X on contact", "Circuit breaker (MCB / MCCB)"],
  ["kWh circle", "Utility energy meter"],
  ["Thick red bar", "Busbar 3PH+N"],
  ["Ln circle", "Phase allocation of circuit"],
  ["Stacked bars", "Protective earth"],
];
d.table([190, 100], legend, { layer: "E-TABLE", row_height: 6, column_widths: [30, 60], text_height: 2.2 });

// A3 frame and title block.
d.rect(5, 5, 410, 287, { layer: "E-FRAME" });
d.rect(290, 5, 125, 30, { layer: "E-FRAME" });
d.line(290, 20, 415, 20, { layer: "E-FRAME" });
d.text(294, 26, "DB-01 SINGLE LINE DIAGRAM", { layer: "E-TEXT", height: 3.5 });
d.text(294, 10, `MAIN ${MAIN.rating}A ${MAIN.poles}P  |  ${CIRCUITS.length} WAYS  |  NTS`, { layer: "E-TEXT", height: 2.5 });

const saved = d.save("single-line-diagram.dxf");

// Read the breakers back from the saved file and total their attribute ratings.
const doc = cad.open("single-line-diagram.dxf");
const outgoing = doc.inserts({ block: "BREAKER" }).filter((ins) => ins.attrs.CCT !== "MAIN");
const totalRated = outgoing.reduce((s, ins) => s + parseFloat(ins.attrs.RATING), 0);
cad.assert(outgoing.length === CIRCUITS.length, "every circuit has a breaker", { found: outgoing.length });
const amps = (kw) => +((kw * 1000) / 230).toFixed(1);
return {
  saved,
  facts: {
    circuit_count: outgoing.length,
    total_rated_current_a: totalRated,
    main_breaker_a: MAIN.rating,
    connected_load_kw: +totalKw.toFixed(1),
    l1_current_a: amps(phaseKw.L1),
    l2_current_a: amps(phaseKw.L2),
    l3_current_a: amps(phaseKw.L3),
  },
};
