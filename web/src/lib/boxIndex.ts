import { overlaps } from '../../shared/box.ts'
import type { Box } from '../../shared/types.ts'

type Boxed = { box: Box }

/** About this many items share one cell when a drawing is evenly filled. */
const PER_CELL = 4
const MAX_SIDE = 512
/** An item across more cells than this is checked every time instead of being listed in each cell. */
const MAX_CELLS = 64

/** A grid over many boxes, so the few near the pointer are found without looking at all of them. */
export function indexBoxes<T extends Boxed>(items: T[]) {
  const bounds: Box = [Infinity, Infinity, -Infinity, -Infinity]
  for (const { box } of items) {
    bounds[0] = Math.min(bounds[0], box[0])
    bounds[1] = Math.min(bounds[1], box[1])
    bounds[2] = Math.max(bounds[2], box[2])
    bounds[3] = Math.max(bounds[3], box[3])
  }
  const side = Math.min(MAX_SIDE, Math.max(1, Math.ceil(Math.sqrt(items.length / PER_CELL))))
  const cell = (value: number, axis: 0 | 1) => {
    const size = bounds[axis + 2]! - bounds[axis]!
    const at = size > 0 ? Math.floor(((value - bounds[axis]) / size) * side) : 0
    return Math.min(side - 1, Math.max(0, at))
  }
  const range = (box: Box) => [cell(box[0], 0), cell(box[1], 1), cell(box[2], 0), cell(box[3], 1)] as const

  const cells = new Map<number, T[]>()
  const wide: T[] = []
  for (const item of items) {
    const [x1, y1, x2, y2] = range(item.box)
    if ((x2 - x1 + 1) * (y2 - y1 + 1) > MAX_CELLS) {
      wide.push(item)
      continue
    }
    for (let y = y1; y <= y2; y += 1) {
      for (let x = x1; x <= x2; x += 1) {
        const key = y * side + x
        const list = cells.get(key)
        if (list) list.push(item)
        else cells.set(key, [item])
      }
    }
  }

  return (area: Box): T[] => {
    const found = new Set<T>()
    for (const item of wide) if (overlaps(area, item.box)) found.add(item)
    if (!overlaps(area, bounds)) return [...found]
    const [x1, y1, x2, y2] = range(area)
    for (let y = y1; y <= y2; y += 1) {
      for (let x = x1; x <= x2; x += 1) {
        for (const item of cells.get(y * side + x) ?? []) if (overlaps(area, item.box)) found.add(item)
      }
    }
    return [...found]
  }
}
