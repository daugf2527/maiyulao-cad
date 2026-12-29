const SUB_COUNT_MASK = 0x3fff_ffff

export type BinClip = { parentIdx: number; rule: 'evenodd' | 'nonzero'; rings: Float32Array[] }
export type BinStyle = {
  stroke: string | null
  strokeAlpha: number
  fill: string | null
  fillAlpha: number
  fillRule: 'evenodd' | 'nonzero'
  strokeWidth: number
  isWeight: boolean
  nonScaling: boolean
  buttCap: boolean
  dash: number[] | null
}
export type BinBatch = {
  orderSeq: number
  layerIdx: number
  styleIdx: number
  clipIdx: number
  x0: number
  y0: number
  x1: number
  y1: number
  subpaths: Uint32Array
  coords: Float32Array
}
export type BinText = {
  orderSeq: number
  layerIdx: number
  align: CanvasTextAlign
  underline: boolean
  clipIdx: number
  color: string
  alpha: number
  x: number
  y: number
  fontSize: number
  textLength: number
  rotDeg: number
  rotCx: number
  rotCy: number
  x0: number
  y0: number
  x1: number
  y1: number
  text: string
}
export type DrawBinaryScene = {
  width: number
  height: number
  elements: number
  rtcX: number
  rtcY: number
  layers: string[]
  clips: BinClip[]
  styles: BinStyle[]
  batches: BinBatch[]
  texts: BinText[]
}

/** Build a single `Path2D` from a packed tile-batch of polylines and circles. */
export function compileBatchPath(subpaths: Uint32Array, coords: Float32Array): Path2D {
  const path = new Path2D()
  let c = 0
  for (let i = 0; i < subpaths.length; i += 1) {
    const tag = subpaths[i]!
    const kind = tag >>> 30
    if (kind === 2) {
      if (c + 3 > coords.length) throw new Error('Invalid draw binary: circle coords out of bounds')
      const cx = coords[c]!
      const cy = coords[c + 1]!
      const r = coords[c + 2]!
      path.moveTo(cx + r, cy)
      path.arc(cx, cy, r, 0, Math.PI * 2)
      c += 3
    } else {
      const n = tag & SUB_COUNT_MASK
      if (c + n * 2 > coords.length) throw new Error('Invalid draw binary: polyline coords out of bounds')
      if (n >= 2) {
        path.moveTo(coords[c]!, coords[c + 1]!)
        for (let k = 1; k < n; k += 1) path.lineTo(coords[c + k * 2]!, coords[c + k * 2 + 1]!)
        if (kind === 1) path.closePath()
      }
      c += n * 2
    }
  }
  return path
}
