// Embedded CAD Compiler Standard Library (`globalThis.cad` & `import * as cad from "cad"`).
// Loaded once per VM execution on the same Heap via `CadVm::eval_with_module_bootstrap`.
const __native = require("__cad_native");
// Drawing calls record sourceLine() directly (no bootstrap host call)
// so late entity failures retain script lines even when tracing is disabled.

class CoachError extends Error {
  constructor(code, message, detail) {
    const msg = message || "CAD coach error";
    super(msg);
    this.name = "CoachError";
    this.code = code || "COACH_ERROR";
    this.message = msg;
    if (detail !== undefined) {
      this.detail = detail;
    }
  }
}

function __cloneSpecValue(v) {
  if (v === null || typeof v !== "object") return v;
  if (Array.isArray(v)) {
    const out = new Array(v.length);
    for (let i = 0; i < v.length; i++) out[i] = __cloneSpecValue(v[i]);
    return out;
  }
  const out = {};
  const keys = Object.keys(v);
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    out[k] = __cloneSpecValue(v[k]);
  }
  return out;
}

function __isFiniteNum(v) {
  return typeof v === "number" && Number.isFinite(v);
}

const __COMMON_OPT_KEYS = ["layer", "color", "linetype", "lineweight", "transparency", "linetype_scale", "id"];

function __checkColor(val, label) {
  if (__isFiniteNum(val)) {
    if (!Number.isInteger(val) || val < 1 || val > 255) {
      throw new CoachError(
        "COACH_INVALID_COLOR",
        label + " numeric color must be an ACI integer in 1..255 (e.g. color: 1, \"ByLayer\", \"ByBlock\", or { rgb: [255, 0, 0] })",
        { actual: val, how_to_fix: "Pass an ACI integer 1..255, \"ByLayer\", \"ByBlock\", or { rgb: [r, g, b] } with 0..255 integers." }
      );
    }
    return val;
  }
  if (typeof val === "string") {
    const trimmed = val.trim().toLowerCase();
    if (trimmed === "bylayer") return "ByLayer";
    if (trimmed === "byblock") return "ByBlock";
  }
  if (val && typeof val === "object" && !Array.isArray(val)) {
    const keys = Object.keys(val);
    if (keys.length === 1 && keys[0] === "rgb" && Array.isArray(val.rgb) && val.rgb.length === 3 &&
        val.rgb.every(function (c) { return __isFiniteNum(c) && Number.isInteger(c) && c >= 0 && c <= 255; })) {
      return { rgb: [val.rgb[0], val.rgb[1], val.rgb[2]] };
    }
  }
  throw new CoachError(
    "COACH_INVALID_COLOR",
    label + " must be an ACI integer (1..255), \"ByLayer\", \"ByBlock\", or { rgb: [r, g, b] } (e.g. color: 1 or { rgb: [255, 0, 0] })",
    { actual: val, how_to_fix: "Pass an ACI integer 1..255, \"ByLayer\", \"ByBlock\", or { rgb: [r, g, b] } with 0..255 integers." }
  );
}

function __checkKeys(method, opts, allowed) {
  if (opts === undefined || opts === null) return;
  if (typeof opts !== "object" || Array.isArray(opts)) {
    throw new CoachError(
      "COACH_INVALID_OPTIONS",
      method + "() options must be a plain object (allowed keys: " + allowed.join(", ") + ")",
      { actual: opts, allowed: allowed, how_to_fix: "Pass an options object using only: " + allowed.join(", ") + "." }
    );
  }
  const keys = Object.keys(opts);
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    if (allowed.indexOf(k) === -1) {
      throw new CoachError(
        "COACH_UNKNOWN_OPTION",
        method + "(): unknown option '" + k + "'. Remove '" + k + "' or use allowed options: " + allowed.join(", "),
        { method: method, option: k, allowed: allowed, how_to_fix: "Remove '" + k + "' or replace it with one of: " + allowed.join(", ") + "." }
      );
    }
  }
}

function __optionalNumber(label, value) {
  if (value !== undefined && !__isFiniteNum(value)) {
    throw new CoachError("COACH_INVALID_OPTIONS", label + " must be a finite number", { actual: value });
  }
  return value;
}

function __optionalScale(label, value, allowMirror) {
  __optionalNumber(label, value);
  if (value !== undefined && (allowMirror ? value === 0 : value <= 0)) {
    const expected = allowMirror ? "nonzero" : "positive";
    throw new CoachError("COACH_INVALID_OPTIONS", label + " must be " + expected, { actual: value });
  }
  return value;
}

function __layerSpec(name, opts, previous) {
  if (typeof name !== "string" || !name.trim()) {
    throw new CoachError("COACH_INVALID_LAYER", "layer name must be a non-empty string (e.g. d.layer(\"WALL\", { color: 1 }))", {
      actual: name,
    });
  }
  const o = opts || {};
  __checkKeys("layer", opts, ["color", "rgb", "linetype", "lineweight", "transparency", "plot"]);
  const spec = Object.assign({ name: name, color: 7 }, previous || {});
  if (o.color !== undefined) {
    if (!__isFiniteNum(o.color) || !Number.isInteger(o.color) || o.color < 1 || o.color > 255) {
      throw new CoachError(
        "COACH_INVALID_COLOR",
        "layer color must be an ACI integer in 1..255 (or pass rgb: [r, g, b], e.g. { rgb: [255, 0, 0] })",
        { actual: o.color, how_to_fix: "Pass color: 1..255 or rgb: [r, g, b] with 0..255 integers." }
      );
    }
    spec.color = o.color;
  }
  if (o.rgb !== undefined) spec.rgb = o.rgb;
  if (o.linetype !== undefined) spec.linetype = o.linetype;
  if (o.lineweight !== undefined) {
    __native.checkLineweight(o.lineweight, true);
    spec.lineweight = o.lineweight;
  }
  if (o.transparency !== undefined) spec.transparency = o.transparency;
  if (o.plot !== undefined) {
    if (typeof o.plot !== "boolean") {
      throw new CoachError("COACH_INVALID_OPTIONS", "layer.plot must be a boolean (true or false)", { actual: o.plot });
    }
    spec.plot = o.plot;
  }
  return spec;
}

function __commonOptsOnly(opts, extra) {
  const out = {};
  if (opts && typeof opts === "object") {
    for (let i = 0; i < __COMMON_OPT_KEYS.length; i++) {
      const k = __COMMON_OPT_KEYS[i];
      if (opts[k] !== undefined) out[k] = opts[k];
    }
  }
  if (extra && typeof extra === "object") Object.assign(out, extra);
  return out;
}

function __isSnapExpr(pt) {
  return !!(pt && typeof pt === "object" && !Array.isArray(pt) && typeof pt.snap === "string");
}

/**
 * Whether an object reads other objects when it is made. Delegates directly to
 * Rust `drawing::session::reads_other_objects_raw` (shared with `is_deferred_raw`)
 * so the JS queue and the native session cannot drift apart.
 */
function __readsOtherObjects(ent) {
  if (!ent || typeof ent !== "object" || Array.isArray(ent)) return false;
  return __native.readsOtherObjects(ent);
}

function __polylineWidths(ent, o, count) {
  const bad = function (msg, actual) {
    throw new CoachError("COACH_INVALID_POLYLINE", msg, { actual: actual });
  };
  if (o.width !== undefined && o.widths !== undefined) bad("polyline takes width or widths, not both");
  if (o.width !== undefined) {
    if (!__isFiniteNum(o.width) || o.width < 0) bad("polyline width must be a finite number >= 0", o.width);
    ent.width = o.width;
  }
  if (o.widths !== undefined) {
    if (!Array.isArray(o.widths) || o.widths.length !== count) {
      bad("polyline widths needs one [start, end] pair per point", Array.isArray(o.widths) ? o.widths.length : o.widths);
    }
    ent.widths = o.widths.map(function (w, i) {
      if (!Array.isArray(w) || w.length !== 2 || !w.every(function (x) { return __isFiniteNum(x) && x >= 0; })) {
        bad("polyline widths[" + i + "] must be [start, end] with numbers >= 0", w);
      }
      return [w[0], w[1]];
    });
  }
}

function __checkPt(pt, label) {
  if (__isSnapExpr(pt)) {
    return pt;
  }
  if (!Array.isArray(pt) || pt.length < 2 || !__isFiniteNum(pt[0]) || !__isFiniteNum(pt[1])) {
    throw new CoachError("COACH_INVALID_POINT", label + " must be a finite [x, y] pair or snap descriptor", {
      actual: pt,
      expected: "[finite number, finite number] | { snap: ... }",
      how_to_fix: "Pass finite numeric coordinates, e.g. [0, 0], or a cad.snap.* expression.",
    });
  }
  return [pt[0], pt[1]];
}

function __refId(target) {
  if (target && typeof target === "object") {
    if (typeof target.id === "string" && target.id.length > 0) return target.id;
    if (typeof target.handle_hex === "string" && target.handle_hex.length > 0) return target.handle_hex;
    if (typeof target.handle === "string" && target.handle.length > 0) return target.handle;
  }
  if (typeof target === "string" && target.length > 0) return target;
  throw new CoachError("COACH_INVALID_REF", "Expected an EntityRef, entity object, or id/handle string", {
    actual: target,
  });
}

function __withSnapOpts(base, opts) {
  const out = Object.assign({}, base);
  if (opts && typeof opts === "object") {
    if (opts.offset !== undefined) out.offset = __checkPt(opts.offset, "snap.offset");
    if (opts.near !== undefined) out.near = __checkPt(opts.near, "snap.near");
    if (opts.base !== undefined) out.base = __checkPt(opts.base, "snap.base");
    if (typeof opts.end === "string") out.end = opts.end;
    if (__isFiniteNum(opts.index)) out.index = Math.floor(opts.index);
    if (__isFiniteNum(opts.parameter)) out.parameter = opts.parameter;
  }
  return out;
}

const snap = {
  endpoint: function (target, opts) {
    return __withSnapOpts({ snap: "endpoint", of: __refId(target) }, opts);
  },
  midpoint: function (target, opts) {
    return __withSnapOpts({ snap: "midpoint", of: __refId(target) }, opts);
  },
  parameter: function (target, parameter, opts) {
    return __withSnapOpts({ snap: "parameter", of: __refId(target), parameter: parameter }, opts);
  },
  intersection: function (a, b, opts) {
    return __withSnapOpts({ snap: "intersection", of: [__refId(a), __refId(b)] }, opts);
  },
  center: function (target, opts) {
    return __withSnapOpts({ snap: "center", of: __refId(target) }, opts);
  },
  quadrant: function (target, index, opts) {
    return __withSnapOpts({ snap: "quadrant", of: __refId(target), index: index }, opts);
  },
  tangent: function (target, baseOrOpts, opts) {
    const o =
      Array.isArray(baseOrOpts) || __isSnapExpr(baseOrOpts)
        ? Object.assign({}, opts || {}, { base: baseOrOpts })
        : baseOrOpts;
    return __withSnapOpts({ snap: "tangent", of: __refId(target) }, o);
  },
  perpendicular: function (target, baseOrOpts, opts) {
    const o =
      Array.isArray(baseOrOpts) || __isSnapExpr(baseOrOpts)
        ? Object.assign({}, opts || {}, { base: baseOrOpts })
        : baseOrOpts;
    return __withSnapOpts({ snap: "perpendicular", of: __refId(target) }, o);
  },
  nearest: function (target, near, opts) {
    return __withSnapOpts(
      { snap: "nearest", of: __refId(target), near: __checkPt(near, "snap.near") },
      opts
    );
  },
  vertex: function (target, index, opts) {
    return __withSnapOpts({ snap: "vertex", of: __refId(target), index: index }, opts);
  },
};

class EntityRef {
  constructor(id, type) {
    this.id = String(id);
    this.type = String(type || "entity");
  }
  start(offset) {
    return snap.endpoint(this, offset !== undefined ? { end: "start", offset: offset } : { end: "start" });
  }
  end(offset) {
    return snap.endpoint(this, offset !== undefined ? { end: "end", offset: offset } : { end: "end" });
  }
  mid(index, offset) {
    const o = {};
    if (__isFiniteNum(index)) o.index = index;
    if (offset !== undefined) o.offset = offset;
    return snap.midpoint(this, o);
  }
  center(offset) {
    return snap.center(this, offset !== undefined ? { offset: offset } : undefined);
  }
  quadrant(index, offset) {
    return snap.quadrant(this, index, offset !== undefined ? { offset: offset } : undefined);
  }
  // A request that makes several objects, such as a center mark, names object N `id.N`.
  part(index) {
    if (!Number.isInteger(index) || index < 0) {
      throw new CoachError("COACH_INVALID_REF", "part(index) expects a non-negative integer index", {
        actual: index,
        expected: "integer >= 0",
      });
    }
    return new EntityRef(this.id + "." + index, "entity");
  }
}

function __checkPos(v, label) {
  if (!__isFiniteNum(v) || v <= 0) {
    throw new CoachError("COACH_INVALID_DIMENSION", label + " must be a positive finite number", {
      actual: v,
      expected: "> 0",
      how_to_fix: "Provide a strictly positive finite value for " + label + ".",
    });
  }
  return v;
}

function __arrayCount(count, label) {
  if (!Number.isInteger(count) || count <= 0) {
    throw new CoachError("COACH_INVALID_COUNT", label + " must be a positive integer", {
      actual: count,
      expected: "integer >= 1",
    });
  }
  return count;
}

function polarPoints(count, radius, opts) {
  __checkKeys("polarPoints", opts, ["center", "startDeg", "stepDeg"]);
  const o = opts || {};
  const n = __arrayCount(count, "polarArray count");
  __checkPos(radius, "radius");
  const center = o.center === undefined ? [0, 0] : o.center;
  // These coordinates are consumed immediately, before the writer can resolve snaps.
  if (!Array.isArray(center) || !__isFiniteNum(center[0]) || !__isFiniteNum(center[1])) {
    throw new CoachError("COACH_INVALID_POINT", "polarArray center must be a finite [x, y] pair");
  }
  const startDeg = o.startDeg === undefined ? 0 : o.startDeg;
  const stepDeg = o.stepDeg === undefined ? 360 / n : o.stepDeg;
  if (!__isFiniteNum(startDeg) || !__isFiniteNum(stepDeg)) {
    throw new CoachError("COACH_INVALID_ANGLE", "polarArray startDeg and stepDeg must be finite numbers");
  }
  const pts = [];
  for (let i = 0; i < n; i++) {
    const angleDeg = startDeg + i * stepDeg;
    const rad = (angleDeg * Math.PI) / 180;
    const x = center[0] + radius * Math.cos(rad);
    const y = center[1] + radius * Math.sin(rad);
    if (!__isFiniteNum(x) || !__isFiniteNum(y)) {
      throw new CoachError("COACH_INVALID_POINT", "polarArray produced non-finite coordinates");
    }
    pts.push({ index: i, x: x, y: y, angleDeg: angleDeg });
  }
  return pts;
}

function axisGrid(opts) {
  const o = opts || {};
  const origin = o.origin ? __checkPt(o.origin, "origin") : [0, 0];
  const xSpans = Array.isArray(o.xSpans) ? o.xSpans : [];
  const ySpans = Array.isArray(o.ySpans) ? o.ySpans : [];
  const overhang = __isFiniteNum(o.overhang) ? o.overhang : 0;
  const xs = [origin[0]];
  for (let i = 0; i < xSpans.length; i++) {
    __checkPos(xSpans[i], "xSpans[" + i + "]");
    xs.push(xs[xs.length - 1] + xSpans[i]);
  }
  const ys = [origin[1]];
  for (let j = 0; j < ySpans.length; j++) {
    __checkPos(ySpans[j], "ySpans[" + j + "]");
    ys.push(ys[ys.length - 1] + ySpans[j]);
  }
  const intersections = [];
  for (let j = 0; j < ys.length; j++) {
    for (let i = 0; i < xs.length; i++) {
      intersections.push([xs[i], ys[j]]);
    }
  }
  const minX = xs[0];
  const maxX = xs[xs.length - 1];
  const minY = ys[0];
  const maxY = ys[ys.length - 1];
  return {
    xs: xs,
    ys: ys,
    intersections: intersections,
    spansX: xSpans.slice(),
    spansY: ySpans.slice(),
    drawAxes: function (doc, drawOpts) {
      const dOpts = drawOpts || {};
      const layer = dOpts.layer || "AXIS";
      const ov = __isFiniteNum(dOpts.overhang) ? dOpts.overhang : overhang;
      for (let i = 0; i < xs.length; i++) {
        doc.line(xs[i], minY - ov, xs[i], maxY + ov, { layer: layer });
      }
      for (let j = 0; j < ys.length; j++) {
        doc.line(minX - ov, ys[j], maxX + ov, ys[j], { layer: layer });
      }
      return doc;
    },
    drawDimensions: function (doc, dimOpts) {
      const dOpts = dimOpts || {};
      const layer = dOpts.layer || "DIM";
      const minXSpan = xSpans.length > 0 ? Math.min.apply(null, xSpans) : 1;
      const minYSpan = ySpans.length > 0 ? Math.min.apply(null, ySpans) : 1;
      const baseSpan = Math.max(1e-6, Math.min(minXSpan, minYSpan));
      const offset = __isFiniteNum(dOpts.offset) ? dOpts.offset : baseSpan * 0.15;
      const xOff = __isFiniteNum(dOpts.xOffset) ? dOpts.xOffset : -Math.abs(offset);
      const yOff = __isFiniteNum(dOpts.yOffset) ? dOpts.yOffset : -Math.abs(offset);
      for (let i = 0; i + 1 < xs.length; i++) {
        doc.linearDim([xs[i], minY], [xs[i + 1], minY], {
          layer: layer,
          axis: "x",
          offset: xOff,
        });
      }
      for (let j = 0; j + 1 < ys.length; j++) {
        doc.linearDim([minX, ys[j]], [minX, ys[j + 1]], {
          layer: layer,
          axis: "y",
          offset: yOff,
        });
      }
      return doc;
    },
  };
}

