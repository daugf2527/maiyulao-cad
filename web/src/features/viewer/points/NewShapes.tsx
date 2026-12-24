import type { Point, Shape } from '../../../../shared/types'
import { edgesOf } from '../../../lib/shapes'
import { edgePath } from './edgePath'
import { fontSize } from './textSize'

type Place = (p: Point) => Point
type Props = { shapes: Shape[]; color: string; place: Place }

/** Shapes that the picture does not have yet, in the colour of their layer. The CLI's own picture replaces them. */
export const NewShapes = ({ shapes, color, place }: Props) => (
  <g stroke={color} strokeWidth={1.5} fill="none" strokeLinecap="round" data-new-shapes={shapes.length}>
    {shapes.map((shape, i) =>
      shape.type === 'text' ? <NewText key={i} text={shape} color={color} place={place} /> : <path key={i} d={edgePath(edgesOf(shape), place)} />,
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
