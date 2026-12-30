import type { Point, Vec } from '../../../../shared/types.ts'
import type { RoomPolygon } from '../../../lib/types.ts'

type Place = (p: Point) => Point

const path = (points: Vec[], place: Place) =>
  points.map(([x, y]) => place({ x, y })).map((p) => `${p.x},${p.y}`).join(' ')

export function roomPath(polygons: RoomPolygon[], place: Place) {
  return polygons.flatMap(({ points, holes }) => [points, ...holes])
    .filter((ring) => ring.length >= 3).map((ring) => `M${path(ring, place)}Z`).join(' ')
}
