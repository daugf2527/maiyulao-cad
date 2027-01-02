import { byName } from '../../../../shared/tableName'
import type { DimStyle, Point, Shape, Vec } from '../../../../shared/types'
import { dimensionText } from '../../../lib/dimensions'
import { edgesOf, ringOf } from '../../../lib/shapes'
import { LINE_SPACING } from '../../../lib/textSpacing'
import { edgePath } from './edgePath'
import { FONT_PER_HEIGHT, fontSize, placeOf } from './textSize'
import { wrap } from './wrap'

type Place = (p: Point) => Point
type Props = {
  shapes: Shape[]
  color: string
  place: Place
  /** How the drawing writes its sizes. */
  dimStyles: DimStyle[]
}

const ANCHORS = { 0: 'start', 0.5: 'middle', 1: 'end' } as const

/** Shapes that the picture does not have yet, in their own colour. The CLI's own picture replaces them. */
export const NewShapes = ({ shapes, color, place, dimStyles }: Props) => (
  <g stroke={color} strokeWidth={1.5} fill="none" strokeLinecap="round" data-new-shapes={shapes.length}>
    {shapes.map((shape, i) => <NewShape key={i} shape={shape} color={color} place={place} dimStyles={dimStyles} />)}
  </g>
)

/** One of them. Its lines get their look from the group around it, and are as wide on a screen that is zoomed in. */
export function NewShape({ shape, color, place, dimStyles }: Omit<Props, 'shapes'> & { shape: Shape }) {
  if (shape.type === 'text') return <NewText text={shape} color={color} place={place} />
  if (shape.type === 'mtext') return linesOf(shape).map((line, i) => <NewText key={i} text={line} color={color} place={place} />)
  if (shape.type === 'hatch') return <Fill fill={shape} color={color} place={place} />
  const style = shape.type === 'dimension' ? byName(dimStyles, shape.style) : undefined
  return (
    <g>
      <path d={edgePath(edgesOf(shape), place)} vectorEffect="non-scaling-stroke" />
      {shape.type === 'dimension' && style && <NewText text={sizeText(shape, style)} color={color} place={place} />}
      {shape.type === 'leader' && <circle cx={place(pointOf(shape.points[0]!)).x} cy={place(pointOf(shape.points[0]!)).y} r={3} fill={color} stroke="none" />}
    </g>
  )
}

const pointOf = ([x, y]: Vec): Point => ({ x, y })
type TextShape = Extract<Shape, { type: 'text' }>

function sizeText(size: Extract<Shape, { type: 'dimension' }>, style: DimStyle): TextShape {
  const { value, turn } = dimensionText(size, style)
  return { type: 'text', at: size.text_middle_point, value, height: style.height, rotation_deg: turn, justify: 'MC' }
}

type Paragraph = Extract<Shape, { type: 'mtext' }>
/** The lines of a long text take a moment to work out, and it is drawn again with every zoom. */
const known = new WeakMap<Paragraph, TextShape[]>()
function linesOf(text: Paragraph): TextShape[] {
  const { at: [x, y], value, height, width } = text
  const lines = known.get(text) ?? wrap(value, height * FONT_PER_HEIGHT, width).map((line, i): TextShape =>
    ({ type: 'text', at: [x, y - i * height * LINE_SPACING], value: line, height, rotation_deg: 0, justify: 'TL' }))
  known.set(text, lines)
  return lines
}

function NewText({ text, color, place }: { text: TextShape; color: string; place: Place }) {
  const at = place(pointOf(text.at))
  const { across, down } = placeOf(text.justify)
  return (
    <text
      transform={`translate(${at.x} ${at.y}) rotate(${-text.rotation_deg})`}
      y={place({ x: 0, y: 0 }).y - place({ x: 0, y: text.height * down }).y}
      textAnchor={ANCHORS[across as keyof typeof ANCHORS]}
      fontSize={fontSize(text.height, place)}
      fill={color}
      stroke="none"
    >
      {text.value}
    </text>
  )
}

/** The area of a fill. Its pattern comes with the CLI's picture. */
function Fill({ fill, color, place }: { fill: Extract<Shape, { type: 'hatch' }>; color: string; place: Place }) {
  const rings = [ringOf(fill.points, fill.bulges, true), ...fill.holes.map((points, i) => ringOf(points, fill.hole_bulges[i]!, true))]
  return <path d={rings.map((ring) => `${edgePath(ring, place)}Z`).join('')} fill={color} fillOpacity={fill.pattern === 'SOLID' ? 0.6 : 0.2} fillRule="evenodd" vectorEffect="non-scaling-stroke" />
}
