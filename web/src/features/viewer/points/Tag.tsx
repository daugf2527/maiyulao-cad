import { labelWidth } from './labelWidth'

const FONT_SIZE = 11.5
const HEIGHT = 20
const LOOKS = {
  accent: { fill: 'var(--accent)', text: 'var(--on-accent)', line: undefined },
  plain: { fill: 'var(--raised)', text: 'var(--ink)', line: 'var(--line)' },
}

/** A small label on the drawing. `x` is its left edge, or its middle when it is centred. */
export function Tag({ x, y, look, centred, children }: {
  x: number
  y: number
  look: keyof typeof LOOKS
  centred?: boolean
  children: string
}) {
  const width = labelWidth(children, FONT_SIZE)
  const { fill, text, line } = LOOKS[look]
  return (
    <g transform={`translate(${centred ? x - width / 2 : x} ${y})`}>
      <rect width={width} height={HEIGHT} rx={5} fill={fill} stroke={line} />
      <text x={width / 2} y={14} textAnchor="middle" fill={text} fontSize={FONT_SIZE} fontWeight={600} className="font-mono">
        {children}
      </text>
    </g>
  )
}
