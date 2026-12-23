import type { Point, Shape } from '../../../../shared/types'
import { edgesOf } from '../../../lib/shapes'
import { fontSize } from './textSize'

type Place = (p: Point) => Point
type Props = { shapes: Shape[]; color: string; place: Place }

/** Shapes that the picture does not have yet, in the colour of their layer. The CLI's own picture replaces them. */
export const NewShapes = ({ shapes, color, place }: Props) => (
  <g stroke={color} strokeWidth={1.5} fill="none" strokeLinecap="round" data-new-shapes={shapes.length}>
    {shapes.map((shape, i) =>
      shape.type === 'text' ? <NewText key={i} text={shape} color={color} place={place} /> : <path key={i} d={pathOf(shape, place)} />,
    )}
  </g>
)

function NewText({ text, color, place }: { text: Extract<Shape, { type: 'text' }>; color: string; place: Place }) {
  const [x, y] = text.at
  const at = place({ x, y })
  return (
    <text transform={`translate(${at.x} ${at.y}) rotate(${-text.rotation_deg})`} fontSize={fontSize(text.height, place)} fill={color} stroke="none">
      {text.value}
    </text>
  )
}

/** Each part starts where the one before it ended, so the line is drawn in one go. */
function pathOf(shape: Shape, place: Place): string {
  return edgesOf(shape).map((edge, i) => {
    if ('a' in edge) {
      const [a, b] = [place({ x: edge.a[0], y: edge.a[1] }), place({ x: edge.b[0], y: edge.b[1] })]
      return `${i === 0 ? `M${a.x} ${a.y}` : ''}L${b.x} ${b.y}`
    }
    const { center: [x, y], radius, start, sweep } = edge
    const at = (share: number) => {
      const p = place({ x: x + radius * Math.cos(start + sweep * share), y: y + radius * Math.sin(start + sweep * share) })
      return `${p.x} ${p.y}`
    }
    const size = Math.abs(place({ x: x + radius, y }).x - place({ x, y }).x)
    // Two halves, because SVG cannot draw a full turn as one arc. A drawing turns the other way round than a screen.
    const half = (share: number) => `A${size} ${size} 0 0 ${sweep > 0 ? 0 : 1} ${at(share)}`
    return `${i === 0 ? `M${at(0)}` : ''}${half(0.5)}${half(1)}`
  }).join('')
}
