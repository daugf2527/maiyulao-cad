import { useEffect, useImperativeHandle, useRef, type Ref } from 'react'
import type { Box, Drawing, Point, SnapGeometry, Vec } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import type { Tool, Units } from '../../lib/types'
import { Crosshair } from '../../ui/Crosshair'
import { useGestures } from './canvas/useGestures'
import { usePaint } from './canvas/usePaint'
import { useViewport } from './canvas/useViewport'
import { fromScreen, sheetToWorld, toScreen, worldPerPixel, worldToSheet } from './canvas/view'
import { Ruler } from './measure/Ruler'
import { SnapMarker } from './measure/SnapMarker'
import { useRuler } from './measure/useRuler'
import { NotePins } from './notes/NotePins'
import type { Notes } from './notes/useNotes'
import { Highlights, SelectArea, type Mark } from './selection/Highlights'

export type ViewerHandle = { fit: () => void; zoomBy: (factor: number) => void; focus: (box: Box) => void }

type Props = {
  ref?: Ref<ViewerHandle>
  drawing: Drawing
  svg: SVGSVGElement
  hidden: ReadonlySet<string>
  tool: Tool
  units?: Units
  marks: Mark[]
  room: Vec[] | null
  notes: Notes
  /** Leave out to measure without object snap. */
  snap?: SnapGeometry
  onPickPoint: (at: Point, reach: number) => void
  onPickArea: (box: Box, crossing: boolean) => void
  onZoom: (percent: number) => void
}

/** How close the pointer must be, in screen pixels. AutoCAD's snap reach is 10. */
const PICK_REACH = 5
const SNAP_REACH = 10
const TOUCH_REACH = 22

/** The drawing with everything on top of it. It decides what the pointer does; each folder beside it does one job. */
export function Viewer(props: Props) {
  const { t } = useI18n()
  const { ref, drawing, svg, hidden, tool, units, marks, room, notes, snap, onZoom } = props
  const { rootRef, screen, view, setView, limits, percent, fit, zoomBy, focus } = useViewport(drawing)
  const hostRef = usePaint({ svg, elements: drawing.elements, view, screen, hidden })
  const ruler = useRuler({ active: tool === 'measure', snapGeometry: snap, hidden })
  const crossRef = useRef<SVGSVGElement>(null)
  const readoutRef = useRef<HTMLParagraphElement>(null)

  useImperativeHandle(ref, () => ({ fit, zoomBy, focus }))
  useEffect(() => onZoom(percent), [percent, onZoom])

  const place = (p: Point): Point => (view ? toScreen(view, worldToSheet(drawing, p)) : { x: 0, y: 0 })
  const toWorld = (at: Point) => (view ? sheetToWorld(drawing, fromScreen(view, at)) : null)
  const reach = (pixels: number, touch: boolean) => (view ? worldPerPixel(drawing, view) * (touch ? TOUCH_REACH : pixels) : 0)

  const { dragging, area, handlers } = useGestures({
    selects: tool === 'select',
    limits,
    setView,
    toWorld,
    onFit: fit,
    onMove: (at, world, touch) => {
      // The crosshair and the coordinates change on every move, so they skip React and are written straight to the page.
      if (crossRef.current) {
        crossRef.current.style.visibility = touch ? 'hidden' : 'visible'
        crossRef.current.style.transform = `translate(${Math.round(at.x)}px, ${Math.round(at.y)}px)`
      }
      if (!world) return
      if (readoutRef.current) readoutRef.current.textContent = `${world.x.toFixed(4)}, ${world.y.toFixed(4)}`
      if (tool === 'measure') ruler.move(world, reach(SNAP_REACH, touch))
    },
    onClick: (world, touch) => {
      if (tool === 'measure') ruler.click(world, reach(SNAP_REACH, touch))
      if (tool === 'note') notes.add(world)
      if (tool === 'select') props.onPickPoint(world, reach(PICK_REACH, touch))
    },
    onWindow: props.onPickArea,
  })
  const cursor = dragging ? 'grabbing' : tool === 'pan' ? 'grab' : 'none'

  return (
    <div
      ref={rootRef}
      className="absolute inset-0 touch-none overflow-hidden bg-canvas select-none"
      style={{ cursor }}
      {...handlers}
      onPointerLeave={() => {
        if (crossRef.current) crossRef.current.style.visibility = 'hidden'
        ruler.leave()
      }}
      onMouseDown={(event) => event.button === 1 && event.preventDefault()}
      role="img"
      aria-label={t.viewer.label}
    >
      <div ref={hostRef} className="drawing pointer-events-none absolute inset-0 origin-top-left" />
      {view && (
        <>
          <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
            <Highlights marks={marks} room={room} place={place} />
            {area && <SelectArea area={area} place={place} />}
            {tool === 'measure' && <Ruler points={ruler.points} place={place} units={units} />}
            {tool === 'measure' && !dragging && ruler.snap && <SnapMarker snap={ruler.snap} place={place} />}
          </svg>
          <NotePins notes={notes.notes} place={place} onOpen={notes.show} />
        </>
      )}
      <Crosshair ref={crossRef} arm={Math.max(44, Math.round(screen.width * 0.05))} canSelect={tool === 'select'} hidden={cursor !== 'none'} />
      <p
        ref={readoutRef}
        className="pointer-events-none absolute bottom-3 left-3 font-mono text-[11px] text-muted tabular-nums max-lg:hidden"
      />
    </div>
  )
}
