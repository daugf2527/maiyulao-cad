import { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type Ref } from 'react'
import type { AddAction, Box, DimStyle, Drawing, Entity, Point } from '../../../shared/types'
import { boxSize } from '../../../shared/box'
import { useI18n } from '../../i18n/useI18n'
import type { Curve } from '../../lib/curves'
import type { Edit, Mode, RoomPolygon, Theme, Units } from '../../lib/types'
import { Crosshair } from '../../ui/Crosshair'
import { Grid } from './canvas/Grid'
import { useGestures, type Press } from './canvas/useGestures'
import { canOffscreenPaint, usePaint } from './canvas/usePaint'
import { useViewport } from './canvas/useViewport'
import { fromScreen, sheetToWorld, toScreen, worldPerPixel, worldToSheet } from './canvas/view'
import { LiveDraft, type DraftOnSheet } from './live/LiveDraft'
import { boxOfSteps } from './live/pen'
import { useDraftView } from './live/useDraftView'
import { NotePins } from './notes/NotePins'
import type { Notes } from './notes/useNotes'
import { Measurement } from './points/Measurement'
import { NewShapes } from './points/NewShapes'
import { ParagraphEntry } from './points/ParagraphEntry'
import { PointInput, type PointHandle, type PointRequest } from './points/PointInput'
import { TextEntry, type Writing } from './points/TextEntry'
import { ChangePreview } from './selection/ChangePreview'
import { CurvePick, PickedCurves, type PickRequest } from './selection/CurvePick'
import type { Mark } from './selection/focus'
import { Highlights } from './selection/Highlights'
import { HighlightsCanvas } from './selection/HighlightsCanvas'
import { writeSelectArea } from './selection/selectAreaDom'
import { Objects } from './selection/Objects'

export type ViewerHandle = {
  fit: () => void
  zoomBy: (factor: number) => void
  /** Zooms to a multiple of the size that fits the whole drawing. */
  zoomTo: (scale: number) => void
  focus: (box: Box) => void
  /** The same as `focus`, but it is the AI that goes there. */
  follow: (box: Box) => void
  /** How often the person moved the view. */
  moves: () => number
  /** The person drags something now, or a selection box waits for its second click. */
  isBusy: () => boolean
  zoomInto: (box: Box) => void
  /** Goes back to the view before this one. */
  previous: () => void
  typePoint: (text: string) => boolean
  /** Puts away a half-finished selection box. Returns false when there was none. */
  dropArea: () => boolean
  /** Goes to what the AI draws, and follows it from then on. */
  toDraft: () => void
  /** Gives the drawing the keyboard, so Tab goes on from here. */
  focusView: () => void
}

type Props = {
  ref?: Ref<ViewerHandle>
  drawing: Drawing
  svg: SVGSVGElement | null
  rawSvg?: string | null
  drawBin?: ArrayBuffer | null
  theme: Theme
  hidden: ReadonlySet<string>
  mode: Mode
  units?: Units
  marks: Mark[]
  room: RoomPolygon[] | null
  notes: Notes
  selection: Entity[]
  /** The selected objects are about to leave their place. */
  leaving: boolean
  /** Changes that the picture does not show yet. */
  pending: { edit: Edit | { action: AddAction }; entities: Entity[] }[]
  /** What the AI draws, as long as it is not in the drawing. */
  draft: DraftOnSheet | null
  onDraftSeen: (id: string, last: number) => void
  /** The colour of new objects. */
  paint: (action: AddAction) => string
  dimStyles: DimStyle[]
  points: PointRequest
  picks: PickRequest
  /** Lines that were already clicked for the running command. */
  picked: Curve[]
  /** The last distance, for as long as it is of use. */
  measured: { from: Point; to: Point } | null
  /** The text that is being typed on the drawing. */
  writing: Writing | null
  /** Returns false when there is nothing at that place. */
  onPickPoint: (at: Point, reach: number, press: Press) => Promise<boolean>
  onPickArea: (box: Box, crossing: boolean, press: Press) => void
  onZoomArea: (box: Box) => void
  onZoom: (percent: number) => void
  onDoubleClick: () => void
  /** A right-click works as Enter while a command is running. */
  onRightClick?: () => void
  onRenderError?: (error: Error) => void
}

/** How close the pointer must be, in screen pixels. AutoCAD's snap reach is 10. */
const PICK_REACH = 5
const SNAP_REACH = 10
const TOUCH_REACH = 22
/** A selection box that starts long after the click would only surprise. */
const LATE_MS = 400

const isAdded = (edit: Edit | { action: AddAction }): edit is { action: AddAction } => edit.action.op === 'add'