function offsetPolygon(points, delta, opts) {
  if (!Array.isArray(points) || points.length < 2) {
    throw new CoachError("COACH_INVALID_POLYLINE", "offsetPolygon requires at least 2 points", {
      actual: points ? points.length : 0,
      expected: ">= 2",
    });
  }
  const clean = points.map(function (p, idx) {
    return __checkPt(p, "points[" + idx + "]");
  });
  if (!__isFiniteNum(delta)) {
    throw new CoachError("COACH_INVALID_OFFSET", "offset delta must be finite", { actual: delta });
  }
  const o = opts || {};
  const nativeOpts = { closed: o.closed !== undefined ? !!o.closed : true };
  if (o.join !== undefined) nativeOpts.join = o.join;
  if (__isFiniteNum(o.miter_limit)) nativeOpts.miter_limit = o.miter_limit;
  if (__isFiniteNum(o.miterLimit)) nativeOpts.miter_limit = o.miterLimit;
  if (__isFiniteNum(o.round_step_deg)) nativeOpts.round_step_deg = o.round_step_deg;
  if (__isFiniteNum(o.roundStepDeg)) nativeOpts.round_step_deg = o.roundStepDeg;
  return __native.offsetPolygon(clean, delta, nativeOpts);
}

function booleanPolygons(op, subject, clip) {
  if (typeof op !== "string" || !op.trim()) {
    throw new CoachError(
      "COACH_INVALID_BOOLEAN_OP",
      "booleanPolygons requires op in union|difference|intersection|xor",
      { actual: op }
    );
  }
  return __native.booleanPolygons(op, subject, clip);
}

function place(region, obstacles, opts) {
  const maxPlaceVertices = 65536;
  const maxPlaceHoles = 256;
  const maxPlaceCandidates = 65536;
  function invalid(reason) {
    throw new CoachError("COACH_INVALID_PLACEMENT", "cad.place " + reason);
  }
  if (arguments.length !== 3 || !Array.isArray(obstacles) || !opts || typeof opts !== "object" || Array.isArray(opts)) {
    invalid("requires a region, an array of obstacles and an options object");
  }
  __checkKeys("cad.place", opts, ["minSpacing", "mode", "margin", "count"]);
  const minSpacing = opts.minSpacing;
  const mode = opts.mode === undefined ? "grid" : opts.mode;
  const margin = opts.margin === undefined ? 0 : opts.margin;
  const count = opts.count;
  if (!__isFiniteNum(minSpacing) || minSpacing <= 0) invalid("minSpacing must be finite and positive");
  if (mode !== "grid" && mode !== "boundary") invalid("mode must be grid or boundary");
  if (!__isFiniteNum(margin) || margin < 0 || margin > 1e11) invalid("margin must be between 0 and 1e11");
  const options = { minSpacing, mode, margin };
  if (count !== undefined) {
    if (!Number.isInteger(count) || count < 1 || count > maxPlaceCandidates) {
      invalid("count must be an integer from 1 to " + maxPlaceCandidates);
    }
    options.count = count;
  }

  // Check the whole budget before expanding shared rings into numeric pairs.
  const pending = [];
  let remaining = maxPlaceVertices;
  let remainingHoles = maxPlaceHoles;
  function ring(points) {
    const n = Array.isArray(points) ? points.length : 0;
    if (!Number.isInteger(n) || n < 3) invalid("rings require at least three points");
    if (n > remaining) invalid("accepts up to " + maxPlaceVertices + " vertices in total");
    remaining -= n;
    const clean = [];
    pending.push({ points, n, clean });
    return clean;
  }
  function polygon(value) {
    if (Array.isArray(value)) {
      if (value.length === 4 && typeof value[0] === "number") {
        const left = value[0], bottom = value[1], right = value[2], top = value[3];
        const exterior = ring([[left, bottom], [right, bottom], [right, top], [left, top]]);
        if (!Number.isFinite(left) || !Number.isFinite(bottom) || !Number.isFinite(right) || !Number.isFinite(top)) {
          invalid("box coordinates must be finite");
        }
        if (left >= right || bottom >= top) invalid("expected xmin < xmax and ymin < ymax");
        return { exterior };
      }
      return { exterior: ring(value) };
    }
    if (!value || typeof value !== "object") invalid("expected a box, ring or polygon");
    __checkKeys("cad.place polygon", value, ["exterior", "holes"]);
    const exterior = ring(value.exterior);
    const holes = [];
    const input = value.holes;
    if (input !== undefined) {
      if (!Array.isArray(input)) invalid("holes must be an array of rings");
      const n = input.length;
      if (!Number.isInteger(n) || n < 0 || n > remainingHoles) invalid("accepts up to " + maxPlaceHoles + " holes in total");
      remainingHoles -= n;
      if (n * 3 > remaining) invalid("too many holes for the vertex limit");
      for (let i = 0; i < n; i++) holes.push(ring(input[i]));
    }
    return { exterior, holes };
  }
  const area = polygon(region);
  const obstacleCount = obstacles.length;
  if (!Number.isInteger(obstacleCount) || obstacleCount < 0 || obstacleCount * 3 > remaining) {
    invalid("invalid obstacle count for the vertex limit");
  }
  const blocked = [];
  for (let i = 0; i < obstacleCount; i++) blocked.push(polygon(obstacles[i]));
  for (let j = 0; j < pending.length; j++) {
    const points = pending[j].points, n = pending[j].n, clean = pending[j].clean;
    for (let i = 0; i < n; i++) {
      const p = points[i];
      if (!Array.isArray(p) || p.length !== 2) invalid("expected an [x, y] pair");
      const x = p[0], y = p[1];
      if (!Number.isFinite(x) || !Number.isFinite(y)) invalid("coordinates must be finite");
      clean.push([x, y]);
    }
  }
  return __native.place(area, blocked, options);
}

function match(costMatrix) {
  if (arguments.length !== 1 || !Array.isArray(costMatrix)) {
    throw new CoachError("COACH_INVALID_COST_MATRIX", "cad.match requires exactly one array of cost rows");
  }
  // Check the kernel limit before repeated row references expand into JSON.
  const maxMatchCells = 65536;
  const rows = costMatrix.length;
  const width = rows && Array.isArray(costMatrix[0]) ? costMatrix[0].length : 0;
  if (rows > maxMatchCells || rows * width > maxMatchCells) {
    throw new CoachError("COACH_INVALID_COST_MATRIX", "cad.match accepts up to " + maxMatchCells + " rows and cells");
  }
  for (let i = 0; i < rows; i++) {
    const row = costMatrix[i];
    if (!Array.isArray(row) || row.length !== width) {
      throw new CoachError("COACH_INVALID_COST_MATRIX", "costMatrix[" + i + "] must be an array of length " + width);
    }
    // An indexed loop also visits holes in sparse arrays.
    for (let j = 0; j < width; j++) {
      const cost = row[j];
      if (!Number.isFinite(cost) || cost < 0) {
        throw new CoachError("COACH_INVALID_COST_MATRIX", "costMatrix[" + i + "][" + j + "] must be a finite nonnegative number");
      }
    }
  }
  return __native.match(costMatrix);
}

function layoutLabels(labels, obstacles, opts) {
  if (!Array.isArray(labels)) {
    throw new CoachError("COACH_INVALID_LABELS", "layoutLabels requires a labels array");
  }
  return __native.layoutLabels(labels, obstacles || [], opts || {});
}

function exportXlsx(outPath, spec) {
  if (typeof outPath !== "string" || !outPath.trim()) {
    throw new CoachError("COACH_INVALID_OPTIONS", "exportXlsx(outPath, spec) requires a non-empty .xlsx path");
  }
  if (!spec || typeof spec !== "object" || Array.isArray(spec)) {
    throw new CoachError("COACH_INVALID_OPTIONS", "exportXlsx(outPath, spec) requires a workbook spec object");
  }
  return __native.exportXlsx(outPath, spec);
}

const __DRAWING_CHUNK_SIZE = 2048;

/** Drawings in the order of their last save. Some can have changes since then. */
let __savedDrawings = [];

/**
 * Release saved drawings without changes, oldest first, while the native session limits require it.
 * `justSaved` is the last in the list and stays. Without it, there must be room for one more drawing.
 */
function __makeRoom(justSaved) {
  while (__savedDrawings.length > 0 && __savedDrawings[0] !== justSaved) {
    const usage = __native.drawingUsage();
    if (!usage.too_many_objects && (justSaved || !usage.too_many_open)) return;
    // A drawing with changes is only taken off the list. It comes back with its next save.
    const oldest = __savedDrawings.shift();
    if (oldest._isSaved()) oldest._retire("released");
  }
}

function __appendTextStyle(list, name, opts) {
  if (typeof name !== "string" || !name.trim()) {
    throw new CoachError("COACH_INVALID_STYLE", "textStyle name must be a non-empty string");
  }
  const o = opts || {};
  __checkKeys("textStyle", opts, ["font_file", "bigfont_file", "big_font_file", "width_factor"]);
  const spec = { name: name };
  if (typeof o.font_file === "string") spec.font_file = o.font_file;
  if (typeof o.bigfont_file === "string") spec.bigfont_file = o.bigfont_file;
  if (typeof o.big_font_file === "string") spec.bigfont_file = o.big_font_file;
  if (__isFiniteNum(o.width_factor)) spec.width_factor = o.width_factor;
  list.push(spec);
}

// A TEXT's own width factor, oblique angle and mirroring (DXF 41 / 51 / 71).
function __textFormat(ent, o) {
  if (o.width_factor !== undefined) {
    if (!__isFiniteNum(o.width_factor) || o.width_factor <= 0 || o.width_factor > 100) {
      throw new CoachError("COACH_INVALID_TEXT_FORMAT", "text width_factor must be a finite number in (0, 100]", { actual: o.width_factor });
    }
    ent.width_factor = o.width_factor;
  }
  if (o.oblique_deg !== undefined) {
    if (!__isFiniteNum(o.oblique_deg) || Math.abs(o.oblique_deg) > 85) {
      throw new CoachError("COACH_INVALID_TEXT_FORMAT", "text oblique_deg must be a finite number in [-85, 85]", { actual: o.oblique_deg });
    }
    ent.oblique_deg = o.oblique_deg;
  }
  for (const key of ["backward", "upside_down"]) {
    if (o[key] === undefined) continue;
    if (typeof o[key] !== "boolean") {
      throw new CoachError("COACH_INVALID_TEXT_FORMAT", `text ${key} must be true or false`, { actual: o[key] });
    }
    if (o[key]) ent[key] = true;
  }
}
// The nine MTEXT attachment points (DXF 71 order) that mtext({ attach }) takes.
const __MTEXT_ATTACH = [
  "top_left", "top_center", "top_right",
  "middle_left", "middle_center", "middle_right",
  "bottom_left", "bottom_center", "bottom_right",
];

class Drawing {
  constructor(opts) {
    __checkKeys("Drawing", opts, [
      "units", "version", "dwg_version", "max_entities", "max_geometry_budget",
      "font_file", "bigfont_file", "big_font_file", "dimension_height",
      "point_display_mode", "point_display_size", "wipeout_frame", "_collector",
    ]);
    const o = opts || {};
    if (o.max_entities !== undefined && o.max_entities !== null) {
      if (!__isFiniteNum(o.max_entities) || !Number.isInteger(o.max_entities) || o.max_entities <= 0 || o.max_entities > 500000) {
        throw new CoachError("COACH_INVALID_OPTIONS", "Drawing.max_entities must be an integer in 1..=500000", {
          actual: o.max_entities,
          allowed: "1..=500000",
        });
      }
    }
    if (o.max_geometry_budget !== undefined && o.max_geometry_budget !== null) {
      if (!__isFiniteNum(o.max_geometry_budget) || !Number.isInteger(o.max_geometry_budget) || o.max_geometry_budget <= 0 || o.max_geometry_budget > 5000000) {
        throw new CoachError("COACH_INVALID_OPTIONS", "Drawing.max_geometry_budget must be an integer in 1..=5000000", {
          actual: o.max_geometry_budget,
          allowed: "1..=5000000",
        });
      }
    }
    this.units = o.units || "mm";
    this.version = typeof o.version === "string"
      ? o.version
      : (typeof o.dwg_version === "string" ? o.dwg_version : undefined);
    this._opts = o;
    this._collector = o._collector === true;
    this._layers = {};
    this._clearQueues();
    this._nextRefId = 1;
    // Monotonic declaration slots ("e" in entities, "o" in operations) kept across chunk
    // drains and saves so numeric continue_from/baseline_from references never drift when
    // later plain entities shift the operations base index (#1350).
    this._declSlots = [];
    this._totalEntities = 0;
    this._totalOps = 0;
    // Set by the first fillet, trim, mirror, offset or other edit, and kept across saves.
    this._editsQueued = false;
    this._session = null;
    // "draft": all content is in the queues. "streamed": some of it is in the native session.
    // "saved": a file was written. "closed" and "released" are final.
    this._state = "draft";
    // The native session changed after the last save.
    this._changed = true;
  }

  /** A queue is always replaced, never emptied, so code that holds the old array is not affected. */
  _clearQueues() {
    this._layerOrder = [];
    this._blocks = [];
    this._entities = [];
    this._operations = [];
    this._entityLines = [];
    this._operationLines = [];
    this._linetypes = [];
    this._dimensionStyles = [];
    this._textStyles = [];
    this._layouts = [];
  }

  _isSaved() {
    return !this._changed && [
      this._layerOrder, this._blocks, this._entities, this._operations,
      this._linetypes, this._dimensionStyles, this._textStyles, this._layouts,
    ].every(function (queue) { return queue.length === 0; });
  }

  _assertUsable() {
    if (this._state === "closed") {
      throw new CoachError("COACH_DRAWING_CLOSED", "this Drawing is closed; create a new cad.Drawing");
    }
    if (this._state === "released") {
      throw new CoachError(
        "COACH_DRAWING_RELEASED",
        "this Drawing was saved and then released to make room for other drawings; its saved files are complete. To change it, edit a saved file or draw it again in a new cad.Drawing"
      );
    }
  }

  /** Content went to the native session. */
  _moved() {
    if (this._state === "draft") this._state = "streamed";
    this._changed = true;
  }

  /** Close for good and free the memory. */
  _retire(state) {
    const self = this;
    const sess = this._session;
    this._state = state;
    this._session = null;
    this._clearQueues();
    // The queue itself refuses new objects, so drawing needs no check for each object.
    this._entities = { push: function () { self._assertUsable(); } };
    __savedDrawings = __savedDrawings.filter(function (d) { return d !== self; });
    return sess ? sess.close() : { ok: true, closed: false };
  }

  _allocRefId() {
    const id = "e_" + this._nextRefId;
    this._nextRefId += 1;
    return id;
  }

  _ensureSession() {
    if (!this._session) {
      const cfg = { units: this.units };
      if (typeof this.version === "string" && this.version.length > 0) cfg.version = this.version;
      if (__isFiniteNum(this._opts.max_entities)) cfg.max_entities = this._opts.max_entities;
      if (__isFiniteNum(this._opts.max_geometry_budget)) {
        cfg.max_geometry_budget = this._opts.max_geometry_budget;
      }
      if (typeof this._opts.font_file === "string") cfg.font_file = this._opts.font_file;
      if (typeof this._opts.bigfont_file === "string") cfg.bigfont_file = this._opts.bigfont_file;
      if (typeof this._opts.big_font_file === "string") {
        cfg.big_font_file = this._opts.big_font_file;
      }
      if (__isFiniteNum(this._opts.dimension_height)) {
        cfg.dimension_height = this._opts.dimension_height;
      }
      if (__isFiniteNum(this._opts.point_display_mode)) {
        cfg.point_display_mode = this._opts.point_display_mode;
      }
      if (__isFiniteNum(this._opts.point_display_size)) {
        cfg.point_display_size = this._opts.point_display_size;
      }
      if (__isFiniteNum(this._opts.wipeout_frame)) cfg.wipeout_frame = this._opts.wipeout_frame;
      __makeRoom(null);
      this._session = __native.drawingCreate(cfg);
    }
    return this._session;
  }

  _drainConfig(sess, queue, key) {
    if (this[queue].length === 0) return;
    const cfg = {};
    cfg[key] = this[queue];
    sess.configure(cfg);
    this[queue] = [];
    this._moved();
  }

  _drainEach(queue, send) {
    const items = this[queue];
    let sent = 0;
    try {
      while (sent < items.length) {
        send(items[sent]);
        sent += 1;
      }
    } finally {
      if (sent > 0) {
        this[queue] = items.slice(sent);
        this._moved();
      }
    }
  }

  /** Send the queued content. After an error, only what was not accepted stays in the queues. */
  _drain(sess) {
    const layers = this._layers;
    this._drainConfig(sess, "_linetypes", "linetypes");
    this._drainConfig(sess, "_dimensionStyles", "dimension_styles");
    this._drainConfig(sess, "_textStyles", "text_styles");
    this._drainConfig(sess, "_layouts", "layouts");
    this._drainEach("_layerOrder", function (name) { sess.defineLayer(layers[name]); });
    this._drainEach("_blocks", function (block) { sess.defineBlock(block); });
    if (this._entities.length === 0) return;
    const before = sess.stats().entity_count;
    try {
      sess.pushChunk(this._entities, this._entityLines);
    } finally {
      const accepted = sess.stats().entity_count - before;
      if (accepted > 0) {
        this._entities = this._entities.slice(accepted);
        this._entityLines = this._entityLines.slice(accepted);
        this._moved();
      }
    }
  }

  _flushChunk() {
    if (this._entities.length > 0) this._drain(this._ensureSession());
  }

  /** Send the queued operations. The session takes all of them or none. */
  _drainOps(sess) {
    if (this._operations.length === 0) return;
    sess.pushOps(this._operations, this._operationLines);
    this._operations = [];
    this._operationLines = [];
    this._moved();
  }

  _rewriteDeclRefs(obj) {
    for (const [idxKey, opKey] of [["continue_from", "continue_from_op"], ["baseline_from", "baseline_from_op"]]) {
      const val = obj[idxKey];
      if (typeof val !== "number" || !Number.isInteger(val) || val < 0) continue;
      const slot = this._declSlots[val];
      if (!slot) continue;
      if (slot[0] === "e") {
        obj[idxKey] = slot[1];
      } else {
        delete obj[idxKey];
        obj[opKey] = slot[1];
      }
    }
    return obj;
  }

