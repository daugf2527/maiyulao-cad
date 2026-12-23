import { useState } from 'react'
import type { EditAction, Point } from '../../../shared/types'
import { distance } from '../../lib/points'
import type { EditTool, Entity, Mode, Tool } from '../../lib/types'

type State = {
  tool: Tool
  /** True once the person has said which objects to change. */
  chosen: boolean
  from: Point | null
  to: Point | null
}
const IDLE: State = { tool: 'select', chosen: false, from: null, to: null }

type Options = {
  selection: Entity[]
  /** Tells the person why when these objects cannot be edited now. */
  canEdit: () => boolean
  onEdit: (action: EditAction) => void
  onClear: () => void
  onZoom: (scale: number | 'all') => void
}

const isEdit = (tool: Tool): tool is EditTool => tool === 'move' || tool === 'copy' || tool === 'erase'
/** `2` or `2X` in AutoCAD's ZOOM. */
const SCALE = /^(\d+\.?\d*|\.\d+)X?$/i

/** The running command: what it asks for next, and what it does with each answer. The steps are AutoCAD's. */
export function useCommand({ selection, canEdit, onEdit, onClear, onZoom }: Options) {
  const [{ tool, ...state }, setState] = useState(IDLE)
  const chosen = state.chosen && selection.length > 0
  const { from, to } = state
  const needsPoint = tool === 'distance' || ((tool === 'move' || tool === 'copy') && chosen)
  const mode: Mode = needsPoint ? 'point' : tool === 'pan' || tool === 'note' ? tool : 'select'
  const picking = isEdit(tool) && !chosen
  const stop = () => {
    // The copied objects stay selected for the next copy, so they are let go here.
    if (tool === 'copy' && from) onClear()
    setState(IDLE)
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
    from,
    to,
    prompt: picking ? ('objects' as const) : promptOf(tool, from !== null && to === null),
    /** True when Enter has something to do, so the page can offer a button for it. */
    canEnter: picking ? selection.length > 0 : tool === 'copy' && from !== null,
    stop,
    start: (next: Tool) => {
      if (isEdit(next) && !canEdit()) return
      if (next === 'erase' && selection.length > 0) {
        erase()
        return
      }
      if (next === 'distance' || next === 'note') onClear()
      setState({ ...IDLE, tool: next, chosen: selection.length > 0 })
    },
    enter: () => {
      if (tool === 'zoom') zoomTo('all')
      else if (!picking || selection.length === 0) stop()
      else if (!canEdit()) return
      else if (tool === 'erase') erase()
      else setState({ ...IDLE, tool, chosen: true })
    },
    /** A point that was clicked or typed. */
    point: (at: Point) => {
      if (tool === 'distance') {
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
    /** Typed words for a command that wants words. */
    word: (text: string): boolean => {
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
