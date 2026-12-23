import { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useRef, type Ref } from 'react'
import type { Box, Drawing, EditAction, Entity, Point, Vec } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import type { Mode, Units } from '../../lib/types'
import { Crosshair } from '../../ui/Crosshair'
import { useGestures, type Press } from './canvas/useGestures'
import { usePaint } from './canvas/usePaint'
import { useViewport } from './canvas/useViewport'
import { fromScreen, sheetToWorld, toScreen, worldPerPixel, worldToSheet } from './canvas/view'
import { NotePins } from './notes/NotePins'
import type { Notes } from './notes/useNotes'
import { PointInput, type PointHandle, type PointRequest } from './points/PointInput'
import type { Mark } from './selection/focus'
import { Highlights, SelectArea } from './selection/Highlights'
import { Objects } from './selection/Objects'

export type ViewerHandle = {
  fit: () => void
  zoomBy: (factor: number) => void
  /** Zooms to a multiple of the size that fits the whole drawing. */
  zoomTo: (scale: number) => void
  focus: (box: Box) => void
  typePoint: (text: string) => boolean
  /** Puts away a half-finished selection box. Returns false when there was none. */
  dropArea: () => boolean
}

type Props = {
  ref?: Ref<ViewerHandle>
  drawing: Drawing
  svg: SVGSVGElement
  hidden: ReadonlySet<string>
  mode: Mode
  units?: Units
  marks: Mark[]
  room: Vec[] | null
  notes: Notes
  selection: Entity[]
  /** The selected objects are about to leave their place. */
  leaving: boolean
  /** Changes that the picture does not show yet. */
  pending: { action: EditAction; entities: Entity[] }[]
  points: PointRequest
  /** Returns false when there is nothing at that place. */
  onPickPoint: (at: Point, reach: number, press: Press) => Promise<boolean>
  onPickArea: (box: Box, crossing: boolean, press: Press) => void
  onZoom: (percent: number) => void
  /** A right-click works as Enter while a command is running. */
  onRightClick?: () => void
}

/** How close the pointer must be, in screen pixels. AutoCAD's snap reach is 10. */
const PICK_REACH = 5
const SNAP_REACH = 10
const TOUCH_REACH = 22
/** A selection box that starts long after the click would only surprise. */
const LATE_MS = 400

/** The drawing with everything on top of it. It decides what the pointer does; each folder beside it does one job. */
export function Viewer(props: Props) {
  const { t } = useI18n()
  const { ref, drawing, svg, hidden, mode, units, marks, room, notes, selection, leaving, pending, points, onZoom, onRightClick } = props
  const { rootRef, screen, view, setView, limits, percent, fit, zoomBy, focus } = useViewport(drawing)
  const hostRef = usePaint({ svg, elements: drawing.elements, view, screen, hidden })
  const crossRef = useRef<SVGSVGElement>(null)
  const readoutRef = useRef<HTMLParagraphElement>(null)
  const pointRef = useRef<PointHandle>(null)
  /** Where the pointer is now, or null when it is not over the drawing. */
  const pointer = useRef<{ world: Point; reach: number } | null>(null)

  useEffect(() => onZoom(percent), [percent, onZoom])

  const place = useCallback((p: Point): Point => (view ? toScreen(view, worldToSheet(drawing, p)) : { x: 0, y: 0 }), [view, drawing])
  const toWorld = (at: Point) => (view ? sheetToWorld(drawing, fromScreen(view, at)) : null)
  const reach = (pixels: number, touch: boolean) => (view ? worldPerPixel(drawing, view) * (touch ? TOUCH_REACH : pixels) : 0)

  const pick = async (world: Point, press: Press) => {
    const asked = performance.now()
    const hit = await props.onPickPoint(world, reach(PICK_REACH, press.touch), press)
    if (hit || press.touch || performance.now() - asked > LATE_MS) return
    startArea(world, pointer.current?.world ?? world)
  }
  const { dragging, area, startArea, dropArea, handlers } = useGestures({
    selects: mode === 'select',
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
      pointer.current = { world, reach: reach(SNAP_REACH, touch) }
      pointRef.current?.move(world, pointer.current.reach)
    },
    onClick: (world, press) => {
      if (mode === 'point') pointRef.current?.click(world, reach(SNAP_REACH, press.touch))
      if (mode === 'note') notes.add(world)
      if (mode === 'select') void pick(world, press)
    },
    onWindow: props.onPickArea,
  })
  const cursor = dragging ? 'grabbing' : mode === 'pan' ? 'grab' : 'none'

  useImperativeHandle(ref, () => ({
    fit,
    zoomBy,
    zoomTo: (scale) => zoomBy((scale * 100) / percent),
    focus,
    typePoint: (text) => pointRef.current?.type(text) ?? false,
    dropArea,
  }))
  // A command that starts from the keyboard already knows where the pointer is.
  useLayoutEffect(() => {
    if (mode === 'point' && pointer.current) pointRef.current?.move(pointer.current.world, pointer.current.reach)
  }, [mode])

  return (
    <div
      ref={rootRef}
      className="absolute inset-0 touch-none overflow-hidden bg-canvas select-none"
      style={{ cursor }}
      {...handlers}
      onPointerLeave={() => {
        if (crossRef.current) crossRef.current.style.visibility = 'hidden'
        pointer.current = null
        pointRef.current?.leave()
      }}
      onMouseDown={(event) => event.button === 1 && event.preventDefault()}
      onContextMenu={(event) => {
        if (!onRightClick) return
        event.preventDefault()
        onRightClick()
      }}
      role="img"
      aria-label={t.viewer.label}
    >
      <div ref={hostRef} className="drawing pointer-events-none absolute inset-0 origin-top-left" />
      {view && (
        <>
          {selection.length > 0 && (
            <Objects entities={selection} sheet={drawing} view={view} hidden={hidden} faint={leaving} />
          )}
          {pending.map(({ action, entities }, i) => (
            <Objects
              key={i}
              entities={entities}
              sheet={drawing}
              view={view}
              hidden={hidden}
              by={action.op === 'delete' ? undefined : action.delta}
              faint={action.op === 'delete'}
            />
          ))}
          <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
            <Highlights marks={marks} room={room} place={place} />
            {area && <SelectArea area={area} place={place} />}
          </svg>
          {mode === 'point' && (
            <PointInput
              ref={pointRef}
              {...points}
              sheet={drawing}
              view={view}
              hidden={hidden}
              units={units}
              place={place}
              dragging={dragging}
            />
          )}
          <NotePins notes={notes.notes} place={place} onOpen={notes.show} />
        </>
      )}
      <Crosshair ref={crossRef} arm={Math.max(44, Math.round(screen.width * 0.05))} canSelect={mode === 'select'} hidden={cursor !== 'none'} />
      <p
        ref={readoutRef}
        className="pointer-events-none absolute bottom-3 left-3 font-mono text-[11px] text-muted tabular-nums @max-4xl:hidden"
      />
    </div>
  )
}