  /** Operations stream like objects: a long script keeps at most one chunk of them in the VM. */
  _queueOp(op) {
    this._rewriteDeclRefs(op);
    this._declSlots.push(["o", this._totalOps++]);
    this._operations.push(op);
    this._operationLines.push(__native.sourceLine());
    if (!this._collector && this._operations.length >= __DRAWING_CHUNK_SIZE) {
      this._drainOps(this._ensureSession());
    }
  }

  _pushEntity(ent) {
    // Edits run as operations after all queued objects. An object that reads others and comes
    // after an edit goes in the operations too, so it sees the geometry the script has made by
    // then: a dimension of a trimmed wall measures the trimmed wall, and the product of a mirror
    // can be measured by its id. Like the edits, such an object is drawn after every plain
    // object, also one written after it: a solid fill here covers a later line. A collector (a
    // block builder, a single add) keeps no edits, so its objects always stay with its entities.
    if (!this._collector && this._editsQueued && __readsOtherObjects(ent)) {
      this._assertUsable();
      this._queueOp(Object.assign({ op: "add" }, ent));
      return;
    }
    this._rewriteDeclRefs(ent);
    this._declSlots.push(["e", this._totalEntities++]);
    this._entities.push(ent);
    this._entityLines.push(__native.sourceLine());
    if (!this._collector && this._entities.length >= __DRAWING_CHUNK_SIZE) {
      this._flushChunk();
    }
  }

  _ensureLayer(name) {
    if (!name || name === "0") return;
    if (!this._layers[name]) {
      this._layers[name] = { name: name, color: 7 };
      this._layerOrder.push(name);
    }
  }

  _applyCommon(ent, opts) {
    if (!opts) return ent;
    if (opts.lineweight !== undefined) __native.checkLineweight(opts.lineweight, false);
    if (opts.layer !== undefined) {
      if (typeof opts.layer === "string" && opts.layer.length > 0) {
        this._ensureLayer(opts.layer);
        ent.layer = opts.layer;
      } else {
        throw new CoachError("COACH_INVALID_LAYER", "layer must be a non-empty string", { actual: opts.layer });
      }
    }
    if (opts.color !== undefined) ent.color = __checkColor(opts.color, "color");
    if (opts.linetype !== undefined) ent.linetype = opts.linetype;
    if (opts.lineweight !== undefined) ent.lineweight = opts.lineweight;
    if (opts.transparency !== undefined) ent.transparency = opts.transparency;
    if (opts.linetype_scale !== undefined) {
      if (!__isFiniteNum(opts.linetype_scale) || opts.linetype_scale <= 0) {
        throw new CoachError("COACH_INVALID_LINETYPE_SCALE", "linetype_scale must be a finite number > 0", { actual: opts.linetype_scale });
      }
      ent.linetype_scale = opts.linetype_scale;
    }
    if (opts.id !== undefined) ent.id = opts.id;
    return ent;
  }

  layer(name, opts) {
    this._assertUsable();
    const spec = __layerSpec(name, opts, this._layers[name]);
    if (this._layerOrder.indexOf(name) === -1) {
      this._layerOrder.push(name);
    }
    this._layers[name] = spec;
    return this;
  }

  linetype(name, pattern, opts) {
    this._assertUsable();
    if (typeof name !== "string" || !name.trim()) {
      throw new CoachError("COACH_INVALID_LINETYPE", "linetype name must be a non-empty string");
    }
    if (!Array.isArray(pattern) || pattern.length === 0) {
      throw new CoachError("COACH_INVALID_LINETYPE", "linetype pattern must be a non-empty number array");
    }
    const o = opts || {};
    __checkKeys("linetype", opts, ["description"]);
    const spec = { name: name, pattern: pattern };
    if (typeof o.description === "string") spec.description = o.description;
    this._linetypes.push(spec);
    return this;
  }

  dimStyle(name, opts) {
    this._assertUsable();
    if (typeof name !== "string" || !name.trim()) {
      throw new CoachError("COACH_INVALID_STYLE", "dimStyle name must be a non-empty string");
    }
    const o = opts || {};
    __checkKeys("dimStyle", opts, ["based_on", "scale", "text_height", "arrow_size", "arrow_type", "extension_offset", "extension_length", "text_gap", "decimals"]);
    const spec = { name: name };
    if (typeof o.based_on === "string" && o.based_on.trim()) spec.based_on = o.based_on;
    if (o.scale !== undefined) spec.scale = __checkPos(o.scale, "dimStyle.scale");
    if (o.text_height !== undefined || !spec.based_on) {
      spec.text_height = __checkPos(o.text_height, "dimStyle.text_height");
    }
    if (__isFiniteNum(o.arrow_size)) spec.arrow_size = o.arrow_size;
    if (typeof o.arrow_type === "string") spec.arrow_type = o.arrow_type;
    if (__isFiniteNum(o.extension_offset)) spec.extension_offset = o.extension_offset;
    if (__isFiniteNum(o.extension_length)) spec.extension_length = o.extension_length;
    if (__isFiniteNum(o.text_gap)) spec.text_gap = o.text_gap;
    if (__isFiniteNum(o.decimals)) spec.decimals = Math.floor(o.decimals);
    this._dimensionStyles.push(spec);
    return this;
  }

  textStyle(name, opts) {
    this._assertUsable();
    __appendTextStyle(this._textStyles, name, opts);
    return this;
  }

  layout(name, paperMm, viewports, opts) {
    this._assertUsable();
    if (typeof name !== "string" || !name.trim()) {
      throw new CoachError("COACH_INVALID_LAYOUT", "layout name must be a non-empty string");
    }
    const o = opts || {};
    __checkKeys("layout", opts, ["plot_lineweights", "plot_scale", "plot_style", "plot_offset_mm"]);
    const spec = {
      name: name,
      paper_mm: __checkPt(paperMm, "layout.paperMm"),
      viewports: Array.isArray(viewports) ? viewports : [],
    };
    if (typeof o.plot_lineweights === "boolean") spec.plot_lineweights = o.plot_lineweights;
    if (typeof o.plot_scale === "string") spec.plot_scale = o.plot_scale;
    if (typeof o.plot_style === "string") spec.plot_style = o.plot_style;
    if (Array.isArray(o.plot_offset_mm)) spec.plot_offset_mm = __checkPt(o.plot_offset_mm, "layout.plot_offset_mm");
    this._layouts.push(spec);
    return this;
  }

  line(x1, y1, x2, y2, opts) {
    if (
      typeof x1 === "number" &&
      typeof y1 === "number" &&
      typeof x2 === "number" &&
      typeof y2 === "number"
    ) {
      if (x1 - x1 !== 0 || y1 - y1 !== 0 || x2 - x2 !== 0 || y2 - y2 !== 0) {
        throw new CoachError("COACH_INVALID_POINT", "line coordinates must be finite numbers");
      }
      __checkKeys("line", opts, __COMMON_OPT_KEYS);
      const ent = { type: "line", from: [x1, y1], to: [x2, y2] };
      if (opts) this._applyCommon(ent, opts);
      this._entities.push(ent);
      this._entityLines.push(__native.sourceLine());
      if (!this._collector && this._entities.length >= __DRAWING_CHUNK_SIZE) {
        this._flushChunk();
      }
      return this;
    }
    let fromPt;
    let toPt;
    let o;
    if (Array.isArray(x1) || __isSnapExpr(x1)) {
      fromPt = __checkPt(x1, "line.from");
      toPt = __checkPt(y1, "line.to");
      o = x2;
      __checkKeys("line", o, __COMMON_OPT_KEYS);
    } else if (x1 && typeof x1 === "object") {
      fromPt = __checkPt(x1.from, "line.from");
      toPt = __checkPt(x1.to, "line.to");
      __checkKeys("line", x1, ["from", "to"].concat(__COMMON_OPT_KEYS));
      o = x1;
    } else {
      fromPt = __checkPt([x1, y1], "line.from");
      toPt = __checkPt([x2, y2], "line.to");
      o = opts;
      __checkKeys("line", o, __COMMON_OPT_KEYS);
    }
    this._pushEntity(this._applyCommon({ type: "line", from: fromPt, to: toPt }, o));
    return this;
  }

  circle(cx, cy, r, opts) {
    let center;
    let radius;
    let o;
    if (Array.isArray(cx) || __isSnapExpr(cx)) {
      center = __checkPt(cx, "circle.center");
      radius = __checkPos(cy, "circle.radius");
      o = r;
      __checkKeys("circle", o, __COMMON_OPT_KEYS);
    } else if (cx && typeof cx === "object") {
      center = __checkPt(cx.center, "circle.center");
      radius = __checkPos(cx.radius, "circle.radius");
      __checkKeys("circle", cx, ["center", "radius"].concat(__COMMON_OPT_KEYS));
      o = cx;
    } else {
      center = __checkPt([cx, cy], "circle.center");
      radius = __checkPos(r, "circle.radius");
      o = opts;
      __checkKeys("circle", o, __COMMON_OPT_KEYS);
    }
    this._pushEntity(this._applyCommon({ type: "circle", center: center, radius: radius }, o));
    return this;
  }

  arc(cx, cy, r, startDeg, endDeg, opts) {
    let center;
    let radius;
    let sDeg;
    let eDeg;
    let o;
    if (Array.isArray(cx) || __isSnapExpr(cx)) {
      center = __checkPt(cx, "arc.center");
      radius = __checkPos(cy, "arc.radius");
      sDeg = r;
      eDeg = startDeg;
      o = endDeg;
    } else {
      center = __checkPt([cx, cy], "arc.center");
      radius = __checkPos(r, "arc.radius");
      sDeg = startDeg;
      eDeg = endDeg;
      o = opts;
    }
    __checkKeys("arc", o, __COMMON_OPT_KEYS);
    if (!__isFiniteNum(sDeg) || !__isFiniteNum(eDeg)) {
      throw new CoachError("COACH_INVALID_ARC", "arc startDeg and endDeg must be finite numbers");
    }
    this._pushEntity(
      this._applyCommon(
        { type: "arc", center: center, radius: radius, start_deg: sDeg, end_deg: eDeg },
        o
      )
    );
    return this;
  }

  rect(x, y, w, h, opts) {
    __checkPt([x, y], "rect origin");
    __checkPos(w, "rect width");
    __checkPos(h, "rect height");
    const pts = [
      [x, y],
      [x + w, y],
      [x + w, y + h],
      [x, y + h],
    ];
    return this.polyline(pts, Object.assign({}, opts || {}, { closed: true }));
  }

  centeredRect(cx, cy, w, h, opts) {
    __checkPt([cx, cy], "centeredRect center");
    __checkPos(w, "centeredRect width");
    __checkPos(h, "centeredRect height");
    return this.rect(cx - w / 2, cy - h / 2, w, h, opts);
  }

  offsetRect(x, y, w, h, delta, opts) {
    __checkPt([x, y], "offsetRect origin");
    __checkPos(w, "offsetRect width");
    __checkPos(h, "offsetRect height");
    if (!__isFiniteNum(delta)) {
      throw new CoachError("COACH_INVALID_OFFSET", "offsetRect delta must be finite");
    }
    const nw = w + 2 * delta;
    const nh = h + 2 * delta;
    if (nw <= 0 || nh <= 0) {
      throw new CoachError(
        "COACH_DEGENERATE_OFFSET",
        "offsetRect collapsed to non-positive dimensions",
        { actual: [nw, nh], expected: "[>0, >0]" }
      );
    }
    return this.rect(x - delta, y - delta, nw, nh, opts);
  }

