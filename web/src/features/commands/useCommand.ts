import { useState } from 'react'
import type { ChangeAction, Point, Shape } from '../../../shared/types'
import { distance } from '../../lib/points'
import type { DrawTool, EditTool, Entity, Mode, Tool } from '../../lib/types'
import {
  acceptOffer, addNumber, addPoint, anchorOf, choose, findOption, isDone, lineStart, optionsOf, promptFor, shapesOf, startDraft, type Draft,
} from './draft'

type State = {
  tool: Tool
  /** True once the person has said which objects to change. */
  chosen: boolean
  from: Point | null
  to: Point | null
  /** The object that is being drawn. */
  draft: Draft | null
}
const IDLE: State = { tool: 'select', chosen: false, from: null, to: null, draft: null }

type Options = {
  selection: Entity[]
  /** Tells the person why when the drawing, or these objects, cannot be changed now. */
  canEdit: (tool: EditTool | DrawTool) => boolean
  onEdit: (action: ChangeAction) => void
  onDraw: (shapes: Shape[]) => void
  onClear: () => void
  onZoom: (scale: number | 'all') => void
  /** Suits the other text in this drawing. */
  textHeight: number
}

const isEdit = (tool: Tool): tool is EditTool => tool === 'move' || tool === 'copy' || tool === 'erase'
const DRAW: Tool[] = ['line', 'polyline', 'rectangle', 'circle', 'arc', 'text'] satisfies DrawTool[]
const isDraw = (tool: Tool): tool is DrawTool => DRAW.includes(tool)
/** `2` or `2X` in AutoCAD's ZOOM. */
const SCALE = /^(\d+\.?\d*|\.\d+)X?$/i
const NONE: Shape[] = []

/** The running command: what it asks for next, and what it does with each answer. The steps are AutoCAD's. */
export function useCommand({ selection, canEdit, onEdit, onDraw, onClear, onZoom, textHeight }: Options) {
  const [{ tool, draft, ...state }, setState] = useState(IDLE)
  const [lastHeight, setLastHeight] = useState<number | null>(null)
  const chosen = state.chosen && selection.length > 0
  const { from, to } = state
  const step = draft && promptFor(draft)
  const needsPoint = tool === 'distance' || ((tool === 'move' || tool === 'copy') && chosen)
  const mode: Mode =
    step === 'textLine' ? 'write' : draft || needsPoint ? 'point' : tool === 'pan' || tool === 'note' ? tool : 'select'
  const picking = isEdit(tool) && !chosen
  const offeredHeight = lastHeight ?? textHeight

  const keep = (finished: Draft) => {
    const shapes = shapesOf(finished)
    if (shapes.length > 0) onDraw(shapes)
  }
  const stop = () => {
    // The copied objects stay selected for the next copy, so they are let go here.
    if (tool === 'copy' && from) onClear()
    // What was drawn so far stays, as in AutoCAD.
    if (draft) keep(draft)
    setState(IDLE)
  }
  /** Goes on with the drawing. Returns false when the answer did not fit. */
  const advance = (next: Draft | null): boolean => {
    if (!next) return false
    if (next.height !== null) setLastHeight(next.height)
    if (isDone(next)) keep(next)
    setState(isDone(next) ? IDLE : { ...IDLE, tool, draft: next })
    return true
  }

  const erase = () => {
    onEdit({ op: 'delete' })
    stop()
  }
  const zoomTo = (scale: number | 'all') => {
    onZoom(scale)
    stop()
  }

  return {
    tool,
    mode,
    from: draft ? anchorOf(draft) : from,
    to,
    prompt: picking ? ('objects' as const) : (step ?? promptOf(tool, from !== null && to === null)),
    options: draft ? optionsOf(draft) : [],
    offeredHeight,
    /** True when Enter has something to do, so the page can offer a button for it. */
    canEnter: picking ? selection.length > 0 : draft ? step === 'next' || step === 'textHeight' || step === 'textAngle' : tool === 'copy' && from !== null,
    /** What the drawing command has finished so far. */
    shapes: draft ? shapesOf(draft) : NONE,
    /** What it would be with one more point. */
    preview: draft && ((at: Point | null) => shapesOf((at && addPoint(draft, at)) ?? draft)),
    writing: draft && mode === 'write'
      ? {
          at: lineStart(draft, draft.lines.length),
          height: draft.height!,
          rotation: draft.rotation!,
          onLine: (text: string) => void advance({ ...draft, lines: [...draft.lines, text] }),
          onFinish: (text: string) => {
            keep({ ...draft, lines: [...draft.lines, text] })
            setState(IDLE)
          },
        }
      : null,
    stop,
    start: (next: Tool) => {
      if (draft) keep(draft)
      if ((isEdit(next) || isDraw(next)) && !canEdit(next)) {
        setState(IDLE)
        return
      }
      if (next === 'erase' && selection.length > 0) {
        erase()
        return
      }
      if (next === 'distance' || next === 'note' || isDraw(next)) onClear()
      setState({ ...IDLE, tool: next, chosen: selection.length > 0, draft: isDraw(next) ? startDraft(next) : null })
    },
    enter: () => {
      if (draft) {
        if (!advance(acceptOffer(draft, offeredHeight))) stop()
      } else if (tool === 'zoom') zoomTo('all')
      else if (!picking || selection.length === 0) stop()
      else if (!canEdit(tool)) return
      else if (tool === 'erase') erase()
      else setState({ ...IDLE, tool, chosen: true })
    },
    /** Takes back the last point of the object that is being drawn. Returns false when there is none. */
    undoPoint: () => draft !== null && draft.points.length > 0 && mode === 'point' && advance(choose(draft, 'undo')),
    /** A point that was clicked or typed. */
    point: (at: Point) => {
      if (draft) advance(addPoint(draft, at))
      else if (tool === 'distance') {
        setState({ ...IDLE, tool, from: from && !to ? from : at, to: from && !to ? at : null })
      } else if (tool === 'move' || tool === 'copy') {
        if (!from) {
          setState({ ...IDLE, tool, chosen: true, from: at })
          return
        }
        if (distance(from, at) > 0) onEdit({ op: tool, delta: [at.x - from.x, at.y - from.y] })
        if (tool === 'move') stop()
      }
    },
    /** Typed words for a command that wants words, such as an option or a size. */
    word: (text: string): boolean => {
      if (draft) {
        const option = findOption(draft, text)
        return advance(option ? choose(draft, option) : addNumber(draft, Number(text)))
      }
      if (tool !== 'zoom') return false
      const scale = SCALE.exec(text)
      if (/^(A|ALL|E|EXTENTS)$/i.test(text)) zoomTo('all')
      else if (scale && Number(scale[1]) > 0) zoomTo(Number(scale[1]))
      else return false
      return true
    },
  }
}

const promptOf = (tool: Tool, hasFirst: boolean) => {
  if (tool === 'distance') return hasFirst ? ('second' as const) : ('first' as const)
  if (tool === 'move' || tool === 'copy') return hasFirst ? ('second' as const) : ('base' as const)
  return tool === 'note' || tool === 'zoom' ? tool : null
}
