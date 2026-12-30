import type { Point } from '../../../../shared/types'
import type { Area } from '../canvas/useGestures'

type Place = (p: Point) => Point

/** Writes the rubber-band box straight to SVG attributes so pointer moves skip React. */
export function writeSelectArea(rect: SVGRectElement | null, area: Area | null, place: Place): void {
  if (!rect) return
  if (!area) {
    rect.style.visibility = 'hidden'
    return
  }
  const from = place(area.from)
  const to = place(area.to)
  const crossing = to.x < from.x
  const color = crossing ? 'var(--crossing)' : 'var(--window)'
  rect.setAttribute('x', String(Math.min(from.x, to.x)))
  rect.setAttribute('y', String(Math.min(from.y, to.y)))
  rect.setAttribute('width', String(Math.abs(to.x - from.x)))
  rect.setAttribute('height', String(Math.abs(to.y - from.y)))
  rect.setAttribute('fill', color)
  rect.setAttribute('fill-opacity', '0.16')
  rect.setAttribute('stroke', color)
  if (crossing) rect.setAttribute('stroke-dasharray', '5 4')
  else rect.removeAttribute('stroke-dasharray')
  rect.style.visibility = 'visible'
}