  polyline(points, opts) {
    const o = opts || {};
    __checkKeys("polyline", opts, ["closed", "bulges", "width", "widths"].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(points) || points.length < 2) {
      throw new CoachError("COACH_INVALID_POLYLINE", "polyline requires at least 2 points", {
        actual: points ? points.length : 0,
        expected: ">= 2",
      });
    }
    const clean = points.map(function (p, i) {
      return __checkPt(p, "polyline.points[" + i + "]");
    });
    const ent = { type: "polyline", points: clean, closed: !!o.closed };
    if (Array.isArray(o.bulges)) ent.bulges = o.bulges;
    __polylineWidths(ent, o, clean.length);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  offsetPolyline(points, delta, opts) {
    const o = opts || {};
    __checkKeys("offsetPolyline", opts, ["closed", "join", "miter_limit", "round_step_deg", "draw"].concat(__COMMON_OPT_KEYS));
    const closed = o.closed !== undefined ? !!o.closed : true;
    const res = offsetPolygon(points, delta, Object.assign({}, o, { closed: closed }));
    const drawOpts = __commonOptsOnly(o, { closed: closed });
    for (let i = 0; i < res.contours.length; i++) {
      this.polyline(res.contours[i], drawOpts);
    }
    return this;
  }

  offsetPolygon(points, delta, opts) {
    const o = opts || {};
    __checkKeys("offsetPolygon", opts, ["closed", "join", "miter_limit", "round_step_deg", "draw"].concat(__COMMON_OPT_KEYS));
    const closed = o.closed !== undefined ? !!o.closed : true;
    const res = offsetPolygon(points, delta, Object.assign({}, o, { closed: closed }));
    if (o.draw !== false) {
      const drawOpts = __commonOptsOnly(o, { closed: closed });
      for (let i = 0; i < res.contours.length; i++) {
        this.polyline(res.contours[i], drawOpts);
      }
    }
    return res;
  }

  booleanPolygons(op, subject, clip, opts) {
    const o = opts || {};
    __checkKeys("booleanPolygons", opts, ["draw"].concat(__COMMON_OPT_KEYS));
    const res = booleanPolygons(op, subject, clip);
    if (o.draw !== false && (o.draw === true || o.layer !== undefined || o.color !== undefined)) {
      const drawOpts = __commonOptsOnly(o, { closed: true });
      for (let i = 0; i < res.polygons.length; i++) {
        const poly = res.polygons[i];
        this.polyline(poly.exterior, drawOpts);
        for (let h = 0; h < poly.holes.length; h++) {
          this.polyline(poly.holes[h], drawOpts);
        }
      }
    }
    return res;
  }

  autoLayoutLabels(labels, opts) {
    this._assertUsable();
    const o = opts || {};
    __checkKeys("autoLayoutLabels", opts, [
      "mode", "bounds", "margin", "seed", "max_iterations", "leader_threshold",
      "obstacles", "include_entities", "draw", "draw_leaders", "layer",
      "leader_layer", "leaderLayer", "color", "leader_color", "text_height",
    ]);
    let res;
    if (o.include_entities !== false) {
      this._flushChunk();
      const extraObs = Array.isArray(o.obstacles) ? o.obstacles : [];
      res = this._ensureSession().layoutLabels(labels, extraObs, o);
    } else {
      const obstacles = Array.isArray(o.obstacles) ? o.obstacles : [];
      res = layoutLabels(labels, obstacles, o);
    }
    if (o.draw !== false) {
      const textLayer = o.layer || "LABELS";
      const leaderLayer = o.leader_layer || o.leaderLayer || textLayer;
      for (let i = 0; i < res.placements.length; i++) {
        const p = res.placements[i];
        const src = labels[i] || {};
        const labelText = src.text !== undefined ? String(src.text) : String(p.id);
        const textHeight = __isFiniteNum(src.text_height)
          ? src.text_height
          : __isFiniteNum(o.text_height)
            ? o.text_height
            : Math.max(0.5, (p.box[3] - p.box[1]) * 0.75);
        this.text(p.pos[0], p.pos[1], labelText, {
          height: textHeight,
          layer: src.layer || textLayer,
          color: o.color,
        });
        if (Array.isArray(p.leader) && p.leader.length >= 2 && o.draw_leaders !== false) {
          this.polyline(p.leader, {
            closed: false,
            layer: leaderLayer,
            color: o.leader_color !== undefined ? o.leader_color : o.color,
          });
        }
      }
    }
    return res;
  }

  text(x, y, value, opts) {
    let at;
    let val;
    let o;
    if (Array.isArray(x) || __isSnapExpr(x)) {
      at = __checkPt(x, "text.at");
      val = String(y);
      o = value || {};
    } else {
      at = __checkPt([x, y], "text.at");
      val = String(value);
      o = opts || {};
    }
    __checkKeys("text", o, ["height", "rotation_deg", "rotation", "justify", "align", "style", "width_factor", "oblique_deg", "backward", "upside_down"].concat(__COMMON_OPT_KEYS));
    const height = __isFiniteNum(o.height) && o.height > 0 ? o.height : 2.5;
    const ent = {
      type: "text",
      at: at,
      value: val,
      height: height,
      rotation_deg: __isFiniteNum(o.rotation_deg)
        ? o.rotation_deg
        : __isFiniteNum(o.rotation)
          ? o.rotation
          : 0,
    };
    if (o.justify || o.align) ent.justify = o.justify || o.align;
    if (o.style) ent.style = String(o.style);
    __textFormat(ent, o);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  mtext(x, y, value, opts) {
    let at;
    let val;
    let o;
    if (Array.isArray(x) || __isSnapExpr(x)) {
      at = __checkPt(x, "mtext.at");
      val = String(y);
      o = value || {};
    } else {
      at = __checkPt([x, y], "mtext.at");
      val = String(value);
      o = opts || {};
    }
    __checkKeys("mtext", o, ["height", "width", "rotation_deg", "rotation", "style", "attach", "line_spacing"].concat(__COMMON_OPT_KEYS));
    const height = __isFiniteNum(o.height) && o.height > 0 ? o.height : 2.5;
    const width = __isFiniteNum(o.width) && o.width >= 0 ? o.width : 0;
    const ent = {
      type: "mtext",
      at: at,
      value: val,
      height: height,
      width: width,
      rotation_deg: __isFiniteNum(o.rotation_deg)
        ? o.rotation_deg
        : __isFiniteNum(o.rotation)
          ? o.rotation
          : 0,
    };
    if (o.style) ent.style = String(o.style);
    if (o.attach !== undefined) {
      if (typeof o.attach !== "string" || !__MTEXT_ATTACH.includes(o.attach)) {
        throw new CoachError("COACH_INVALID_MTEXT_LAYOUT", "mtext attach must be one of " + __MTEXT_ATTACH.join(", "), { actual: o.attach });
      }
      if (o.attach !== "top_left") ent.attach = o.attach;
    }
    if (o.line_spacing !== undefined) {
      if (!__isFiniteNum(o.line_spacing) || o.line_spacing < 0.25 || o.line_spacing > 4) {
        throw new CoachError("COACH_INVALID_MTEXT_LAYOUT", "mtext line_spacing must be a finite number in [0.25, 4]", { actual: o.line_spacing });
      }
      ent.line_spacing = o.line_spacing;
    }
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  ellipse(center, rxOrMajor, ryOrRatio, opts) {
    const c = __checkPt(center, "ellipse.center");
    let majorAxis;
    let ratio;
    let o;
    let swapped = false;
    if (Array.isArray(rxOrMajor)) {
      majorAxis = __checkPt(rxOrMajor, "ellipse.major_axis");
      ratio = __checkPos(ryOrRatio, "ellipse.ratio");
      if (ratio > 1) {
        throw new CoachError(
          "COACH_INVALID_ELLIPSE_RATIO",
          "ellipse ratio must be in (0, 1] per DXF group code 40 (got " + ratio + "). Fix: pass ratio in (0, 1] with a major-axis vector e.g. d.ellipse([0, 0], [260, 0], 0.65), or pass numeric semi-axes e.g. d.ellipse([0, 0], 260, 169)",
          { actual: ratio, how_to_fix: "Pass ratio in (0, 1] e.g. d.ellipse([0, 0], [rx, 0], 0.65)." }
        );
      }
      o = opts || {};
    } else {
      let rx = __checkPos(rxOrMajor, "ellipse.rx (semi-axis radius)");
      if (!__isFiniteNum(ryOrRatio) || ryOrRatio <= 0) {
        throw new CoachError(
          "COACH_INVALID_NUMBER",
          "ellipse.ry must be a positive semi-axis radius in drawing units (NOT a ratio); for a ratio in (0, 1], pass a major-axis vector e.g. d.ellipse([0, 0], [260, 0], 0.65)",
          { actual: ryOrRatio, how_to_fix: "Pass numeric semi-axes d.ellipse(center, rx, ry) or vector+ratio d.ellipse(center, [rx, 0], ratio)." }
        );
      }
      let ry = ryOrRatio;
      o = opts || {};
      let rotDeg = __isFiniteNum(o.rotationDeg) ? o.rotationDeg : __isFiniteNum(o.rotation_deg) ? o.rotation_deg : 0;
      if (ry > rx) {
        const tmp = rx; rx = ry; ry = tmp;
        rotDeg += 90;
        swapped = true;
      }
      const rad = (rotDeg * Math.PI) / 180;
      majorAxis = [rx * Math.cos(rad), rx * Math.sin(rad)];
      ratio = ry / rx;
    }
    const ent = { type: "ellipse", center: c, major_axis: majorAxis, ratio: ratio };
    __checkKeys("ellipse", o, [
      "rotationDeg", "rotation_deg", "startAngleDeg", "start_angle_deg",
      "endAngleDeg", "end_angle_deg", "startParamRad", "start_parameter",
      "endParamRad", "end_parameter",
    ].concat(__COMMON_OPT_KEYS));
    const sDeg = o.startAngleDeg !== undefined ? o.startAngleDeg : o.start_angle_deg;
    const eDeg = o.endAngleDeg !== undefined ? o.endAngleDeg : o.end_angle_deg;
    const sRad = o.startParamRad !== undefined ? o.startParamRad : o.start_parameter;
    const eRad = o.endParamRad !== undefined ? o.endParamRad : o.end_parameter;
    if (sDeg !== undefined || eDeg !== undefined) {
      if (sRad !== undefined || eRad !== undefined) {
        throw new CoachError("COACH_AMBIGUOUS_ELLIPSE_ANGLE", "Pass either startAngleDeg/endAngleDeg or startParamRad/endParamRad, not both");
      }
      const shift = swapped ? -90 : 0;
      ent.start_angle_deg = sDeg + shift;
      ent.end_angle_deg = eDeg + shift;
    } else if (sRad !== undefined || eRad !== undefined) {
      ent.start_parameter = sRad;
      ent.end_parameter = eRad;
    }
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  splineFit(fitPoints, opts) {
    const o = opts || {};
    __checkKeys("splineFit", opts, [
      "mode", "closed", "startTangent", "start_tangent", "endTangent", "end_tangent", "parameterization",
    ].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(fitPoints) || fitPoints.length < 2) {
      throw new CoachError("COACH_INVALID_SPLINE", "splineFit requires at least 2 fit points");
    }
    const clean = fitPoints.map(function (p, i) { return __checkPt(p, "splineFit.points[" + i + "]"); });
    const ent = { type: "spline", fit_points: clean, closed: o.closed === true };
    if (o.startTangent || o.start_tangent) ent.start_tangent = __checkPt(o.startTangent || o.start_tangent, "splineFit.startTangent");
    if (o.endTangent || o.end_tangent) ent.end_tangent = __checkPt(o.endTangent || o.end_tangent, "splineFit.endTangent");
    if (o.parameterization) ent.parameterization = String(o.parameterization);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  splineControl(controlPoints, opts) {
    const o = opts || {};
    __checkKeys("splineControl", opts, [
      "mode", "degree", "closed", "periodic", "knots", "weights",
    ].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(controlPoints) || controlPoints.length < 2) {
      throw new CoachError("COACH_INVALID_SPLINE", "splineControl requires at least 2 control points");
    }
    const clean = controlPoints.map(function (p, i) { return __checkPt(p, "splineControl.points[" + i + "]"); });
    const ent = {
      type: "spline",
      degree: __isFiniteNum(o.degree) ? Math.floor(o.degree) : 3,
      control_points: clean,
      closed: o.closed === true,
      periodic: o.periodic === true,
    };
    if (Array.isArray(o.knots)) ent.knots = o.knots;
    if (Array.isArray(o.weights)) ent.weights = o.weights;
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  spline(points, opts) {
    const o = opts || {};
    const useControl = o.mode === "control" || o.degree !== undefined || Array.isArray(o.knots) || Array.isArray(o.weights);
    return useControl ? this.splineControl(points, o) : this.splineFit(points, o);
  }

  stroke(pathObj, opts) {
    if (!__isPath(pathObj)) {
      throw new CoachError("COACH_INVALID_PATH", "stroke requires a new cad.Path(...) instance");
    }
    const o = opts || {};
    const onlyLineBulge = pathObj._segments.every(function (s) { return s.type === "line" || s.type === "bulge"; });
    if (onlyLineBulge) {
      const pts = [pathObj._start];
      const bulges = [];
      for (let i = 0; i < pathObj._segments.length; i++) {
        const s = pathObj._segments[i];
        bulges.push(s.type === "bulge" ? s.bulge : 0);
        pts.push(s.to);
      }
      if (pathObj._closed && pts.length >= 2) {
        pts.pop();
      } else {
        bulges.push(0);
      }
      return this.polyline(pts, Object.assign({}, o, { closed: pathObj._closed, bulges: bulges }));
    }
    const edges = pathObj.toEdges().edges;
    for (let i = 0; i < edges.length; i++) {
      const e = edges[i];
      if (e.type === "line") {
        this.line(e.from[0], e.from[1], e.to[0], e.to[1], o);
      } else if (e.type === "arc") {
        // ARC entities always run counter-clockwise: undo the mirrored angles of a clockwise edge.
        const from = e.ccw ? e.start_deg : -e.end_deg;
        const to = e.ccw ? e.end_deg : -e.start_deg;
        this.arc(e.center[0], e.center[1], e.radius, from, to, o);
      } else if (e.type === "spline") {
        this.splineControl(e.control_points, Object.assign({}, o, { degree: e.degree, knots: e.knots, closed: false }));
      }
    }
    return this;
  }

  hatch(boundary, opts) {
    const o = opts || {};
    __checkKeys("hatch", opts, [
      "associative", "holeRefs", "hole_refs", "holes", "bulges",
      "hole_bulges", "holeBulges", "hole_edges", "holeEdges",
      "pattern", "scale", "pattern_scale", "angleDeg", "pattern_angle",
      "origin", "style", "double", "customLines", "pattern_lines", "gradient",
    ].concat(__COMMON_OPT_KEYS));
    const self = this;
    if (boundary && __isPath(boundary)) {
      if (!boundary.isClosed()) {
        throw new CoachError("COACH_OPEN_HATCH_BOUNDARY", "cannot hatch an open Path; call .close() first");
      }
      return this.hatch(boundary.toEdges(), o);
    }
    function toRefKey(r) {
      if (typeof r === "string" && r.length > 0) return r;
      if (r && typeof r === "object" && typeof r.id === "string" && r.id.length > 0) return r.id;
      if (r && typeof r === "object" && typeof r.handle === "string" && r.handle.length > 0) return r.handle;
      throw new CoachError("COACH_INVALID_HATCH", "associative hatch ref must be an EntityRef, entity id, or handle_hex");
    }
    // Validate both spellings once, before any polygon can be staged.
    const pattern = o.pattern;
    const isDouble = o.double;
    if (pattern !== undefined && (typeof pattern !== "string" || !pattern.trim())) {
      throw new CoachError("COACH_INVALID_OPTIONS", "hatch.pattern must be a non-empty string", { actual: pattern });
    }
    if (isDouble !== undefined && typeof isDouble !== "boolean") {
      throw new CoachError("COACH_INVALID_OPTIONS", "hatch.double must be a boolean", { actual: isDouble });
    }
    const scale = __optionalScale("hatch.scale", o.scale);
    const patternScale = __optionalScale("hatch.pattern_scale", o.pattern_scale);
    const angle = __optionalNumber("hatch.angleDeg", o.angleDeg);
    const patternAngle = __optionalNumber("hatch.pattern_angle", o.pattern_angle);
    function applyStyle(ent) {
      if (pattern !== undefined) ent.pattern = pattern;
      if (scale !== undefined) ent.pattern_scale = scale;
      if (patternScale !== undefined) ent.pattern_scale = patternScale;
      if (angle !== undefined) ent.pattern_angle = angle;
      if (patternAngle !== undefined) ent.pattern_angle = patternAngle;
      if (o.origin) ent.origin = __checkPt(o.origin, "hatch.origin");
      if (o.style) ent.style = String(o.style);
      if (isDouble !== undefined) ent.double = isDouble;
      const lines = o.customLines || o.pattern_lines;
      if (Array.isArray(lines)) ent.pattern_lines = lines;
      if (o.gradient) ent.gradient = o.gradient;
      return self._applyCommon(ent, o);
    }
    if (Array.isArray(boundary)) boundary = { points: boundary };
    if (!boundary || typeof boundary !== "object") {
      throw new CoachError("COACH_INVALID_HATCH", "Expected a ring, Path, polygon, edges, or entity refs");
    }
    const refs = Array.isArray(boundary.refs) ? boundary.refs : null;
    const byId = !refs && typeof boundary.id === "string" && boundary.id.length > 0 &&
      !boundary.points && !boundary.edges && !boundary.exterior && !boundary.polygons;
    const holeRefs = __hatchLoops(boundary, o, "hole_refs", "holeRefs");
    if (refs || byId) {
      if (refs && refs.length === 0) {
        throw new CoachError("COACH_INVALID_HATCH", "hatch.refs must contain at least one closed entity ref");
      }
      if (byId && o.associative === false) {
        throw new CoachError("COACH_INVALID_HATCH", "EntityRef hatch boundary requires associative !== false");
      }
      if (__hasGeometricHoles(boundary, o)) {
        throw new CoachError("COACH_INVALID_HATCH", "An entity reference boundary requires holeRefs");
      }
      const ent = { type: "hatch", refs: refs ? refs.map(toRefKey) : [boundary.id], associative: o.associative !== false };
      if (holeRefs.length) ent.hole_refs = holeRefs.map(toRefKey);
      this._pushEntity(applyStyle(ent));
      return this;
    }
    if (holeRefs.length) {
      throw new CoachError("COACH_INVALID_HATCH", "holeRefs requires an entity reference boundary");
    }
    if (Array.isArray(boundary.polygons)) {
      // A global hole has no unambiguous owner after a Boolean split.
      if (__hasGeometricHoles(boundary, {}) ||
          (boundary.polygons.length !== 1 && __hasGeometricHoles({}, o))) {
        throw new CoachError("COACH_INVALID_HATCH", "Assign holes to their individual polygons before hatching");
      }
      // Validate all loops before staging the first polygon.
      const fills = boundary.polygons.map(poly => __hatchGeometry(poly, o));
      for (const fill of fills) this._pushEntity(applyStyle(fill));
      return this;
    }
    if (!Array.isArray(boundary.edges) && !Array.isArray(boundary.exterior) &&
        !(Array.isArray(boundary.points) && boundary.points.length >= 2)) {
      throw new CoachError("COACH_INVALID_HATCH", "hatch requires a point ring, { points, bulges? }, { edges }, or booleanPolygons result");
    }
    this._pushEntity(applyStyle(__hatchGeometry(boundary, o)));
    return this;
  }

  point(x, y, opts) {
    let at;
    let o;
    if (Array.isArray(x) || __isSnapExpr(x)) {
      at = __checkPt(x, "point.at");
      o = y || {};
    } else {
      at = __checkPt([x, y], "point.at");
      o = opts || {};
    }
    __checkKeys("point", o, __COMMON_OPT_KEYS);
    this._pushEntity(this._applyCommon({ type: "point", at: at }, o));
    return this;
  }

  wipeout(points, opts) {
    const o = opts || {};
    __checkKeys("wipeout", opts, ["show_frame"].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(points) || points.length < 3) {
      throw new CoachError("COACH_INVALID_WIPEOUT", "wipeout requires at least 3 boundary points");
    }
    const clean = points.map(function (p, i) {
      return __checkPt(p, "wipeout.points[" + i + "]");
    });
    const ent = { type: "wipeout", points: clean };
    if (typeof o.show_frame === "boolean") ent.show_frame = o.show_frame;
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  attdef(tag, x, y, opts) {
    let at;
    let o;
    if (Array.isArray(x) || __isSnapExpr(x)) {
      at = __checkPt(x, "attdef.at");
      o = y || {};
    } else {
      at = __checkPt([x, y], "attdef.at");
      o = opts || {};
    }
    __checkKeys("attdef", o, ["height", "default", "rotation_deg", "rotation", "invisible", "prompt", "style"].concat(__COMMON_OPT_KEYS));
    const ent = {
      type: "attdef",
      tag: String(tag),
      at: at,
      height: __isFiniteNum(o.height) && o.height > 0 ? o.height : 2.5,
      default: o.default !== undefined ? String(o.default) : "",
      rotation_deg: __isFiniteNum(o.rotation_deg) ? o.rotation_deg : __isFiniteNum(o.rotation) ? o.rotation : 0,
      invisible: o.invisible === true,
    };
    if (o.prompt !== undefined) ent.prompt = String(o.prompt);
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  leader(points, opts) {
    const o = opts || {};
    __checkKeys("leader", opts, ["style", "arrow"].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(points) || points.length < 2) {
      throw new CoachError("COACH_INVALID_LEADER", "leader requires at least 2 points");
    }
    const clean = points.map(function (p, i) {
      return __checkPt(p, "leader.points[" + i + "]");
    });
    const ent = { type: "leader", points: clean };
    if (o.style) ent.style = String(o.style);
    if (typeof o.arrow === "boolean") ent.arrow = o.arrow;
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  multileader(points, at, value, opts) {
    const o = opts || {};
    __checkKeys("multileader", opts, ["height", "arrow_size"].concat(__COMMON_OPT_KEYS));
    if (!Array.isArray(points) || points.length < 1) {
      throw new CoachError("COACH_INVALID_MULTILEADER", "multileader requires at least 1 tip point");
    }
    const clean = points.map(function (p, i) {
      return __checkPt(p, "multileader.points[" + i + "]");
    });
    const ent = {
      type: "multileader",
      points: clean,
      at: __checkPt(at, "multileader.at"),
      value: String(value),
      height: __isFiniteNum(o.height) && o.height > 0 ? o.height : 2.5,
    };
    if (__isFiniteNum(o.arrow_size)) ent.arrow_size = o.arrow_size;
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  table(at, cells, opts) {
    const o = opts || {};
    __checkKeys("table", opts, ["row_height", "row_heights", "column_width", "column_widths", "text_height", "style"].concat(__COMMON_OPT_KEYS));
    const ent = {
      type: "table",
      at: __checkPt(at, "table.at"),
      cells: cells,
    };
    if (Array.isArray(o.row_heights)) {
      if (o.row_height !== undefined) throw new CoachError("COACH_INVALID_OPTIONS", "table() takes row_height or row_heights, not both", { actual: { row_height: o.row_height, row_heights: o.row_heights } });
      ent.row_heights = o.row_heights;
    } else ent.row_height = __checkPos(o.row_height, "table.row_height");
    if (Array.isArray(o.column_widths)) ent.column_widths = o.column_widths;
    else ent.column_width = __checkPos(o.column_width, "table.column_width");
    if (o.text_height !== undefined) ent.text_height = __checkPos(o.text_height, "table.text_height");
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  alignedDim(p1, p2, opts) {
    const o = opts || {};
    __checkKeys("alignedDim", opts, ["of", "offset", "dim_line_point", "jog_at", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    const ent = { type: "dimension", mode: "aligned" };
    if (o.of !== undefined) {
      ent.of = __refId(o.of);
    } else {
      ent.from = __checkPt(p1, "alignedDim.from");
      ent.to = __checkPt(p2, "alignedDim.to");
    }
    if (__isFiniteNum(o.offset)) ent.offset = o.offset;
    if (o.dim_line_point) ent.dim_line_point = __checkPt(o.dim_line_point, "dim_line_point");
    if (o.jog_at !== undefined) ent.jog_at = __checkPt(o.jog_at, "jog_at");
    if (o.text !== undefined) ent.text_override = String(o.text);
    if (o.text_override !== undefined) ent.text_override = String(o.text_override);
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  radialDim(targetOrCenter, optsOrRim, opts) {
    return this._radialOrDiameterDim("radius", targetOrCenter, optsOrRim, opts);
  }

  diameterDim(targetOrCenter, optsOrRim, opts) {
    return this._radialOrDiameterDim("diameter", targetOrCenter, optsOrRim, opts);
  }

  _radialOrDiameterDim(mode, targetOrCenter, optsOrRim, opts) {
    const ent = { type: "dimension", mode: mode };
    let o;
    if (Array.isArray(targetOrCenter) || __isSnapExpr(targetOrCenter)) {
      ent.from = __checkPt(targetOrCenter, mode + "Dim.from");
      ent.to = __checkPt(optsOrRim, mode + "Dim.to");
      o = opts || {};
    } else {
      ent.of = __refId(targetOrCenter);
      o = optsOrRim || {};
    }
    __checkKeys(mode + "Dim", o, ["parameter", "offset", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    if (__isFiniteNum(o.parameter)) ent.parameter = o.parameter;
    if (__isFiniteNum(o.offset)) ent.offset = o.offset;
    if (o.text !== undefined) ent.text_override = String(o.text);
    if (o.text_override !== undefined) ent.text_override = String(o.text_override);
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  angularDim(vertex, p1, p2, opts) {
    const o = opts || {};
    __checkKeys("angularDim", opts, ["offset", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    const ent = {
      type: "dimension",
      mode: "angular",
      vertex: __checkPt(vertex, "angularDim.vertex"),
      from: __checkPt(p1, "angularDim.from"),
      to: __checkPt(p2, "angularDim.to"),
    };
    if (__isFiniteNum(o.offset)) ent.offset = o.offset;
    if (o.text !== undefined) ent.text_override = String(o.text);
    if (o.text_override !== undefined) ent.text_override = String(o.text_override);
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  _finishDim(ent, o) {
    if (o.text !== undefined) ent.text_override = String(o.text);
    if (o.text_override !== undefined) ent.text_override = String(o.text_override);
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  ordinateDim(feature, leaderEnd, opts) {
    const o = opts || {};
    __checkKeys("ordinateDim", opts, ["axis", "datum", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    const ent = {
      type: "dimension",
      mode: "ordinate",
      from: __checkPt(feature, "ordinateDim.from"),
      to: __checkPt(leaderEnd, "ordinateDim.to"),
      axis: o.axis,
    };
    if (o.datum !== undefined) ent.datum = __checkPt(o.datum, "ordinateDim.datum");
    return this._finishDim(ent, o);
  }

  arcLengthDim(targetOrCenter, optsOrFrom, to, opts) {
    const ent = { type: "dimension", mode: "arc_length" };
    let o;
    if (Array.isArray(targetOrCenter) || __isSnapExpr(targetOrCenter)) {
      ent.vertex = __checkPt(targetOrCenter, "arcLengthDim.vertex");
      ent.from = __checkPt(optsOrFrom, "arcLengthDim.from");
      ent.to = __checkPt(to, "arcLengthDim.to");
      o = opts || {};
    } else {
      ent.of = __refId(targetOrCenter);
      o = optsOrFrom || {};
    }
    __checkKeys("arcLengthDim", o, ["offset", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    if (o.offset !== undefined) ent.offset = o.offset;
    return this._finishDim(ent, o);
  }

  joggedRadiusDim(targetOrCenter, optsOrRim, opts) {
    const ent = { type: "dimension", mode: "jogged_radius" };
    let o;
    if (Array.isArray(targetOrCenter) || __isSnapExpr(targetOrCenter)) {
      ent.from = __checkPt(targetOrCenter, "joggedRadiusDim.from");
      ent.to = __checkPt(optsOrRim, "joggedRadiusDim.to");
      o = opts || {};
    } else {
      ent.of = __refId(targetOrCenter);
      o = optsOrRim || {};
    }
    __checkKeys("joggedRadiusDim", o, ["parameter", "center_override", "jog_at", "jog_angle_deg", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    if (o.parameter !== undefined) ent.parameter = o.parameter;
    if (o.center_override !== undefined) ent.center_override = __checkPt(o.center_override, "center_override");
    if (o.jog_at !== undefined) ent.jog_at = __checkPt(o.jog_at, "jog_at");
    if (o.jog_angle_deg !== undefined) ent.jog_angle_deg = o.jog_angle_deg;
    return this._finishDim(ent, o);
  }

  centerMark(targetOrCenter, opts) {
    const o = opts || {};
    __checkKeys("centerMark", opts, ["radius", "size", "style"].concat(__COMMON_OPT_KEYS));
    const ent = { type: "center_mark" };
    if (Array.isArray(targetOrCenter) || __isSnapExpr(targetOrCenter)) {
      ent.center = __checkPt(targetOrCenter, "centerMark.center");
    } else {
      ent.of = __refId(targetOrCenter);
    }
    if (o.radius !== undefined) ent.radius = o.radius;
    if (o.size !== undefined) ent.size = o.size;
    if (o.style) ent.style = String(o.style);
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  _addWithRef(specEntity) {
    const ent = Object.assign({}, specEntity);
    if (!ent.id) ent.id = this._allocRefId();
    if (ent.layer) this._ensureLayer(ent.layer);
    this._pushEntity(ent);
    return new EntityRef(ent.id, ent.type);
  }

  add(specEntity) {
    if (!specEntity || typeof specEntity !== "object") {
      throw new CoachError("COACH_INVALID_ENTITY", "add() expects an entity spec object");
    }
    return this._addWithRef(specEntity);
  }

  _captureSingle(fn) {
    const sub = new Drawing({ units: this.units, _collector: true });
    fn(sub);
    return this._addWithRef(sub._entities[0]);
  }

  addLine(x1, y1, x2, y2, opts) { return this._captureSingle(function (s) { s.line(x1, y1, x2, y2, opts); }); }
  addCircle(cx, cy, r, opts) { return this._captureSingle(function (s) { s.circle(cx, cy, r, opts); }); }
  addArc(cx, cy, r, startDeg, endDeg, opts) { return this._captureSingle(function (s) { s.arc(cx, cy, r, startDeg, endDeg, opts); }); }
  addPolyline(points, opts) { return this._captureSingle(function (s) { s.polyline(points, opts); }); }
  addRect(x, y, w, h, opts) { return this._captureSingle(function (s) { s.rect(x, y, w, h, opts); }); }
  addPoint(x, y, opts) { return this._captureSingle(function (s) { s.point(x, y, opts); }); }
  addText(x, y, value, opts) { return this._captureSingle(function (s) { s.text(x, y, value, opts); }); }
  addMtext(x, y, value, opts) { return this._captureSingle(function (s) { s.mtext(x, y, value, opts); }); }
  addInsert(blockName, x, y, opts) { return this._captureSingle(function (s) { s.insert(blockName, x, y, opts); }); }

  _pushDeriveOp(op) {
    this._assertUsable();
    if (this._collector) {
      // Only entities leave a collector; an edit queued here would be lost without a word.
      throw new CoachError(
        "COACH_EDIT_IN_BLOCK",
        op.op + "() is not available inside a block builder. Draw the block's final geometry, or make the edit in the drawing and then draw the result into the block",
        { op: op.op }
      );
    }
    // Set first: when the session refuses this chunk, the edit stays queued, and so do the
    // objects after it.
    this._editsQueued = true;
    this._queueOp(op);
    return this;
  }

  fillet(a, b, radius, opts) {
    let refs, r, rawOpts;
    if (typeof b === "number") {
      refs = [__deriveRef(a)];
      r = b;
      rawOpts = radius;
    } else {
      refs = [__deriveRef(a), __deriveRef(b)];
      r = radius;
      rawOpts = opts;
    }
    const o = rawOpts || {};
    __checkKeys("fillet", rawOpts, ["picks", "all", "layer", "id"]);
    const op = { op: "fillet", refs: refs, radius: r };
    if (Array.isArray(o.picks)) op.picks = o.picks.map(function (p, i) { return __checkPt(p, "fillet.picks[" + i + "]"); });
    if (o.all === true) op.all = true;
    if (typeof o.layer === "string") op.layer = o.layer;
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  chamfer(a, b, distance, opts) {
    let refs, d, rawOpts;
    if (typeof b === "number") {
      refs = [__deriveRef(a)];
      d = b;
      rawOpts = distance;
    } else {
      refs = [__deriveRef(a), __deriveRef(b)];
      d = distance;
      rawOpts = opts;
    }
    const o = rawOpts || {};
    __checkKeys("chamfer", rawOpts, ["distance2", "picks", "all", "layer", "id"]);
    const op = { op: "chamfer", refs: refs, distance: d };
    if (__isFiniteNum(o.distance2)) op.distance2 = o.distance2;
    if (Array.isArray(o.picks)) op.picks = o.picks.map(function (p, i) { return __checkPt(p, "chamfer.picks[" + i + "]"); });
    if (o.all === true) op.all = true;
    if (typeof o.layer === "string") op.layer = o.layer;
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  offset(target, distance, side, opts) {
    const o = opts || {};
    __checkKeys("offset", opts, ["corners", "id"]);
    const op = { op: "offset", ref: __deriveRef(target), distance: distance, side: String(side) };
    if (o.corners !== undefined) op.corners = String(o.corners);
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  trim(target, against, pick, opts) {
    const o = opts || {};
    __checkKeys("trim", opts, ["id"]);
    const list = Array.isArray(against) ? against : [against];
    const op = { op: "trim", ref: __deriveRef(target), against: list.map(__refId), pick: __checkPt(pick, "trim.pick") };
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  extend(target, to, opts) {
    const o = opts || {};
    __checkKeys("extend", opts, ["end", "id"]);
    const op = { op: "extend", ref: __deriveRef(target), to: __refId(to) };
    if (typeof o.end === "string") op.end = o.end;
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  breakAt(target, at, opts) {
    const o = opts || {};
    __checkKeys("breakAt", opts, ["to", "id"]);
    const op = { op: "break", ref: __deriveRef(target), at: __checkPt(at, "breakAt.at") };
    if (o.to !== undefined) op.to = __checkPt(o.to, "breakAt.to");
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  mirror(targets, axis, opts) {
    const o = opts || {};
    __checkKeys("mirror", opts, ["keep_source", "id"]);
    const list = Array.isArray(targets) ? targets : [targets];
    const op = {
      op: "mirror",
      refs: list.map(__deriveRef),
      axis: [__checkPt(axis[0], "mirror.axis[0]"), __checkPt(axis[1], "mirror.axis[1]")],
    };
    if (typeof o.keep_source === "boolean") op.keep_source = o.keep_source;
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  array(target, rows, cols, spacing, opts) {
    const o = opts || {};
    __checkKeys("array", opts, ["id"]);
    const op = {
      op: "array",
      ref: __deriveRef(target),
      rows: __arrayCount(rows, "array rows"),
      cols: __arrayCount(cols, "array cols"),
      spacing: __checkPt(spacing, "array.spacing"),
    };
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  join(targets, opts) {
    const o = opts || {};
    __checkKeys("join", opts, ["tolerance", "result", "id"]);
    const list = Array.isArray(targets) ? targets : [targets];
    const op = { op: "join", refs: list.map(__deriveRef) };
    if (__isFiniteNum(o.tolerance)) op.tolerance = o.tolerance;
    if (o.result !== undefined) op.result = o.result;
    if (o.id) op.id = String(o.id);
    return this._pushDeriveOp(op);
  }

  linearDim(p1, p2, optsOrX2, y2, opts) {
    let fromPt;
    let toPt;
    let o;
    if (Array.isArray(p1) || __isSnapExpr(p1)) {
      fromPt = __checkPt(p1, "linearDim.from");
      toPt = __checkPt(p2, "linearDim.to");
      o = optsOrX2 || {};
    } else {
      fromPt = __checkPt([p1, p2], "linearDim.from");
      toPt = __checkPt([optsOrX2, y2], "linearDim.to");
      o = opts || {};
    }
    __checkKeys("linearDim", o, ["offset", "axis", "mode", "dim_line_point", "jog_at", "text", "text_override", "style"].concat(__COMMON_OPT_KEYS));
    const ent = {
      type: "dimension",
      from: fromPt,
      to: toPt,
    };
    if (Array.isArray(fromPt) && Array.isArray(toPt)) {
      const dx = Math.abs(toPt[0] - fromPt[0]);
      const dy = Math.abs(toPt[1] - fromPt[1]);
      if (dx <= 1e-12 && dy <= 1e-12) {
        throw new CoachError("COACH_COINCIDENT_DIM", "linearDim endpoints must not coincide", {
          actual: [fromPt, toPt],
        });
      }
      const span = Math.max(dx, dy);
      if (__isFiniteNum(o.offset)) {
        ent.offset = o.offset;
      } else if (!o.dim_line_point) {
        ent.offset = span * 0.15;
      }
      if (o.axis === "x" || o.axis === "y") {
        ent.mode = "linear";
        ent.axis = o.axis;
      } else if (o.mode) {
        ent.mode = o.mode;
      } else if (dy <= 1e-9) {
        ent.mode = "linear";
        ent.axis = "x";
      } else if (dx <= 1e-9) {
        ent.mode = "linear";
        ent.axis = "y";
      } else {
        ent.mode = "aligned";
      }
    } else {
      if (__isFiniteNum(o.offset)) ent.offset = o.offset;
      if (o.axis === "x" || o.axis === "y") {
        ent.mode = "linear";
        ent.axis = o.axis;
      } else if (o.mode) {
        ent.mode = o.mode;
      } else {
        ent.mode = "aligned";
      }
    }
    if (o.text !== undefined && o.text !== null) ent.text_override = String(o.text);
    if (o.text_override !== undefined && o.text_override !== null) {
      ent.text_override = String(o.text_override);
    }
    if (o.style) ent.style = o.style;
    if (o.dim_line_point) ent.dim_line_point = __checkPt(o.dim_line_point, "dim_line_point");
    if (o.jog_at !== undefined) ent.jog_at = __checkPt(o.jog_at, "jog_at");
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  block(name, builderOrEntities, opts) {
    // A closed or released drawing refuses new definitions before the builder runs.
    // The name and the builder are checked in __appendBlock, shared with EditTransaction.
    this._assertUsable();
    __checkKeys("block", opts, ["base_point"]);
    const layers = __appendBlock(this._blocks, this.units, name, builderOrEntities, opts);
    for (let i = 0; i < layers.length; i++) this._ensureLayer(layers[i]);
    return this;
  }

  insert(blockName, x, y, opts) {
    let at;
    let o;
    if (Array.isArray(x) || __isSnapExpr(x)) {
      at = __checkPt(x, "insert.at");
      o = y || {};
    } else {
      at = __checkPt([x, y], "insert.at");
      o = opts || {};
    }
    __checkKeys("insert", o, ["rotation_deg", "rotation", "scale", "scale_x", "scale_y", "attrs", "attributes"].concat(__COMMON_OPT_KEYS));
    const rotationDeg = __optionalNumber("insert.rotation_deg", o.rotation_deg);
    const rotation = __optionalNumber("insert.rotation", o.rotation);
    const scale = __optionalScale("insert.scale", o.scale);
    // Only per-axis scales can be negative (mirrored INSERT).
    const scaleX = __optionalScale("insert.scale_x", o.scale_x, true);
    const scaleY = __optionalScale("insert.scale_y", o.scale_y, true);
    const ent = {
      type: "insert",
      block: blockName,
      at: at,
      rotation_deg: rotationDeg !== undefined ? rotationDeg : rotation !== undefined ? rotation : 0,
    };
    if (scale !== undefined) ent.scale = scale;
    if (scaleX !== undefined) ent.scale_x = scaleX;
    if (scaleY !== undefined) ent.scale_y = scaleY;
    const attrs = o.attrs || o.attributes;
    if (attrs && typeof attrs === "object") ent.attributes = attrs;
    this._pushEntity(this._applyCommon(ent, o));
    return this;
  }

  polarArray(count, radius, cb, opts) {
    const pts = polarPoints(count, radius, opts);
    if (typeof cb === "function") {
      for (let i = 0; i < pts.length; i++) {
        cb(pts[i].index, pts[i].x, pts[i].y, pts[i].angleDeg);
      }
    }
    return pts;
  }

  axisGrid(opts) {
    return axisGrid(opts);
  }

  raw(specEntity) {
    if (!specEntity || typeof specEntity !== "object") {
      throw new CoachError("COACH_INVALID_ENTITY", "raw() expects an entity spec object");
    }
    if (specEntity.layer) this._ensureLayer(specEntity.layer);
    this._pushEntity(specEntity);
    return this;
  }

  toSpec() {
    this._assertUsable();
    if (this._state === "saved") {
      throw new CoachError(
        "COACH_SPEC_SAVED",
        "toSpec() is unavailable after save(); call toSpec() before the first save(), or open the saved file"
      );
    }
    if (this._state === "streamed") {
      throw new CoachError(
        "COACH_SPEC_STREAMED",
        "toSpec() is unavailable because content already moved to the native session. This happens at " +
          __DRAWING_CHUNK_SIZE + " queued entities or operations, in autoLayoutLabels(), and in a save() that failed for another reason than its path. To write the drawing, call save(). If save() reports an invalid object, block, style or operation, close this drawing and draw it again",
        { chunk_size: __DRAWING_CHUNK_SIZE }
      );
    }
    const layersMap = this._layers;
    const layers = this._layerOrder.map(function (name) {
      return __cloneSpecValue(layersMap[name]);
    });
    const spec = {
      units: this.units,
      layers: layers,
      entities: __cloneSpecValue(this._entities),
    };
    if (typeof this.version === "string" && this.version.length > 0) spec.version = this.version;
    if (this._blocks.length > 0) spec.blocks = __cloneSpecValue(this._blocks);
    if (this._operations.length > 0) spec.operations = __cloneSpecValue(this._operations);
    if (this._linetypes.length > 0) spec.linetypes = __cloneSpecValue(this._linetypes);
    if (this._dimensionStyles.length > 0) {
      spec.dimension_styles = __cloneSpecValue(this._dimensionStyles);
    }
    if (this._textStyles.length > 0) spec.text_styles = __cloneSpecValue(this._textStyles);
    if (this._layouts.length > 0) spec.layouts = __cloneSpecValue(this._layouts);
    return spec;
  }

  save(outPath, opts) {
    this._assertUsable();
    __checkKeys("save", opts, ["version", "dwg_version", "include_entities", "include_changes"]);
    if (this._collector) {
      return __native.compileDrawing(this.toSpec(), outPath, opts || {});
    }
    // Without a session, check the path before one is opened. Opening a session can release saved
    // drawings to make room, and a wrong or occupied path must not cost them.
    if (!this._session) __native.checkSavePath(outPath);
    const sess = this._ensureSession();
    // Check the path before anything moves. A draft then needs no session, and toSpec() still works.
    let accepted = false;
    try {
      sess.beginSave(outPath);
      accepted = true;
    } finally {
      if (!accepted && this._state === "draft") {
        sess.close();
        this._session = null;
      }
    }
    this._drain(sess);
    this._drainOps(sess);
    const receipt = sess.save(outPath, opts || {});
    this._state = "saved";
    this._changed = false;
    const self = this;
    __savedDrawings = __savedDrawings.filter(function (d) { return d !== self; });
    __savedDrawings.push(this);
    __makeRoom(this);
    return receipt;
  }

  close() {
    const done = this._state === "closed" || this._state === "released";
    return done ? { ok: true, closed: false } : this._retire("closed");
  }

  dispose() {
    return this.close();
  }
}

function __appendBlock(blocks, units, name, builderOrEntities, opts) {
  if (typeof name !== "string" || !name.trim()) {
    throw new CoachError("COACH_INVALID_BLOCK", "block name must be a non-empty string");
  }
  let sub;
  let entities;
  if (typeof builderOrEntities === "function") {
    sub = new Drawing({ units: units, _collector: true });
    builderOrEntities(sub);
    entities = sub._entities;
  } else if (Array.isArray(builderOrEntities)) {
    entities = builderOrEntities;
  } else {
    throw new CoachError("COACH_INVALID_BLOCK", "block second argument must be a builder function or entity array");
  }
  const block = { name: name, entities: entities };
  if (opts && opts.base_point) block.base_point = __checkPt(opts.base_point, "block.base_point");

  // Definitions are document-wide. Queue children before the INSERTs that use
  // them, and let the native writer enforce uniqueness and expansion limits.
  if (sub) {
    for (let i = 0; i < sub._blocks.length; i++) blocks.push(sub._blocks[i]);
  }
  blocks.push(block);
  return sub ? sub._layerOrder : [];
}

function __normalizeTarget(item) {
  if (typeof item === "string") {
    return { handle_hex: item };
  }
  if (item && typeof item === "object") {
    const h = item.handle_hex || item.handle;
    if (typeof h === "string" && h.length > 0) {
      const out = { handle_hex: h };
      if (typeof item.type === "string") out.etype = item.type;
      if (typeof item.etype === "string") out.etype = item.etype;
      if (typeof item.block === "string") out.block = item.block;
      if (typeof item.block_name === "string") out.block = item.block_name;
      return out;
    }
  }
  throw new CoachError("COACH_INVALID_TARGET", "Edit target must be a handle string or entity object", {
    actual: item,
  });
}

function __normalizeTargets(targets) {
  const list = Array.isArray(targets) ? targets : [targets];
  return list.map(__normalizeTarget);
}

function __deriveRef(item) {
  if (item && typeof item === "object" && (item.lineage || item.lineage_id !== undefined)) {
    return __editTarget(item).lineage_id;
  }
  return __refId(item);
}

function __editTarget(item) {
  const explicit = item && typeof item === "object" && (item.lineage || item.lineage_id !== undefined);
  const id = explicit ? (item.lineage ? item.lineage.id : item.lineage_id)
    : typeof item === "string" ? item : item && (item.handle_hex || item.handle);
  if (typeof id !== "string" || !id.length) {
    throw new CoachError("COACH_INVALID_TARGET", "Expected a lineage ID, handle or entity", { actual: item });
  }
  return explicit || id.length === 32 ? { lineage_id: id } : { handle_hex: id };
}

function __associationPolicy(verb, options) {
  if (options === undefined) return undefined;
  const policy = options && options.on_association;
  if (!options || Object.keys(options).length !== 1 || Object.keys(options)[0] !== "on_association" ||
      (policy !== "detach" && policy !== "reject")) {
    throw new CoachError("COACH_INVALID_ARGUMENT", verb + " expects {on_association: 'detach' | 'reject'}");
  }
  return policy;
}

class EditTransaction {
  constructor(path, snapshotVersion, units) {
    this._path = path;
    this._snapshotVersion = snapshotVersion;
    this._units = typeof units === "string" && units.length > 0 ? units : "mm";
    this._ops = [];
    this._aliases = new Set();
    this._layers = [];
    this._blocks = [];
    this._textStyles = [];
    this._nextRefId = 1;
    this._protect = null;
    this._undoStack = [];
    this._redoStack = [];
    this._recordingDepth = 0;
  }

  _cloneProtect() {
    if (!this._protect) return null;
    const out = {
      layers: this._protect.layers.slice(),
      handles: this._protect.handles.slice(),
    };
    if (this._protect.tol !== undefined) out.tol = this._protect.tol;
    return out;
  }

  _snapshotState() {
    return {
      ops: this._ops.slice(),
      aliases: Array.from(this._aliases),
      layers: this._layers.slice(),
      blocks: this._blocks.slice(),
      textStyles: __cloneSpecValue(this._textStyles),
      nextRefId: this._nextRefId,
      protect: this._cloneProtect(),
    };
  }

  _restoreState(state) {
    this._ops = state.ops.slice();
    this._aliases = new Set(state.aliases);
    this._layers = state.layers.slice();
    this._blocks = state.blocks.slice();
    this._textStyles = __cloneSpecValue(state.textStyles || []);
    this._nextRefId = state.nextRefId;
    this._protect = state.protect
      ? {
          layers: state.protect.layers.slice(),
          handles: state.protect.handles.slice(),
          tol: state.protect.tol,
        }
      : null;
  }

  _withStep(fn) {
    if (this._recordingDepth > 0) {
      return fn();
    }
    const before = this._snapshotState();
    this._recordingDepth += 1;
    try {
      const res = fn();
      this._undoStack.push(before);
      this._redoStack.length = 0;
      return res;
    } finally {
      this._recordingDepth -= 1;
    }
  }

  canUndo() {
    return this._undoStack.length > 0;
  }

  canRedo() {
    return this._redoStack.length > 0;
  }

  historyDepth() {
    return {
      undo: this._undoStack.length,
      redo: this._redoStack.length,
      ops: this._ops.length,
    };
  }

  undo() {
    if (this._undoStack.length === 0) {
      throw new CoachError("COACH_NOTHING_TO_UNDO", "EditTransaction has no staged step to undo");
    }
    const prev = this._undoStack.pop();
    this._redoStack.push(this._snapshotState());
    this._restoreState(prev);
    return this;
  }

  redo() {
    if (this._redoStack.length === 0) {
      throw new CoachError("COACH_NOTHING_TO_REDO", "EditTransaction has no undone step to redo");
    }
    const next = this._redoStack.pop();
    this._undoStack.push(this._snapshotState());
    this._restoreState(next);
    return this;
  }

  _collect(fn) {
    const self = this;
    return this._withStep(function () {
      const tmp = new Drawing({ units: self._units, _collector: true });
      fn(tmp);
      // stroke() and hatch({ polygons }) emit one entity per edge or polygon. add() rejects "none".
      for (let i = 0; i < Math.max(tmp._entities.length, 1); i++) self.add(tmp._entities[i]);
      return self;
    });
  }

  _collectRef(fn) {
    const self = this;
    return this._withStep(function () {
      const tmp = new Drawing({ units: self._units, _collector: true });
      fn(tmp);
      const ent = Object.assign({}, tmp._entities[0]);
      if (!ent.id) {
        ent.id = "t_" + self._nextRefId;
        self._nextRefId += 1;
      }
      self.add(ent);
      return new EntityRef(ent.id, ent.type);
    });
  }

  layer(name, opts) {
    const self = this;
    return this._withStep(function () {
      self._layers.push(__layerSpec(name, opts));
      return self;
    });
  }

  block(name, builderOrEntities, opts) {
    const self = this;
    return this._withStep(function () {
      __appendBlock(self._blocks, self._units, name, builderOrEntities, opts);
      return self;
    });
  }

  textStyle(name, opts) {
    const self = this;
    return this._withStep(function () {
      __appendTextStyle(self._textStyles, name, opts);
      return self;
    });
  }

  add(entitySpec) {
    const self = this;
    return this._withStep(function () {
      if (!entitySpec || typeof entitySpec !== "object") {
        throw new CoachError("COACH_INVALID_ENTITY", "add() expects an entity spec object");
      }
      if (entitySpec.id) self._aliases.add(entitySpec.id);
      self._ops.push(Object.assign({ op: "add" }, entitySpec));
      return self;
    });
  }

  line(x1, y1, x2, y2, opts) { return this._collect(function (t) { t.line(x1, y1, x2, y2, opts); }); }
  circle(cx, cy, r, opts) { return this._collect(function (t) { t.circle(cx, cy, r, opts); }); }
  arc(cx, cy, r, startDeg, endDeg, opts) { return this._collect(function (t) { t.arc(cx, cy, r, startDeg, endDeg, opts); }); }
  rect(x, y, w, h, opts) { return this._collect(function (t) { t.rect(x, y, w, h, opts); }); }
  ellipse(center, rxOrMajor, ryOrRatio, opts) { return this._collect(function (t) { t.ellipse(center, rxOrMajor, ryOrRatio, opts); }); }
  spline(points, opts) { return this._collect(function (t) { t.spline(points, opts); }); }
  splineFit(fitPoints, opts) { return this._collect(function (t) { t.splineFit(fitPoints, opts); }); }
  splineControl(controlPoints, opts) { return this._collect(function (t) { t.splineControl(controlPoints, opts); }); }
  stroke(pathObj, opts) { return this._collect(function (t) { t.stroke(pathObj, opts); }); }

  hatch(boundary, opts) { return this._collect(function (t) { t.hatch(boundary, opts); }); }
  polyline(points, opts) { return this._collect(function (t) { t.polyline(points, opts); }); }
  point(x, y, opts) { return this._collect(function (t) { t.point(x, y, opts); }); }
  wipeout(points, opts) { return this._collect(function (t) { t.wipeout(points, opts); }); }
  text(x, y, value, opts) { return this._collect(function (t) { t.text(x, y, value, opts); }); }
  mtext(x, y, value, opts) { return this._collect(function (t) { t.mtext(x, y, value, opts); }); }
  leader(points, opts) { return this._collect(function (t) { t.leader(points, opts); }); }
  multileader(points, at, value, opts) { return this._collect(function (t) { t.multileader(points, at, value, opts); }); }
  table(at, cells, opts) { return this._collect(function (t) { t.table(at, cells, opts); }); }
  linearDim(p1, p2, optsOrX2, y2, opts) { return this._collect(function (t) { t.linearDim(p1, p2, optsOrX2, y2, opts); }); }
  alignedDim(p1, p2, opts) { return this._collect(function (t) { t.alignedDim(p1, p2, opts); }); }
  radialDim(targetOrCenter, optsOrRim, opts) { return this._collect(function (t) { t.radialDim(targetOrCenter, optsOrRim, opts); }); }
  diameterDim(targetOrCenter, optsOrRim, opts) { return this._collect(function (t) { t.diameterDim(targetOrCenter, optsOrRim, opts); }); }
  angularDim(vertex, p1, p2, opts) { return this._collect(function (t) { t.angularDim(vertex, p1, p2, opts); }); }
  ordinateDim(feature, leaderEnd, opts) { return this._collect(function (t) { t.ordinateDim(feature, leaderEnd, opts); }); }
  arcLengthDim(targetOrCenter, optsOrFrom, to, opts) { return this._collect(function (t) { t.arcLengthDim(targetOrCenter, optsOrFrom, to, opts); }); }
  joggedRadiusDim(targetOrCenter, optsOrRim, opts) { return this._collect(function (t) { t.joggedRadiusDim(targetOrCenter, optsOrRim, opts); }); }
  centerMark(targetOrCenter, opts) { return this._collect(function (t) { t.centerMark(targetOrCenter, opts); }); }
  insert(blockName, x, y, opts) { return this._collect(function (t) { t.insert(blockName, x, y, opts); }); }

  addLine(x1, y1, x2, y2, opts) { return this._collectRef(function (t) { t.line(x1, y1, x2, y2, opts); }); }
  addCircle(cx, cy, r, opts) { return this._collectRef(function (t) { t.circle(cx, cy, r, opts); }); }
  addArc(cx, cy, r, startDeg, endDeg, opts) { return this._collectRef(function (t) { t.arc(cx, cy, r, startDeg, endDeg, opts); }); }
  addPolyline(points, opts) { return this._collectRef(function (t) { t.polyline(points, opts); }); }
  addRect(x, y, w, h, opts) { return this._collectRef(function (t) { t.rect(x, y, w, h, opts); }); }
  addPoint(x, y, opts) { return this._collectRef(function (t) { t.point(x, y, opts); }); }
  addText(x, y, value, opts) { return this._collectRef(function (t) { t.text(x, y, value, opts); }); }
  addMtext(x, y, value, opts) { return this._collectRef(function (t) { t.mtext(x, y, value, opts); }); }
  addInsert(blockName, x, y, opts) { return this._collectRef(function (t) { t.insert(blockName, x, y, opts); }); }

  _pushDeriveOp(op) {
    const self = this;
    return this._withStep(function () {
      const aliases = self._aliases;
      const persistent = id => typeof id === "string" && /^[0-9a-fA-F]{32}$/.test(id) && !aliases.has(id);
      if (persistent(op.ref)) {
        op.lineage_id = op.ref;
        delete op.ref;
      }
      if (op.refs && op.refs.length && op.refs.every(persistent)) {
        op.lineage_ids = op.refs;
        delete op.refs;
      }
      if (op.id) aliases.add(op.id);
      self._ops.push(op);
      return self;
    });
  }

  _transform(targets, fields, policy) {
    const self = this;
    return this._withStep(function () {
      const list = Array.isArray(targets) ? targets : [targets];
      const operations = list.map(function (target) {
        const op = Object.assign(__editTarget(target), fields);
        if (target && typeof target === "object") {
          if (target.etype || target.type) op.etype = target.etype || target.type;
          if (target.block || target.block_name) op.block = target.block || target.block_name;
        }
        if (policy) op.on_association = policy;
        return op;
      });
      for (let i = 0; i < operations.length; i++) self._ops.push(operations[i]);
      return self;
    });
  }

  fillet(a, b, radius, opts) { return Drawing.prototype.fillet.call(this, a, b, radius, opts); }
  chamfer(a, b, distance, opts) { return Drawing.prototype.chamfer.call(this, a, b, distance, opts); }
  offset(target, distance, side, opts) { return Drawing.prototype.offset.call(this, target, distance, side, opts); }
  trim(target, against, pick, opts) { return Drawing.prototype.trim.call(this, target, against, pick, opts); }
  extend(target, to, opts) { return Drawing.prototype.extend.call(this, target, to, opts); }
  breakAt(target, at, opts) { return Drawing.prototype.breakAt.call(this, target, at, opts); }
  mirror(targets, axis, opts) { return Drawing.prototype.mirror.call(this, targets, axis, opts); }
  array(target, rows, cols, spacing, opts) { return Drawing.prototype.array.call(this, target, rows, cols, spacing, opts); }
  join(targets, opts) { return Drawing.prototype.join.call(this, targets, opts); }

  move(targets, dx, dy, options) {
    const policy = __associationPolicy("move", options);
    if (!__isFiniteNum(dx) || !__isFiniteNum(dy)) {
      throw new CoachError("COACH_INVALID_DELTA", "move(targets, dx, dy) requires finite dx, dy");
    }
    return this._transform(targets, { op: "move", delta: [dx, dy] }, policy);
  }

  rotate(targets, cx, cy, angleDeg) {
    __checkPt([cx, cy], "rotate center");
    if (!__isFiniteNum(angleDeg)) {
      throw new CoachError("COACH_INVALID_ANGLE", "rotate angleDeg must be finite");
    }
    return this._transform(targets, { op: "rotate", center: [cx, cy], angle_deg: angleDeg });
  }

  scale(targets, cx, cy, factor) {
    __checkPt([cx, cy], "scale center");
    __checkPos(factor, "scale factor");
    return this._transform(targets, { op: "scale", center: [cx, cy], factor: factor });
  }

  delete(targets, options) {
    const policy = __associationPolicy("delete", options);
    return this._transform(targets, { op: "delete" }, policy);
  }

  set(target, patch) {
    const self = this;
    return this._withStep(function () {
      const item = __editTarget(target);
      const p = patch || {};
      const op = Object.assign({ op: "set" }, item);
      const keys = Object.keys(p);
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        if (["op", "lineage_id", "lineage_ids", "ref", "refs", "handles", "handle_hex"].indexOf(k) >= 0) {
          throw new CoachError("COACH_INVALID_TARGET", "set patch cannot change the edit target");
        }
        if (k === "attrs") op.attributes = p[k];
        else if (k === "text") op.value = p[k];
        else op[k] = p[k];
      }
      self._ops.push(op);
      return self;
    });
  }

  setDynamicParams(target, params) {
    const self = this;
    return this._withStep(function () {
      const item = __editTarget(target);
      if (!params || typeof params !== "object" || Array.isArray(params)) {
        throw new CoachError("COACH_INVALID_TARGET", "setDynamicParams(target, params) expects an object");
      }
      self._ops.push(Object.assign({ op: "set", dynamic_params: params }, item));
      return self;
    });
  }

  renameBlock(oldName, newName) {
    if (typeof oldName !== "string" || !oldName.trim() || typeof newName !== "string" || !newName.trim()) {
      throw new CoachError("COACH_INVALID_BLOCK", "renameBlock(oldName, newName) requires non-empty strings");
    }
    return this._pushDeriveOp({ op: "rename_block", old_name: oldName, new_name: newName });
  }

  blockify(name, targets, opts) {
    if (typeof name !== "string" || !name.trim()) {
      throw new CoachError("COACH_INVALID_BLOCK", "blockify(name, targets, opts?) requires a non-empty block name");
    }
    const items = __normalizeTargets(targets);
    if (items.length === 0) {
      throw new CoachError("COACH_INVALID_TARGET", "blockify requires at least one entity handle");
    }
    const o = opts || {};
    const op = {
      op: "blockify",
      name: name,
      handles: items.map(function (it) { return it.handle_hex; }),
    };
    if (o.base_point) op.base_point = __checkPt(o.base_point, "blockify.base_point");
    if (typeof o.layer === "string" && o.layer.trim()) op.layer = o.layer;
    if (typeof o.id === "string" && o.id.trim()) op.id = o.id;
    return this._pushDeriveOp(op);
  }

  replaceStrokesWithText(targets, x, y, value, opts) {
    const items = __normalizeTargets(targets);
    if (items.length === 0) {
      throw new CoachError("COACH_INVALID_TARGET", "replaceStrokesWithText requires at least one stroke handle");
    }
    const tmp = new Drawing({ units: this._units, _collector: true });
    tmp.text(x, y, value, opts);
    // Undoing a replacement must restore the strokes as well as remove the text.
    const self = this;
    return this._withStep(function () {
      self.delete(items);
      return self.add(tmp._entities[0]);
    });
  }

  protect(opts) {
    const self = this;
    return this._withStep(function () {
      const o = opts || {};
      if (!self._protect) {
        self._protect = { layers: [], handles: [] };
      }
      if (Array.isArray(o.layers)) {
        for (let i = 0; i < o.layers.length; i++) self._protect.layers.push(String(o.layers[i]));
      }
      if (Array.isArray(o.handles)) {
        for (let i = 0; i < o.handles.length; i++) self._protect.handles.push(String(o.handles[i]));
      }
      if (__isFiniteNum(o.tol)) self._protect.tol = o.tol;
      return self;
    });
  }

  commit(outPath, opts) {
    // A misspelled dry_run or strict option must fail before any file is written.
    const flags = ["strict", "strict_lossless", "allow_lossy", "dry_run", "include_entities", "include_changes"];
    const limits = ["max_operations", "max_entities", "max_geometry_budget"];
    __checkKeys("commit", opts, flags.concat(limits));
    const o = opts || {};
    for (let i = 0; i < flags.length; i++) {
      const key = flags[i];
      if (o[key] !== undefined && typeof o[key] !== "boolean") {
        throw new CoachError("COACH_INVALID_OPTIONS", "commit." + key + " must be a boolean");
      }
    }
    for (let i = 0; i < limits.length; i++) {
      const key = limits[i];
      if (o[key] !== undefined && (!Number.isInteger(o[key]) || o[key] <= 0)) {
        throw new CoachError("COACH_INVALID_OPTIONS", "commit." + key + " must be a positive integer");
      }
    }
    const tx = {
      snapshot_version: this._snapshotVersion,
      operations: this._ops,
    };
    if (this._layers.length > 0) tx.layers = this._layers;
    if (this._blocks.length > 0) tx.blocks = this._blocks;
    if (this._textStyles.length > 0) tx.text_styles = __cloneSpecValue(this._textStyles);
    if (o.strict === true || o.strict_lossless === true) {
      tx.strict = true;
      tx.allow_lossy = false;
    } else if (o.allow_lossy === false) {
      tx.allow_lossy = false;
    } else {
      tx.allow_lossy = true;
    }
    if (o.dry_run === true) tx.dry_run = true;
    if (__isFiniteNum(o.max_operations)) tx.max_operations = o.max_operations;
    if (__isFiniteNum(o.max_entities)) tx.max_entities = o.max_entities;
    if (__isFiniteNum(o.max_geometry_budget)) tx.max_geometry_budget = o.max_geometry_budget;
    if (o.include_entities === true) tx.include_entities = true;
    if (o.include_changes === true) tx.include_changes = true;
    return __native.commitEdit(this._path, tx, outPath, this._protect);
  }
}

// Counts and page bounds are checked here so a bad one is a CoachError naming the key.
// Past Number.MAX_SAFE_INTEGER a number no longer names one integer. compiler_host/
// count_options.rs holds the native side to the same rule and throws this same error, for
// calls that reach a native entry without this wrapper; NaN and the infinities can only be
// caught here, since the JSON host bridge refuses to carry them.
function __optsObject(opts) {
  if (opts === undefined || opts === null) return {};
  if (typeof opts !== "object" || Array.isArray(opts)) {
    throw new CoachError("COACH_INVALID_OPTIONS", "InvalidArgs: opts must be an options object", {
      option: "opts", actual: typeof opts === "number" ? String(opts) : typeof opts,
      how_to_fix: "Pass an options object for opts, or null or nothing for the default."
    });
  }
  return opts;
}

function __countOptions(opts, keys) {
  opts = __optsObject(opts);
  for (const key of keys) {
    const value = opts[key];
    if (value !== undefined && value !== null && (!Number.isSafeInteger(value) || value < 0)) {
      throw new CoachError("COACH_INVALID_OPTIONS", "InvalidArgs: " + key + " must be a nonnegative integer", {
        option: key, actual: typeof value === "number" ? String(value) : typeof value,
        how_to_fix: "Pass an integer from 0 to Number.MAX_SAFE_INTEGER for " + key + ", or null or nothing for the default."
      });
    }
  }
  return opts;
}

class DrawingDoc {
  constructor(nativeHandle) {
    this._h = nativeHandle;
    this.path = nativeHandle.path;
    this.layout = nativeHandle.layout;
  }
  summary(opts) { return this._h.summary(opts || {}); }
  hiddenLayers() { return this._h.hiddenLayers(); }
  snapshotVersion() { return this._h.snapshotVersion(); }
  entities(opts) { return this._h.entities(__countOptions(opts, ["offset", "limit"])); }
  rawEntities(opts) { return this._h.rawEntities(__countOptions(opts, ["offset", "limit"])); }
  lineage(opts) { return this._h.lineage(opts || {}); }
  texts(opts) { return this._h.texts(__countOptions(opts, ["offset", "limit"])); }
  dimensions(opts) { return this._h.dimensions(opts || {}); }
  inserts(opts) { return this._h.inserts(opts || {}); }
  loops(opts) { return this._h.loops(opts || {}); }
  pointInLoop(x, y, opts) { return this._h.pointInLoop(x, y, opts || {}); }
  segments(opts) { return this._h.segments(opts || {}); }
  duplicateSegments(opts) { return this._h.duplicateSegments(opts || {}); }
  segmentRelations(opts) { return this._h.segmentRelations(opts || {}); }
  viewports(opts) { return this._h.viewports(opts || {}); }
  decompile(opts) {
    __checkKeys("decompile", opts, ["include_hidden", "include_hidden_layers", "include_entities", "include_code"]);
    return this._h.decompile(opts || {});
  }
  decompileIR(opts) { return new ConstructionIR(__native.irLoad(this._h.decompileIR(opts || {}))); }
  beginEdit() {
    if (typeof this.path === "string" && /\.pdf$/i.test(this.path)) {
      throw new CoachError(
        "UNSUPPORTED_FORMAT",
        "PDF cannot be edited in-place; materialize via cad.importPdf(pdfPath, outPath, opts) first"
      );
    }
    let units = "mm";
    try {
      const s = this._h.summary({});
      if (s && typeof s.units === "string" && s.units.length > 0 && s.units !== "unitless") {
        units = s.units;
      }
    } catch (_e) {}
    return new EditTransaction(this.path, this.snapshotVersion(), units);
  }
  inspect(opts) { return this._h.inspect(__countOptions(opts, ["max_files"])); }
  query(opts) { return this._h.query(__countOptions(opts, ["offset", "limit"])); }
  measure(opts) { return this._h.measure(__countOptions(opts, ["offset", "limit"])); }
  audit(opts) { return this._h.audit(__countOptions(opts, ["max_files"])); }
  render(out, opts) { return this._h.render(out, __optsObject(opts)); }
  saveAs(out, opts) { return this._h.saveAs(out, __optsObject(opts)); }
  annotate(out, notes, opts) { return this._h.annotate(out, notes, __optsObject(opts)); }
  close() { return this._h.close(); }
  dispose() { return this._h.close(); }
}

function coachAssert(condition, message, detail) {
  if (!condition) {
    throw new CoachError(
      "COACH_ASSERTION_FAILED",
      message || "Geometric assertion failed",
      detail
    );
  }
}

function checkAll(checks) {
  if (!Array.isArray(checks)) {
    throw new CoachError("COACH_INVALID_CHECKS", "checkAll expects an array of check functions");
  }
  const violations = [];
  for (let i = 0; i < checks.length; i++) {
    try {
      checks[i]();
    } catch (err) {
      violations.push({
        index: i,
        code: err && err.code ? err.code : "ASSERTION_ERROR",
        message: err && err.message ? err.message : String(err),
        detail: err && err.detail !== undefined ? err.detail : undefined,
      });
    }
  }
  if (violations.length > 0) {
    throw new CoachError(
      "COACH_CHECK_ALL_FAILED",
      violations.length + " of " + checks.length + " checks failed",
      { failed_count: violations.length, total: checks.length, violations: violations }
    );
  }
  return { ok: true, passed: checks.length };
}

class Sketch {
  constructor(opts) {
    this._points = [];
    this._lines = [];
    this._circles = [];
    this._arcs = [];
    this._arcIds = {};
    this._constraints = [];
    this._options = opts && typeof opts === "object" ? Object.assign({}, opts) : null;
    this._lastResult = null;
  }

  _addConstraint(base, opts) {
    const c = Object.assign({}, base);
    if (opts && typeof opts === "object") {
      if (__isFiniteNum(opts.priority)) c.priority = Math.floor(opts.priority);
      if (__isFiniteNum(opts.weight)) c.weight = opts.weight;
      if (typeof opts.label === "string" && opts.label.length > 0) c.label = opts.label;
      if (typeof opts.side === "string" && opts.side.length > 0) c.side = opts.side;
      if (__isFiniteNum(opts.x)) c.x = opts.x;
      if (__isFiniteNum(opts.y)) c.y = opts.y;
    }
    this._constraints.push(c);
    this._lastResult = null;
    return this;
  }

  point(id, x, y, opts) {
    __checkKeys("Sketch.point", opts, ["fixed", "fixedX", "fixedY"]);
    if (!__isFiniteNum(x) || !__isFiniteNum(y)) {
      throw new CoachError("COACH_INVALID_POINT", "Sketch.point coordinates must be finite numbers", {
        id: String(id),
        actual: [x, y],
      });
    }
    const o = opts || {};
    const p = { id: String(id), x: x, y: y };
    if (o.fixed) p.fixed = true;
    if (o.fixedX) p.fixedX = true;
    if (o.fixedY) p.fixedY = true;
    this._points.push(p);
    this._lastResult = null;
    return this;
  }

  line(id, p0, p1, opts) {
    const o = opts || {};
    const l = { id: String(id), p0: String(p0), p1: String(p1) };
    if (o.layer) l.layer = String(o.layer);
    this._lines.push(l);
    this._lastResult = null;
    return this;
  }

  circle(id, center, radius, opts) {
    __checkKeys("Sketch.circle", opts, ["fixedRadius", "layer"]);
    __checkPos(radius, "Sketch.circle radius");
    const o = opts || {};
    const c = { id: String(id), center: String(center), radius: radius };
    if (o.fixedRadius) c.fixedRadius = true;
    if (o.layer) c.layer = String(o.layer);
    this._circles.push(c);
    this._lastResult = null;
    return this;
  }

  arc(id, center, start, end, opts) {
    const o = opts || {};
    const sid = String(id);
    const a = { id: sid, center: String(center), start: String(start), end: String(end) };
    if (o.layer) a.layer = String(o.layer);
    this._arcs.push(a);
    this._arcIds[sid] = true;
    this._lastResult = null;
    return this;
  }

  fixed(point, xOrOpts, y, opts) {
    if (__isFiniteNum(xOrOpts) && __isFiniteNum(y)) {
      return this._addConstraint({ kind: "fixed", point: String(point), x: xOrOpts, y: y }, opts);
    }
    if (xOrOpts && typeof xOrOpts === "object") {
      return this._addConstraint({ kind: "fixed", point: String(point) }, xOrOpts);
    }
    return this._addConstraint({ kind: "fixed", point: String(point) }, opts);
  }

  coincident(p0, p1, opts) {
    return this._addConstraint({ kind: "coincident", p0: String(p0), p1: String(p1) }, opts);
  }

  concentric(c0, c1, opts) {
    return this._addConstraint({ kind: "concentric", c0: String(c0), c1: String(c1) }, opts);
  }

  distance(p0, p1, value, opts) {
    return this._addConstraint({ kind: "distance", p0: String(p0), p1: String(p1), value: value }, opts);
  }

  horizontalDistance(p0, p1, value, opts) {
    return this._addConstraint(
      { kind: "horizontalDistance", p0: String(p0), p1: String(p1), value: value },
      opts
    );
  }

  verticalDistance(p0, p1, value, opts) {
    return this._addConstraint(
      { kind: "verticalDistance", p0: String(p0), p1: String(p1), value: value },
      opts
    );
  }

  horizontal(line, opts) {
    return this._addConstraint({ kind: "horizontal", line: String(line) }, opts);
  }

  vertical(line, opts) {
    return this._addConstraint({ kind: "vertical", line: String(line) }, opts);
  }

  parallel(line0, line1, opts) {
    return this._addConstraint({ kind: "parallel", line0: String(line0), line1: String(line1) }, opts);
  }

  perpendicular(line0, line1, opts) {
    return this._addConstraint(
      { kind: "perpendicular", line0: String(line0), line1: String(line1) },
      opts
    );
  }

  angle(line0, line1, degrees, opts) {
    return this._addConstraint(
      { kind: "angle", line0: String(line0), line1: String(line1), degrees: degrees },
      opts
    );
  }

  pointsAngle(p0, p1, p2, degrees, opts) {
    return this._addConstraint(
      { kind: "pointsAngle", p0: String(p0), p1: String(p1), p2: String(p2), degrees: degrees },
      opts
    );
  }

  equalLength(line0, line1, opts) {
    return this._addConstraint(
      { kind: "equalLength", line0: String(line0), line1: String(line1) },
      opts
    );
  }

  equalRadius(c0, c1, opts) {
    return this._addConstraint({ kind: "equalRadius", c0: String(c0), c1: String(c1) }, opts);
  }

  radius(target, value, opts) {
    const tid = String(target);
    const base = this._arcIds[tid]
      ? { kind: "radius", arc: tid, value: value }
      : { kind: "radius", circle: tid, value: value };
    return this._addConstraint(base, opts);
  }

  midpoint(line, point, opts) {
    return this._addConstraint({ kind: "midpoint", line: String(line), point: String(point) }, opts);
  }

  pointLineDistance(point, line, value, opts) {
    return this._addConstraint(
      { kind: "pointLineDistance", point: String(point), line: String(line), value: value },
      opts
    );
  }

  symmetric(axis, p0, p1, opts) {
    return this._addConstraint(
      { kind: "symmetric", axis: String(axis), p0: String(p0), p1: String(p1) },
      opts
    );
  }

  tangent(line, circle, optsOrSide) {
    const o = typeof optsOrSide === "string" ? { side: optsOrSide } : optsOrSide;
    return this._addConstraint(
      { kind: "lineTangentToCircle", line: String(line), circle: String(circle) },
      o
    );
  }

  circleTangent(c0, c1, optsOrSide) {
    const o = typeof optsOrSide === "string" ? { side: optsOrSide } : optsOrSide;
    return this._addConstraint(
      { kind: "circleTangentToCircle", c0: String(c0), c1: String(c1) },
      o
    );
  }

  pointOnArc(arc, point, opts) {
    return this._addConstraint({ kind: "pointOnArc", arc: String(arc), point: String(point) }, opts);
  }

  arcLength(arc, value, opts) {
    return this._addConstraint({ kind: "arcLength", arc: String(arc), value: value }, opts);
  }

  arcAngle(arc, degrees, opts) {
    return this._addConstraint({ kind: "arcAngle", arc: String(arc), degrees: degrees }, opts);
  }

  toSpec() {
    const spec = {
      points: this._points,
      lines: this._lines,
      circles: this._circles,
      arcs: this._arcs,
      constraints: this._constraints,
    };
    if (this._options) spec.options = this._options;
    return spec;
  }

  solve() {
    const res = __native.solveSketch(this.toSpec());
    this._lastResult = res;
    return res;
  }

  emitTo(doc, opts) {
    if (!doc || typeof doc.line !== "function") {
      throw new CoachError("COACH_INVALID_DRAWING", "Sketch.emitTo(doc) requires a cad.Drawing instance");
    }
    const res = this._lastResult || this.solve();
    if (!res || !res.ok) {
      throw new CoachError(
        "COACH_SKETCH_NOT_SOLVED",
        "Sketch did not converge before emitTo()",
        { dof: res ? res.dof : null, error: res ? res.error : null }
      );
    }
    const o = opts || {};
    const prims = Array.isArray(res.primitives) ? res.primitives : [];
    for (let i = 0; i < prims.length; i++) {
      const p = prims[i];
      const pOpts = {};
      if (p.layer || o.layer) pOpts.layer = p.layer || o.layer;
      if (__isFiniteNum(o.color)) pOpts.color = o.color;
      if (o.linetype) pOpts.linetype = o.linetype;
      if (o.lineweight !== undefined) pOpts.lineweight = o.lineweight;
      if (p.id) pOpts.id = p.id;
      if (p.type === "line") {
        doc.line(p.from, p.to, pOpts);
      } else if (p.type === "circle") {
        doc.circle(p.center, p.radius, pOpts);
      } else if (p.type === "arc") {
        doc.arc(p.center, p.radius, p.start_deg, p.end_deg, pOpts);
      }
    }
    return doc;
  }
}

class ConstructionIR {
  constructor(handleOrOpts) {
    if (handleOrOpts && handleOrOpts.__cad_handle_type === "ConstructionIR") {
      this._h = handleOrOpts;
    } else {
      this._h = __native.irCreate(handleOrOpts || {});
    }
    this.units = this._h.units || "mm";
  }

  _buildNode(id, kind, spec, opts) {
    const o = opts || {};
    const node = {
      id: String(id),
      kind: kind,
      spec: spec,
    };
    const layer = o.layer !== undefined ? o.layer : (spec && typeof spec === "object" ? spec.layer : undefined);
    if (layer !== undefined && layer !== null) node.layer = String(layer);
    const deps = o.depends_on || o.dependsOn;
    if (Array.isArray(deps)) node.depends_on = deps.map(String);
    if (o.protected) node.protected = true;
    return node;
  }

  param(name, value) {
    this._h.param(String(name), value);
    return this;
  }

  params(obj) {
    this._h.setParams(obj);
    return this;
  }

  primitive(id, spec, opts) {
    this._h.addNode(this._buildNode(id, "primitive", spec, opts));
    return this;
  }

  sketch(id, sketchOrSpec, opts) {
    const spec = sketchOrSpec && typeof sketchOrSpec.toSpec === "function"
      ? sketchOrSpec.toSpec()
      : sketchOrSpec;
    this._h.addNode(this._buildNode(id, "sketch", spec, opts));
    return this;
  }

  polarPattern(id, spec, opts) {
    this._h.addNode(this._buildNode(id, "polar_pattern", spec, opts));
    return this;
  }

  linearPattern(id, spec, opts) {
    this._h.addNode(this._buildNode(id, "linear_pattern", spec, opts));
    return this;
  }

  assert(id, spec, opts) {
    this._h.addNode(this._buildNode(id, "assert", spec, opts));
    return this;
  }

  addNode(nodeSpec) { return this._h.addNode(nodeSpec); }
  removeNode(id, opts) { return this._h.removeNode(String(id), opts || {}); }
  evaluate() { return this._h.evaluate(); }
  patchParams(updates, opts) { return this._h.patchParams(updates, opts || {}); }
  patchNode(id, nodeSpec, opts) { return this._h.patchNode(String(id), nodeSpec, opts || {}); }
  inspect() { return this._h.inspect(); }
  toJSON() { return this._h.toJSON(); }
  flatten() { return this._h.flatten(); }
  compileTo(outputPath) { return this._h.compileTo(outputPath); }
  dispose() { return this._h.dispose(); }
  close() { return this._h.dispose(); }
}

class Path {
  constructor(startPt) {
    const s = __checkPt(startPt, "path.start");
    this._start = s;
    this._cur = s;
    this._segments = [];
    this._closed = false;
  }

  _requireOpen() {
    if (this._closed) {
      throw new CoachError("COACH_PATH_CLOSED", "cannot append segments after Path.close()");
    }
  }

  lineTo(pt) {
    this._requireOpen();
    const to = __checkPt(pt, "path.lineTo");
    this._segments.push({ type: "line", to: to });
    this._cur = to;
    return this;
  }

  bulgeTo(pt, bulge) {
    this._requireOpen();
    const to = __checkPt(pt, "path.bulgeTo");
    if (!__isFiniteNum(bulge)) {
      throw new CoachError("COACH_INVALID_BULGE", "path.bulgeTo requires finite bulge");
    }
    this._segments.push({ type: "bulge", to: to, bulge: bulge });
    this._cur = to;
    return this;
  }

  arcTo(center, radius, startDeg, endDeg, ccw) {
    this._requireOpen();
    const c = __checkPt(center, "path.arcTo.center");
    if (!__isFiniteNum(radius) || radius <= 0 || !__isFiniteNum(startDeg) || !__isFiniteNum(endDeg)) {
      throw new CoachError("COACH_INVALID_ARC", "path.arcTo requires positive radius and finite angles");
    }
    const isCcw = ccw !== false;
    const rad = endDeg * Math.PI / 180;
    const end = [c[0] + radius * Math.cos(rad), c[1] + radius * Math.sin(rad)];
    this._segments.push({ type: "arc", center: c, radius: radius, start_deg: startDeg, end_deg: endDeg, ccw: isCcw, to: end });
    this._cur = end;
    return this;
  }

  quadTo(ctrl, endPt) {
    this._requireOpen();
    const c = __checkPt(ctrl, "path.quadTo.ctrl");
    const to = __checkPt(endPt, "path.quadTo.to");
    this._segments.push({ type: "quad", ctrl: c, to: to });
    this._cur = to;
    return this;
  }

  cubicTo(c1, c2, endPt) {
    this._requireOpen();
    const p1 = __checkPt(c1, "path.cubicTo.c1");
    const p2 = __checkPt(c2, "path.cubicTo.c2");
    const to = __checkPt(endPt, "path.cubicTo.to");
    this._segments.push({ type: "cubic", c1: p1, c2: p2, to: to });
    this._cur = to;
    return this;
  }

  close() {
    if (this._closed) return this;
    if (this._segments.length === 0) {
      throw new CoachError("COACH_EMPTY_PATH", "cannot close an empty Path");
    }
    const dx = this._cur[0] - this._start[0];
    const dy = this._cur[1] - this._start[1];
    if (dx * dx + dy * dy > 1e-18) {
      this._segments.push({ type: "line", to: [this._start[0], this._start[1]] });
      this._cur = [this._start[0], this._start[1]];
    }
    this._closed = true;
    return this;
  }

  isClosed() {
    return this._closed;
  }

  // Hatch edges use the DXF convention: a clockwise arc stores its angles mirrored about the X axis.
  toEdges() {
    const edges = [];
    function pushArc(center, radius, startDeg, endDeg, ccw) {
      const sign = ccw ? 1 : -1;
      edges.push({ type: "arc", center: center, radius: radius, start_deg: sign * startDeg, end_deg: sign * endDeg, ccw: ccw });
    }
    let cur = this._start;
    for (let i = 0; i < this._segments.length; i++) {
      const s = this._segments[i];
      if (s.type === "line") {
        edges.push({ type: "line", from: cur, to: s.to });
      } else if (s.type === "arc") {
        pushArc(s.center, s.radius, s.start_deg, s.end_deg, s.ccw);
      } else if (s.type === "bulge") {
        if (Math.abs(s.bulge) <= 1e-12) {
          edges.push({ type: "line", from: cur, to: s.to });
        } else {
          const dx = s.to[0] - cur[0];
          const dy = s.to[1] - cur[1];
          const d = Math.hypot(dx, dy);
          const sweep = 4 * Math.atan(s.bulge);
          const half = sweep * 0.5;
          const r = (d * 0.5) / Math.abs(Math.sin(half));
          const ap = (d * 0.5) / Math.tan(half);
          const cx = 0.5 * (cur[0] + s.to[0]) - (dy / d) * ap;
          const cy = 0.5 * (cur[1] + s.to[1]) + (dx / d) * ap;
          const a0 = Math.atan2(cur[1] - cy, cur[0] - cx) * 180 / Math.PI;
          const a1 = Math.atan2(s.to[1] - cy, s.to[0] - cx) * 180 / Math.PI;
          pushArc([cx, cy], r, a0, a1, s.bulge > 0);
        }
      } else if (s.type === "quad") {
        edges.push({ type: "spline", degree: 2, control_points: [cur, s.ctrl, s.to], knots: [0, 0, 0, 1, 1, 1], closed: false });
      } else if (s.type === "cubic") {
        edges.push({ type: "spline", degree: 3, control_points: [cur, s.c1, s.c2, s.to], knots: [0, 0, 0, 0, 1, 1, 1, 1], closed: false });
      }
      cur = s.to;
    }
    return { edges: edges };
  }

  toBulgePolyline(opts) {
    const o = opts || {};
    if (!__isFiniteNum(o.maxError) || o.maxError <= 0) {
      throw new CoachError("COACH_INVALID_TOLERANCE", "Path.toBulgePolyline requires explicit positive { maxError }");
    }
    return __native.cubicToBulges({ start: this._start, segments: this._segments, closed: this._closed }, o.maxError);
  }

  toPolygon(opts) {
    const o = opts || {};
    if (!__isFiniteNum(o.maxSagitta) || o.maxSagitta <= 0) {
      throw new CoachError("COACH_INVALID_TOLERANCE", "Path.toPolygon requires explicit positive { maxSagitta }");
    }
    const tol = o.maxSagitta;
    const bp = this.toBulgePolyline({ maxError: tol });
    const out = [];
    const n = bp.points.length;
    const segCount = bp.closed ? n : n - 1;
    for (let i = 0; i < segCount; i++) {
      const p0 = bp.points[i];
      const p1 = bp.points[(i + 1) % n];
      const b = bp.bulges[i] || 0;
      out.push(p0);
      if (Math.abs(b) > 1e-12) {
        const dx = p1[0] - p0[0];
        const dy = p1[1] - p0[1];
        const chord = Math.hypot(dx, dy);
        if (chord > 1e-12) {
          const sweep = 4 * Math.atan(b);
          const half = sweep * 0.5;
          const r = (chord * 0.5) / Math.abs(Math.sin(half));
          const ratio = tol / r;
          const maxStep = ratio >= 1 ? Math.abs(sweep) : 2 * Math.acos(1 - ratio);
          const steps = Math.max(1, Math.ceil(Math.abs(sweep) / Math.max(maxStep, 1e-6)));
          if (steps > 1) {
            const ap = (chord * 0.5) / Math.tan(half);
            const cx = 0.5 * (p0[0] + p1[0]) - (dy / chord) * ap;
            const cy = 0.5 * (p0[1] + p1[1]) + (dx / chord) * ap;
            const a0 = Math.atan2(p0[1] - cy, p0[0] - cx);
            for (let s = 1; s < steps; s++) {
              const a = a0 + sweep * (s / steps);
              out.push([cx + r * Math.cos(a), cy + r * Math.sin(a)]);
            }
          }
        }
      }
    }
    if (!bp.closed && n > 0) out.push(bp.points[n - 1]);
    return out;
  }
}

// The writer accepts either all point rings or all edge loops. When a Path
// and a point ring are combined, keep curves by converting only the rings.
function __hatchRingEdges(ring, bulges) {
  if (!Array.isArray(ring) || ring.length < 2 ||
      (bulges !== undefined && (!Array.isArray(bulges) || bulges.length !== ring.length))) {
    throw new CoachError("COACH_INVALID_HATCH", "Expected a hatch ring with one optional bulge per vertex");
  }
  const path = new Path(ring[0]);
  for (let i = 0; i < ring.length; i++) {
    const from = ring[i];
    const to = ring[(i + 1) % ring.length];
    if (!Array.isArray(from) || !Array.isArray(to)) {
      throw new CoachError("COACH_INVALID_HATCH", "Hatch rings require coordinate pairs");
    }
    // A repeated closing vertex must not produce a zero-length line.
    if (from[0] === to[0] && from[1] === to[1]) continue;
    if (bulges === undefined) path.lineTo(to);
    else path.bulgeTo(to, bulges[i]);
  }
  const edges = path.toEdges().edges;
  if (edges.length < 2 || (edges.length === 2 && edges.every(e => e.type === "line"))) {
    throw new CoachError("COACH_INVALID_HATCH", "A straight hatch ring needs at least three vertices");
  }
  return edges;
}

function __hatchLoops(boundary, opts, key, alias) {
  let loops = [];
  for (const source of [boundary, opts]) {
    if (alias && source[key] !== undefined && source[alias] !== undefined) {
      throw new CoachError("COACH_INVALID_HATCH", "Supply only one of " + key + " and " + alias);
    }
    const value = alias && source[key] === undefined ? source[alias] : source[key];
    if (value === undefined) continue;
    if (!Array.isArray(value)) throw new CoachError("COACH_INVALID_HATCH", key + " must be an array");
    loops = loops.concat(value);
  }
  return loops;
}

function __hasGeometricHoles(boundary, opts) {
  return __hatchLoops(boundary, opts, "holes").length > 0 ||
    __hatchLoops(boundary, opts, "hole_edges", "holeEdges").length > 0 ||
    __hatchLoops(boundary, opts, "hole_bulges", "holeBulges").length > 0;
}

function __hatchGeometry(boundary, opts) {
  const points = boundary.points || boundary.exterior;
  const bulges = boundary.bulges || opts.bulges;
  const holes = __hatchLoops(boundary, opts, "holes");
  const holeBulges = __hatchLoops(boundary, opts, "hole_bulges", "holeBulges");
  const holeEdges = __hatchLoops(boundary, opts, "hole_edges", "holeEdges");
  if (holeBulges.length > 0 && holeBulges.length !== holes.length) {
    throw new CoachError("COACH_INVALID_HATCH", "hole_bulges length must match holes length");
  }
  if (!boundary.edges && !holeEdges.length) {
    const ent = { points: points };
    if (bulges !== undefined) ent.bulges = bulges;
    if (holes.length) ent.holes = holes;
    if (holeBulges.length) ent.hole_bulges = holeBulges;
    __native.checkHatch(ent);
    ent.type = "hatch";
    return ent;
  }
  const edges = boundary.edges || __hatchRingEdges(points, bulges);
  for (let i = 0; i < holes.length; i++) {
    holeEdges.push(__hatchRingEdges(holes[i], holeBulges[i]));
  }
  const ent = { edges: edges };
  if (holeEdges.length) ent.hole_edges = holeEdges;
  __native.checkHatch(ent);
  ent.type = "hatch";
  return ent;
}

function __isPath(v) {
  return v instanceof Path;
}

class EditHistory {
  constructor(targetPath, journalDir, initialStatus) {
    this.path = String(targetPath);
    this.journalDir = journalDir ? String(journalDir) : undefined;
    this._lastStatus = initialStatus || null;
  }

  _baseOpts(extra) {
    const o = Object.assign({}, extra || {});
    if (this.journalDir !== undefined) o.journalDir = this.journalDir;
    return o;
  }

  status() {
    this._lastStatus = __native.historyOp("status", this.path, this._baseOpts());
    return this._lastStatus;
  }

  canUndo() {
    return !!this.status().can_undo;
  }

  canRedo() {
    return !!this.status().can_redo;
  }

  apply(labelOrFn, maybeFn, maybeOpts) {
    let label = undefined;
    let editFn;
    let commitOpts;
    if (typeof labelOrFn === "function") {
      editFn = labelOrFn;
      commitOpts = maybeFn || {};
    } else if (typeof labelOrFn === "string" && typeof maybeFn === "function") {
      label = labelOrFn;
      editFn = maybeFn;
      commitOpts = maybeOpts || {};
    } else {
      throw new CoachError(
        "COACH_INVALID_ARGUMENT",
        "EditHistory.apply expects (fn, opts?) or (label, fn, opts?)"
      );
    }
    if (commitOpts && commitOpts.dry_run === true) {
      throw new CoachError(
        "COACH_INVALID_ARGUMENT",
        "EditHistory.apply commits persistent checkpoints and does not accept dry_run: true"
      );
    }
    const prep = __native.historyOp("prepareStep", this.path, this._baseOpts());
    let committed = false;
    try {
      const doc = new DrawingDoc(__native.open(this.path, {}));
      let tx;
      try {
        tx = doc.beginEdit();
        editFn(tx, doc);
      } finally {
        doc.close();
      }
      const res = tx.commit(prep.stage_path, commitOpts);
      if (!res || res.published === false) {
        throw new CoachError(
          "COACH_HISTORY_NOT_PUBLISHED",
          "EditTransaction did not publish a stage checkpoint",
          res
        );
      }
      committed = true;
      const st = __native.historyOp(
        "finalizeStep",
        this.path,
        this._baseOpts({
          stageFile: prep.stage_file,
          baseRev: prep.base_rev,
          label: label,
        })
      );
      this._lastStatus = st;
      return Object.assign({}, st, { edit: res });
    } catch (err) {
      // Only the successful commit above establishes ownership of the stage.
      // A callback or another writer may have occupied the path in the meantime.
      if (committed && prep.stage_file) {
        try {
          __native.historyOp("abortStep", this.path, this._baseOpts({ stageFile: prep.stage_file }));
        } catch (_ignore) {}
      }
      throw err;
    }
  }

  undo() {
    this._lastStatus = __native.historyOp("undo", this.path, this._baseOpts());
    return this._lastStatus;
  }

  redo() {
    this._lastStatus = __native.historyOp("redo", this.path, this._baseOpts());
    return this._lastStatus;
  }
}

function createHistory(targetPath, opts) {
  const o = opts || {};
  const journalDir = o.journalDir || o.journal_dir;
  const initOpts = {};
  if (journalDir !== undefined) initOpts.journalDir = journalDir;
  if (o.reset === true) initOpts.reset = true;
  if (typeof o.label === "string") initOpts.label = o.label;
  const st = __native.historyOp("init", targetPath, initOpts);
  return new EditHistory(targetPath, journalDir, st);
}

function openHistory(targetPath, opts) {
  const o = opts || {};
  const journalDir = o.journalDir || o.journal_dir;
  const openOpts = {};
  if (journalDir !== undefined) openOpts.journalDir = journalDir;
  const st = __native.historyOp("open", targetPath, openOpts);
  return new EditHistory(targetPath, journalDir, st);
}

return {
  Drawing: Drawing,
  EditTransaction: EditTransaction,
  EditHistory: EditHistory,
  EntityRef: EntityRef,
  Path: Path,
  CoachError: CoachError,
  Sketch: Sketch,
  ConstructionIR: ConstructionIR,
  snap: snap,
  open: function (path, opts) {
    __checkKeys("open", opts, ["layout", "auto_rotate", "include_hidden", "include_hidden_layers", "max_file_bytes"]);
    return new DrawingDoc(__native.open(path, __optsObject(opts)));
  },
  createHistory: createHistory,
  openHistory: openHistory,
  inspect: function (path, opts) { return __native.inspect(path, __countOptions(opts, ["max_files"])); },
  query: function (path, opts) { return __native.query(path, __countOptions(opts, ["offset", "limit"])); },
  measure: function (path, opts) { return __native.measure(path, __countOptions(opts, ["offset", "limit"])); },
  audit: function (path, opts) { return __native.audit(path, __countOptions(opts, ["max_files"])); },
  diff: function (a, b, opts) { return __native.diff(a, b, __optsObject(opts)); },
  render: function (path, out, opts) { return __native.render(path, out, __optsObject(opts)); },
  create: function (spec, out, opts) { return __native.compileDrawing(spec, out, opts || {}); },
  importPdf: function (pdfPath, outPath, opts) { return __native.importPdf(pdfPath, outPath, __optsObject(opts)); },
  edit: function (path, tx, out, opts) { return __native.commitEdit(path, tx, out, opts || null); },
  annotate: function (path, out, notes, opts) { return __native.annotate(path, out, notes, __optsObject(opts)); },
  assert: coachAssert,
  checkAll: checkAll,
  assertProtected: function (beforePath, afterPath, opts) {
    return __native.assertProtected(beforePath, afterPath, opts || {});
  },
  polarPoints: polarPoints,
  axisGrid: axisGrid,
  solveSketch: function (spec) { return __native.solveSketch(spec); },
  loadIR: function (json) { return new ConstructionIR(__native.irLoad(json)); },
  offsetPolygon: offsetPolygon,
  booleanPolygons: booleanPolygons,
  layoutLabels: layoutLabels,
  place: place,
  match: match,
  exportXlsx: exportXlsx,
  dts: function () { return __native.dts(); },
  help: function (topic) { return __native.help(topic === undefined || topic === null ? "" : String(topic)); },
};
