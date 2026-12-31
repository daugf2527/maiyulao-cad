export type Bounds = [x0: number, y0: number, x1: number, y1: number]

const NAMED_ENTITIES: Record<string, string> = {
  amp: '&',
  lt: '<',
  gt: '>',
  quot: '"',
  apos: "'",
}

/** Unescape XML named and numeric entities produced by `escape_xml` in `svg_labels.rs`. */
export function decodeXml(raw: string): string {
  if (!raw.includes('&')) return raw
  return raw.replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos);/gi, (full, ent: string) => {
    const named = NAMED_ENTITIES[ent.toLowerCase()]
    if (named !== undefined) return named
    if (ent.startsWith('#x') || ent.startsWith('#X')) {
      const code = Number.parseInt(ent.slice(2), 16)
      return Number.isFinite(code) && code >= 0 && code <= 0x10ffff ? String.fromCodePoint(code) : full
    }
    if (ent.startsWith('#')) {
      const code = Number.parseInt(ent.slice(1), 10)
      return Number.isFinite(code) && code >= 0 && code <= 0x10ffff ? String.fromCodePoint(code) : full
    }
    return full
  })
}

const PATH_TOKEN_RE = /([MLHVCSQTAZ])|(-?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)/gi

/** Conservative sheet-space bounding box of an SVG path `d` string. */
export function pathBbox(d: string): Bounds {
  let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity]
  let [cx, cy, sx, sy] = [0, 0, 0, 0]
  const mark = (x: number, y: number) => {
    if (x < x0) x0 = x
    if (x > x1) x1 = x
    if (y < y0) y0 = y
    if (y > y1) y1 = y
  }
  let cmd = 'M'
  const nums: number[] = []
  const flush = () => {
    if (cmd === 'M' || cmd === 'L' || cmd === 'T') {
      for (let i = 0; i + 1 < nums.length; i += 2) {
        cx = nums[i]!
        cy = nums[i + 1]!
        if (cmd === 'M' && i === 0) [sx, sy] = [cx, cy]
        mark(cx, cy)
      }
    } else if (cmd === 'm' || cmd === 'l' || cmd === 't') {
      for (let i = 0; i + 1 < nums.length; i += 2) {
        cx += nums[i]!
        cy += nums[i + 1]!
        if (cmd === 'm' && i === 0) [sx, sy] = [cx, cy]
        mark(cx, cy)
      }
    } else if (cmd === 'H') {
      for (const v of nums) mark((cx = v), cy)
    } else if (cmd === 'h') {
      for (const v of nums) mark((cx += v), cy)
    } else if (cmd === 'V') {
      for (const v of nums) mark(cx, (cy = v))
    } else if (cmd === 'v') {
      for (const v of nums) mark(cx, (cy += v))
    } else if (cmd === 'C' || cmd === 'Q' || cmd === 'S') {
      const step = cmd === 'C' ? 6 : 4
      for (let i = 0; i + step - 1 < nums.length; i += step) {
        for (let j = 0; j < step; j += 2) mark(nums[i + j]!, nums[i + j + 1]!)
        cx = nums[i + step - 2]!
        cy = nums[i + step - 1]!
      }
    } else if (cmd === 'c' || cmd === 'q' || cmd === 's') {
      const step = cmd === 'c' ? 6 : 4
      for (let i = 0; i + step - 1 < nums.length; i += step) {
        for (let j = 0; j < step; j += 2) mark(cx + nums[i + j]!, cy + nums[i + j + 1]!)
        cx += nums[i + step - 2]!
        cy += nums[i + step - 1]!
      }
    } else if (cmd === 'A' || cmd === 'a') {
      for (let i = 0; i + 6 < nums.length; i += 7) {
        const [rx, ry] = [Math.abs(nums[i]!), Math.abs(nums[i + 1]!)]
        const nx = cmd === 'A' ? nums[i + 5]! : cx + nums[i + 5]!
        const ny = cmd === 'A' ? nums[i + 6]! : cy + nums[i + 6]!
        mark(cx - rx, cy - ry)
        mark(cx + rx, cy + ry)
        mark(nx - rx, ny - ry)
        mark(nx + rx, ny + ry)
        cx = nx
        cy = ny
      }
    } else if (cmd === 'Z' || cmd === 'z') {
      cx = sx
      cy = sy
    }
    nums.length = 0
  }
  PATH_TOKEN_RE.lastIndex = 0
  let match: RegExpExecArray | null
  while ((match = PATH_TOKEN_RE.exec(d)) !== null) {
    if (match[1]) {
      flush()
      cmd = match[1]
    } else {
      nums.push(Number(match[2]))
    }
  }
  flush()
  return x0 <= x1 && Number.isFinite(x0) && Number.isFinite(x1) ? [x0, y0, x1, y1] : [-1e9, -1e9, 1e9, 1e9]
}

export function textBounds(x: number, y: number, fs: number, width: number, rotDeg: number, cx: number, cy: number): Bounds {
  const pad = Math.max(fs * 0.5, 2)
  const local: Bounds = [x - width - pad, y - fs * 1.3 - pad, x + width + pad, y + fs * 0.5 + pad]
  if (Math.abs(rotDeg) <= 0.5) return local
  const rad = (rotDeg * Math.PI) / 180
  const [cos, sin] = [Math.cos(rad), Math.sin(rad)]
  const pts: [number, number][] = [[local[0], local[1]], [local[2], local[1]], [local[2], local[3]], [local[0], local[3]]]
  let [x0, y0, x1, y1] = [Infinity, Infinity, -Infinity, -Infinity]
  for (const [px, py] of pts) {
    const [dx, dy] = [px - cx, py - cy]
    const rx = cx + dx * cos - dy * sin
    const ry = cy + dx * sin + dy * cos
    if (rx < x0) x0 = rx
    if (rx > x1) x1 = rx
    if (ry < y0) y0 = ry
    if (ry > y1) y1 = ry
  }
  return [x0, y0, x1, y1]
}
