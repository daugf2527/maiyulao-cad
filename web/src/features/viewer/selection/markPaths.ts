import type { Point } from '../../../../shared/types.ts'
import type { Mark, Tone } from './focus.ts'

type Place = (p: Point) => Point

/** Room around the object, in screen pixels, so the box does not cover its lines. */
const GAP = 3

/** All the boxes that look the same, drawn as one shape. */
export type MarkPath = { key: string; tone: Tone; dashed: boolean; d: string; count: number }

/**
 * Every mark, with none left out. A takeoff row can have thousands of members, and drawing only some of them would make
 * the row look smaller than it is (#867). One shape per look keeps a big set as cheap to draw as a small one.
 */
export function markPaths(marks: readonly Mark[], place: Place): MarkPath[] {
  const groups = new Map<string, MarkPath>()
  for (const mark of marks) {
    const dashed = mark.dashed === true
    const key = `${mark.tone}${dashed ? '-dashed' : ''}`
    const a = place({ x: mark.box[0], y: mark.box[3] })
    const b = place({ x: mark.box[2], y: mark.box[1] })
    const width = Math.max(b.x - a.x, 1) + GAP * 2
    const height = Math.max(b.y - a.y, 1) + GAP * 2
    const box = `M${a.x - GAP} ${a.y - GAP}h${width}v${height}h${-width}Z`
    const group = groups.get(key)
    if (group) {
      group.d += box
      group.count += 1
    } else {
      groups.set(key, { key, tone: mark.tone, dashed, d: box, count: 1 })
    }
  }
  return [...groups.values()]
}
