import type { Entity, Point } from '../../../../shared/types.ts'
import { toPoint } from '../../../lib/edges.ts'
import { distance } from '../../../lib/points.ts'
import { problem, type Outcome } from './ending.ts'

const JOINS = new Set(['LINE', 'ARC', 'LWPOLYLINE'])
/** Ends this close to each other are the same point. It is a share of the size of what is joined, never a fixed distance. */
const SAME = 1e-6

/** Joins the objects into one polyline. The CLI wants them in order, end to end, so they are put in order here. */
export function join(entities: Entity[]): Outcome {
  const ends = new Map<Entity, [Point, Point]>()
  for (const entity of entities) {
    const [part] = entity.parts
    if (!JOINS.has(entity.etype) || !part || part.closed) return problem('EDIT_JOIN')
    const fp = part.flatPoints
    if (fp && fp.length >= 4) {
      ends.set(entity, [{ x: fp[0]!, y: fp[1]! }, { x: fp[fp.length - 2]!, y: fp[fp.length - 1]! }])
    } else if (part.points.length >= 2) {
      ends.set(entity, [toPoint(part.points[0]!), toPoint(part.points.at(-1)!)])
    } else {
      return problem('EDIT_JOIN')
    }
  }
  const points = [...ends.values()].flat()
  const [xs, ys] = [points.map((p) => p.x), points.map((p) => p.y)]
  const reduce = (pick: (a: number, b: number) => number, list: number[]) => list.reduce((a, b) => pick(a, b))
  const size = Math.hypot(reduce(Math.max, xs) - reduce(Math.min, xs), reduce(Math.max, ys) - reduce(Math.min, ys))
  const meets = (p: Point, q: Point) => distance(p, q) <= size * SAME
  const isLoose = (p: Point) => points.filter((q) => meets(p, q)).length === 1

  // Start at a loose end when there is one. A closed shape can start anywhere.
  const first = entities.find((entity) => ends.get(entity)!.some(isLoose)) ?? entities[0]!
  const [start, finish] = ends.get(first)!
  let end = isLoose(finish) && !isLoose(start) ? start : finish
  const left = new Set(entities)
  const chain: Entity[] = []
  let exact = true
  for (let next: Entity | undefined = first; next; ) {
    chain.push(next)
    left.delete(next)
    const at = end
    next = [...left].find((entity) => ends.get(entity)!.some((p) => meets(p, at)))
    if (!next) break
    const [a, b] = ends.get(next)!
    exact &&= distance(a, at) === 0 || distance(b, at) === 0
    end = meets(a, at) ? b : a
  }
  if (chain.length < 2 || left.size > 0) return problem('EDIT_JOIN')
  return { edit: { action: { op: 'join', tolerance: exact ? 0 : size * SAME }, targets: chain } }
}
