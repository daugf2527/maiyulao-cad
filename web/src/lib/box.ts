import type { Box, Point } from '../../shared/types.ts'

export const boxAround = (p: Point, r: number): Box => [p.x - r, p.y - r, p.x + r, p.y + r]
export const boxSize = (b: Box) => Math.hypot(b[2] - b[0], b[3] - b[1])
export const overlaps = (a: Box, b: Box) => b[0] <= a[2] && b[2] >= a[0] && b[1] <= a[3] && b[3] >= a[1]
export const contains = (a: Box, b: Box) => b[0] >= a[0] && b[1] >= a[1] && b[2] <= a[2] && b[3] <= a[3]
