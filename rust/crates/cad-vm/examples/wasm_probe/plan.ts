// A 9 m x 6 m plan, with an entrance and two round columns (millimetres).
const width: number = 9000;
const d = new cad.Drawing({ units: "mm" });
d.line(0, 0, 3800, 0).line(4800, 0, width, 0);
d.line(width, 0, width, 6000).line(width, 6000, 0, 6000).line(0, 6000, 0, 0);
d.line(3300, 6000, 3300, 2500).line(3300, 1500, 3300, 0);
d.line(3300, 3400, 5700, 3400).line(6700, 3400, width, 3400);
for (const x of [1200, 7800]) d.circle(x, 4500, 180);
return d.toSpec();
