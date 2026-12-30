import type { Box, Edge, Point, SnapGeometry } from '../../shared/types.ts'
import { boxAround } from '../../shared/box.ts'
import { edgeIndexOf, isShown, type EdgeIndex, type IndexedEdge, type LeftOut } from './edgeIndex.ts'
import { boxOf, crossings, gapTo, heading, isArc, nearestShare, partOf, pointAt, reaches, ROUNDING, shareOf, toPoint, toVec } from './edges.ts'
import { distance } from './points.ts'
import { regionFinder, type RegionFinder } from './region.ts'

/** An object made of exact edges, in order. The CLI can cut, extend and offset these four kinds (`Path::new` in path.rs). */
export type Curve = { handle_hex: string; etype: string; layer: string; closed: boolean; edges: Edge[] }
const CURVES = new Set(['LINE', 'LWPOLYLINE', 'ARC', 'CIRCLE'])

/** A place on a curve: the number of the edge, plus the share of that edge. */
export type Near = { place: number; at: Point; gap: number }

export function nearestOn({ edges }: Curve, p: Point): Near {
  let best: Near = { place: 0, at: p, gap: Infinity }
  edges.forEach((edge, i) => {
    const share = nearestShare(edge, p)
    const at = pointAt(edge, share)
    const gap = distance(p, at)
    if (gap < best.gap) best = { place: i + share, at, gap }
  })
  return best
}

/** The edges between two places. On a closed curve `to` may be more than the number of edges, to go past the start. */
export function between({ edges }: Curve, from: number, to: number): Edge[] {
  const parts: Edge[] = []
  for (let i = Math.floor(from); i < to; i += 1) {
    const [start, end] = [Math.max(0, from - i), Math.min(1, to - i)]
    if (end - start > ROUNDING) parts.push(partOf(edges[i % edges.length]!, start, end))
  }
  return parts
}

/** Where another object crosses a curve. */
export type Cut = { place: number; by: string }
/** How an end of a curve can go on, and the object that stops it. */
export type Extension = { edge: Edge; by: string }
export type CurveFinder = {
  /** The curve closest to a point. `changing` is one that the CLI is still working on. */
  curveAt: (at: Point, reach: number) => Curve | 'changing' | null
  /** Every place where it can be cut, in order. The two ends do not count. */
  cutsOf: (curve: Curve) => Cut[]
  extensionOf: (curve: Curve, end: 'start' | 'end') => Extension | null
  /** The curves that a straight line between two points crosses, and where. */
  crossedBy: (from: Point, to: Point) => { curve: Curve; at: Point }[]
  regionAt: RegionFinder
}

/** From the end of an edge as far as the drawing goes, in the direction that it has there. */
function beyond(edge: Edge): Box {
  if (isArc(edge)) return boxAround(toPoint(edge.center), edge.radius)
  const { x, y } = pointAt(edge, 1)
  const [dx, dy] = heading(edge, 1)
  return [dx < 0 ? -Infinity : x, dy < 0 ? -Infinity : y, dx > 0 ? Infinity : x, dy > 0 ? Infinity : y]
}
const reversed = (edge: Edge): Edge =>
  isArc(edge) ? { ...edge, start: edge.start + edge.sweep, sweep: -edge.sweep } : { a: edge.b, b: edge.a }

/** Answers what a pointer over the drawing needs. Each answer is kept, because the pointer stays on one curve for a while. */
export function curveFinder(geometry: SnapGeometry, leftOut: LeftOut): CurveFinder {
  let cachedIndex: EdgeIndex | undefined
  const getIndex = () => (cachedIndex ??= edgeIndexOf(geometry))
  const isCurve = ({ owner }: IndexedEdge) => CURVES.has(getIndex().objects[owner]!.etype)
  const curves = new Map<number, Curve>()
  const curveOf = ({ owner, layer }: IndexedEdge): Curve => {
    const idx = getIndex()
    const curve = curves.get(owner) ?? { ...idx.objects[owner]!, layer: idx.layers[layer]!, edges: idx.edgesOf(owner) }
    curves.set(owner, curve)
    return curve
  }
  /** The edges of other curves near a box. */
  const others = (curve: Curve, area: Box) => {
    const idx = getIndex()
    return idx.edgesIn(area).filter((edge) => isCurve(edge) && isShown(idx, leftOut, edge) && idx.objects[edge.owner]!.handle_hex !== curve.handle_hex)
  }
  const handleOf = ({ owner }: IndexedEdge) => getIndex().objects[owner]!.handle_hex

  const cuts = new Map<Curve, Cut[]>()
  const findCuts = (curve: Curve): Cut[] => {
    const all = curve.edges.flatMap((edge, i) =>
      others(curve, boxOf(edge)).flatMap((other) =>
        crossings(edge, other).map((at): Cut => ({ place: i + Math.min(1, Math.max(0, shareOf(edge, at))), by: handleOf(other) })),
      ),
    )
    const end = curve.edges.length
    return all
      .map((cut) => (curve.closed && end - cut.place <= ROUNDING ? { ...cut, place: 0 } : cut))
      .filter(({ place }) => curve.closed || (place > ROUNDING && end - place > ROUNDING))
      .sort((a, b) => a.place - b.place)
  }

  const extensions = new Map<string, Extension | null>()
  const findExtension = (curve: Curve, end: 'start' | 'end'): Extension | null => {
    if (curve.closed) return null
    const last = end === 'end' ? curve.edges.at(-1)! : reversed(curve.edges[0]!)
    let best: { share: number; by: string } | null = null
    for (const other of others(curve, beyond(last))) {
      for (const at of reaches(last, other)) {
        const share = shareOf(last, at)
        if (share > 1 + ROUNDING && share < (best?.share ?? Infinity)) best = { share, by: handleOf(other) }
      }
    }
    return best && { edge: partOf(last, 1, best.share), by: best.by }
  }

  let findRegion: RegionFinder | undefined

  return {
    crossedBy: (from, to) => {
      const idx = getIndex()
      const line = { a: toVec(from), b: toVec(to) }
      return idx.edgesIn(boxOf(line))
        .filter((edge) => isCurve(edge) && isShown(idx, leftOut, edge))
        .flatMap((edge) => crossings(line, edge).map((at) => ({ curve: curveOf(edge), at })))
    },
    // Prepared for the first fill only, because most drawings never get one.
    regionAt: (at) => (findRegion ??= regionFinder(getIndex(), leftOut))(at),
    curveAt: (at, reach) => {
      const idx = getIndex()
      let best: IndexedEdge | null = null
      let gap = reach
      for (const edge of idx.edgesIn(boxAround(at, reach))) {
        if (!isCurve(edge) || leftOut.hidden.has(idx.layers[edge.layer]!)) continue
        const away = gapTo(edge, at)
        if (away <= gap) [best, gap] = [edge, away]
      }
      if (!best) return null
      return leftOut.gone.has(handleOf(best)) ? 'changing' : curveOf(best)
    },
    cutsOf: (curve) => {
      const found = cuts.get(curve) ?? findCuts(curve)
      cuts.set(curve, found)
      return found
    },
    extensionOf: (curve, end) => {
      const key = `${curve.handle_hex} ${end}`
      const found = extensions.has(key) ? extensions.get(key)! : findExtension(curve, end)
      extensions.set(key, found)
      return found
    },
  }
}