/** The drawing with everything on top of it. It decides what the pointer does; each folder beside it does one job. */
export function Viewer(props: Props) {
  const { t } = useI18n()
  const { ref, drawing, svg, rawSvg = null, drawBin = null, theme, hidden, mode, units, marks, room, notes, selection, leaving, pending, draft, onDraftSeen, paint, dimStyles, points, picks, picked, measured, writing, onZoom, onRightClick, onRenderError } = props
  const { rootRef, screen, view, way, setView, limits, percent, fit, zoomBy, zoomTo, focus, follow, shareOf, zoomInto, previous, moves } = useViewport(drawing, units)
  const hostRef = usePaint({ svg, rawSvg, drawBin, theme, showWeights: points.aids.has('lineWeights'), elements: drawing.elements, view, way, screen, hidden, onWorkerError: onRenderError })
  const [draftBack, setDraftBack] = useState<HTMLDivElement | null>(null)
  const crossRef = useRef<SVGSVGElement>(null)
  const readoutRef = useRef<HTMLParagraphElement>(null)
  const areaRectRef = useRef<SVGRectElement>(null)
  /** How often a selection box changed. The page is not drawn again for one, so the view of the draft counts them. */
  const stretched = useRef(0)
  const pointRef = useRef<PointHandle>(null)
  /** Where the pointer is now, or null when it is not over the drawing. */
  const pointer = useRef<{ world: Point; reach: number; shift: boolean } | null>(null)

  useEffect(() => onZoom(percent), [percent, onZoom])

  const place = useCallback((p: Point): Point => (view ? toScreen(view, worldToSheet(drawing, p)) : { x: 0, y: 0 }), [view, drawing])
  const toWorld = (at: Point) => (view ? sheetToWorld(drawing, fromScreen(view, at)) : null)
  const reach = (pixels: number, touch: boolean) => (view ? worldPerPixel(drawing, view) * (touch ? TOUCH_REACH : pixels) : 0)
  const asks = mode === 'point' || mode === 'pick'
  const askReach = (touch: boolean) => reach(mode === 'pick' ? PICK_REACH : SNAP_REACH, touch)

  const pick = async (world: Point, press: Press) => {
    const asked = performance.now()
    const hit = await props.onPickPoint(world, reach(PICK_REACH, press.touch), press)
    if (hit || press.touch || performance.now() - asked > LATE_MS) return
    startArea(world, pointer.current?.world ?? world)
  }
  const { dragging, areaRef, startArea, dropArea, handlers } = useGestures({
    selects: mode === 'select' || mode === 'zoom',
    strokes: mode === 'pick' && picks.fence !== null,
    onStroke: (world, { shift }) => pointRef.current?.drag?.over(world, shift),
    onStrokeEnd: ({ shift }, done) => pointRef.current?.drag?.end(shift, done),
    onArea: (next) => {
      if (next) stretched.current += 1
      writeSelectArea(areaRectRef.current, next, place)
    },
    limits,
    setView,
    toWorld,
    onFit: fit,
    onMove: (at, world, { touch, shift }) => {
      if (world) pointer.current = { world, reach: askReach(touch), shift }
      const jump = world && pointRef.current?.move(world, askReach(touch), shift)
      const cross = jump ? place(jump) : at
      const shown = jump ?? world
      // The crosshair and the coordinates change on every move, so they skip React and are written straight to the page.
      if (crossRef.current) {
        crossRef.current.style.visibility = touch ? 'hidden' : 'visible'
        crossRef.current.style.transform = `translate(${Math.round(cross.x)}px, ${Math.round(cross.y)}px)`
      }
      if (readoutRef.current && shown) readoutRef.current.textContent = `${shown.x.toFixed(4)}, ${shown.y.toFixed(4)}`
    },
    onClick: (world, press) => {
      if (asks) pointRef.current?.click(world, askReach(press.touch), press.shift)
      if (mode === 'note') notes.add(world)
      if (mode === 'select') void pick(world, press)
      if (mode === 'zoom' && !press.touch) startArea(world, world)
    },
    onWindow: (box, crossing, press) => {
      if (mode !== 'zoom') props.onPickArea(box, crossing, press)
      else if (boxSize(box) > 0) props.onZoomArea(box)
    },
  })
  const draftBox = useMemo(() => boxOfSteps(draft?.steps ?? []), [draft?.steps])
  const toDraft = useDraftView({ id: draft?.id, box: draftBox, isDrawing: draft?.isDrawing === true, isBusy: (mode !== 'select' && mode !== 'pan') || dragging, follow, moves: () => moves() + stretched.current, shareOf })
  const onSheet = view && { sheet: drawing, view, hidden, place }
  /** The change so far, while the command only wants something typed. */
  const waiting = mode === 'wait' ? points.changed?.preview(null) : null
  const cursor = dragging ? 'grabbing' : mode === 'pan' ? 'grab' : mode === 'write' ? 'text' : 'none'

  useImperativeHandle(ref, () => ({
    fit,
    zoomBy,
    zoomTo,
    focus,
    follow,
    moves,
    isBusy: () => dragging || areaRef.current !== null,
    zoomInto,
    previous,
    typePoint: (text) => pointRef.current?.type(text) ?? false,
    dropArea,
    toDraft,
    focusView: () => rootRef.current?.focus({ preventScroll: true }),
  }))
  // A command that starts from the keyboard already knows where the pointer is.
  useLayoutEffect(() => {
    if (asks && pointer.current) pointRef.current?.move(pointer.current.world, pointer.current.reach, pointer.current.shift)
  }, [asks, mode])
  useLayoutEffect(() => {
    writeSelectArea(areaRectRef.current, areaRef.current, place)
  }, [place, areaRef])

  return (
    <div
      ref={rootRef}
      className="absolute inset-0 touch-none overflow-hidden bg-canvas outline-none select-none"
      style={{ cursor }}
      {...handlers}
      onPointerLeave={() => {
        if (crossRef.current) crossRef.current.style.visibility = 'hidden'
        pointer.current = null
        pointRef.current?.leave()
      }}
      onMouseDown={(event) => event.button === 1 && event.preventDefault()}
      onDoubleClick={() => mode === 'select' && props.onDoubleClick()}
      onContextMenu={(event) => {
        if (!onRightClick) return
        event.preventDefault()
        onRightClick()
      }}
      role="img"
      data-viewer
      tabIndex={-1}
      aria-label={t.viewer.label}
    >
      {view && points.aids.has('grid') && <Grid sheet={drawing} view={view} screen={screen} />}
      <div ref={setDraftBack} data-draft-back className="pointer-events-none absolute inset-0" />
      <div ref={hostRef} className={`drawing pointer-events-none absolute inset-0 origin-top-left ${points.aids.has('lineWeights') ? 'with-weights' : ''}`} />
      {view && onSheet && (
        <>
          {pending.map(({ edit, entities }, i) =>
            isAdded(edit) ? null : <ChangePreview key={i} edit={edit} entities={entities} {...onSheet} decided />,
          )}
          {selection.length > 0 && (
            <Objects entities={selection} sheet={drawing} view={view} hidden={hidden} look={leaving ? 'faint' : undefined} />
          )}
          {canOffscreenPaint() && (marks.length > 0 || room !== null) && (
            <HighlightsCanvas marks={marks} room={room} sheet={drawing} view={view} />
          )}
          {draft && <LiveDraft key={draft.id} {...draft} onSeen={onDraftSeen} sheet={drawing} view={view} dimStyles={dimStyles} under={draftBack} />}
          <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
            {pending.map(({ edit }, i) =>
              isAdded(edit) ? <NewShapes key={i} shapes={edit.action.shapes} color={paint(edit.action)} dimStyles={dimStyles} place={place} /> : null,
            )}
            {!canOffscreenPaint() && <Highlights marks={marks} room={room} place={place} />}
            {measured && <Measurement {...measured} units={units} place={place} />}
            <rect ref={areaRectRef} style={{ visibility: 'hidden' }} />
          </svg>
          {mode === 'point' && (
            <PointInput
              ref={pointRef}
              {...points}
              {...onSheet}
              units={units}
              dimStyles={dimStyles}
              dragging={dragging}
            />
          )}
          {picked.length > 0 && <PickedCurves curves={picked} place={place} />}
          {mode === 'pick' && <CurvePick ref={pointRef} {...picks} {...onSheet} />}
          {waiting && points.changed && <ChangePreview edit={waiting} entities={points.changed.entities} {...onSheet} decided={false} />}
          {writing && points.drawn && (
            <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden="true">
              <NewShapes shapes={points.drawn.preview(null)} color={writing.color} dimStyles={dimStyles} place={place} />
            </svg>
          )}
          {writing && (writing.width === undefined ? <TextEntry {...writing} place={place} /> : <ParagraphEntry {...writing} place={place} />)}
          <NotePins notes={notes.notes} place={place} onOpen={notes.show} />
        </>
      )}
      <Crosshair ref={crossRef} arm={mode === 'pick' ? 0 : Math.max(44, Math.round(screen.width * 0.05))} canSelect={mode === 'select' || mode === 'pick'} hidden={cursor !== 'none'} />
      <p
        ref={readoutRef}
        className="pointer-events-none absolute bottom-[calc(var(--control)+28px)] left-4 font-mono text-[11px] text-muted tabular-nums @max-2xl:hidden"
      />
    </div>
  )
}
