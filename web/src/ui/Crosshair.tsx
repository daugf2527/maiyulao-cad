import type { Ref } from 'react'

const PICK_BOX = 4

/** AutoCAD's cursor: a crosshair, with a small pick box in the middle when it can select. */
export function Crosshair({ ref, arm, canSelect, hidden = false }: {
  ref: Ref<SVGSVGElement>
  /** The length of each line, from the middle, in pixels. With 0 only the pick box is there. */
  arm: number
  canSelect: boolean
  hidden?: boolean
}) {
  const box = canSelect ? PICK_BOX : 0
  const end = Math.max(arm, box)
  return (
    <svg
      ref={ref}
      className={`pointer-events-none invisible absolute top-0 left-0 size-px overflow-visible ${hidden ? 'hidden' : ''}`}
      aria-hidden="true"
    >
      <g stroke="var(--ink)" strokeWidth={1} fill="none" shapeRendering="crispEdges" transform="translate(0.5 0.5)">
        <path d={`M${-end} 0H${-box}M${box} 0H${end}M0 ${-end}V${-box}M0 ${box}V${end}`} />
        {box > 0 && <rect x={-box} y={-box} width={box * 2} height={box * 2} />}
      </g>
    </svg>
  )
}
