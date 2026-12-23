import { useState } from 'react'
import { MAX_TARGETS, type Entity, type Point, type Shape } from '../../../shared/types'
import type { CurveFinder } from '../../lib/curves'
import { distance } from '../../lib/points'
import type { ChangeTool, DrawTool, Edit, Mode, Tool } from '../../lib/types'
import type { Problem } from './changes/ending'
import { FIRST_SETTINGS, fits, preview, run, type Answer, type Picked } from './changes/script'
import { NEEDS_SELECTION, SCRIPTS } from './changes/scripts'
import {
  acceptOffer, addNumber, addPoint, anchorOf, choose, isDone, lineStart, optionsOf, promptFor, shapesOf, startDraft, type Draft,
} from './draft'
import { optionFor } from './options'

type State = {
  tool: Tool
  /** True once the person has said which objects to change. */
  chosen: boolean
  /** Everything that a command that changes objects was told so far. */
  answers: Answer[]
  /** The two points of DIST. */
  from: Point | null
  to: Point | null
  /** The object that is being drawn. */
  draft: Draft | null
}
const IDLE: State = { tool: 'select', chosen: false, answers: [], from: null, to: null, draft: null }

type Options = {
  selection: Entity[]
  /** Knows the exact lines of the drawing. Null until they are there. */
  finder: CurveFinder | null
  /** Tells the person why when the drawing cannot be changed now. */
  canEdit: () => boolean
  onEdit: (edit: Edit) => void
  onProblem: (problem: Problem) => void
  onDraw: (shapes: Shape[]) => void
  onClear: () => void
  onZoom: (scale: number | 'all') => void
  /** Suits the other text in this drawing. */
  textHeight: number
}

const isDraw = (tool: Tool): tool is DrawTool => ['line', 'polyline', 'rectangle', 'circle', 'arc', 'text'].includes(tool)
const isChange = (tool: Tool): tool is ChangeTool => tool in SCRIPTS
/** `2` or `2X` in AutoCAD's ZOOM. */
const SCALE = /^(\d+\.?\d*|\.\d+)X?$/i
const NONE: Shape[] = []

/** The running command: what it asks for next, and what it does with each answer. The steps are AutoCAD's. */
export function useCommand(options: Options) {
  const { selection, finder, canEdit, onEdit, onProblem, onDraw, onClear, onZoom, textHeight } = options
  const [{ tool, draft, answers, from, to, ...state }, setState] = useState(IDLE)
  const [lastHeight, setLastHeight] = useState<number | null>(null)
  const [settings, setSettings] = useState(FIRST_SETTINGS)
  const context = { selection, finder }

  const change = isChange(tool) ? tool : null
  const picking = change !== null && NEEDS_SELECTION.has(change) && !(state.chosen && selection.length > 0)
  const running = change && !picking ? run(SCRIPTS[change], answers, context, settings) : null
  const question = running?.question ?? null
  const step = draft && promptFor(draft)
  const mode: Mode =
    step === 'textLine' ? 'write'
    : draft || tool === 'distance' ? 'point'
    : question ? (question.click ?? 'wait')
    : tool === 'pan' || tool === 'note' ? tool
    : 'select'
  const offeredHeight = lastHeight ?? textHeight

  const keep = (finished: Draft) => {
    const shapes = shapesOf(finished)
    if (shapes.length > 0) onDraw(shapes)
  }
  const stop = () => {
    // The copied objects stay selected for the next copy, so they are let go here.
    if (tool === 'copy' && answers.length > 0) onClear()
    // What was drawn so far stays, as in AutoCAD.
    if (draft) keep(draft)
    // A new radius counts even when no corner was made with it.
    if (running) setSettings(running.settings)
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
  /** Goes on with a change. The command decides from all its answers what comes next. */
  const proceed = (next: ChangeTool, given: Answer[]) => {
    const { ending, question: following, settings: used, kept } = run(SCRIPTS[next], given, context, settings)
    if (following) {
      setState({ ...IDLE, tool: next, chosen: true, answers: given })
      return
    }
    if (ending && 'problem' in ending) {
      onProblem(ending.problem)
      // The person can try another object or point. A command without questions has nothing to go back to.
      if (given.length === 0) setState(IDLE)
      return
    }
    if (ending) onEdit(ending.edit)
    if (ending?.again) setState({ ...IDLE, tool: next, chosen: true, answers: given.slice(0, kept) })
    else {
      setSettings(used)
      setState(IDLE)
    }
  }
  /** Returns false when the question wants something else. */
  const answer = (given: Answer): boolean => {
    if (!change || !question || !fits(question, given)) return false
    // The same point twice has no direction and no distance.
    if (given.kind === 'point' && question.from && distance(question.from, given.at) === 0) return false
    proceed(change, [...answers, given])
    return true
  }
  const begin = (next: ChangeTool) => {
    if (selection.length > MAX_TARGETS) onProblem('EDIT_TOO_MANY')
    else proceed(next, [])
  }

  const zoomTo = (scale: number | 'all') => {
    onZoom(scale)
    stop()
  }
  const wouldBe = (given: Answer | null): Edit | null => {
    if (!change || !question) return null
    if (given && !fits(question, given)) return question.shows ?? null
    const result = given ? preview(SCRIPTS[change], [...answers, given], context, settings) : (question.shows ?? null)
    return typeof result === 'string' ? null : result
  }

  return {
    tool,
    mode,
    /** The point that the next one counts from. */
    from: draft ? anchorOf(draft) : question ? (question.from ?? null) : from,
    to,
    prompt: picking ? ('objects' as const) : (step ?? question?.prompt ?? promptOf(tool, from !== null && to === null)),
    /** Numbers that belong in the prompt. */
    values: question?.values ?? [],
    /** What Enter answers. */
    offer: step === 'textHeight' ? offeredHeight : step === 'textAngle' ? 0 : offerOf(question?.offer),
    options: draft ? optionsOf(draft) : (question?.options ?? []),
    /** True when Enter ends this part of the command, so the page can offer a button for it. */
    canFinish: picking ? selection.length > 0 : step === 'next' || question?.round === true,
    /** What the drawing command has finished so far. */
    shapes: draft ? shapesOf(draft) : NONE,
    /** What it would be with one more point. */
    drawn: draft && ((at: Point | null) => shapesOf((at && addPoint(draft, at)) ?? draft)),
    /** What the change would be with one more point, or as it is now. */
    changed: question && ((at: Point | null) => wouldBe(at && { kind: 'point', at })),
    /** What a click on this object would do. */
    changedBy: (pick: Picked) => wouldBe({ kind: 'pick', pick }),
    /** The chosen objects are about to leave their place. */
    lifting: question?.lifts === true,
    /** Objects that were clicked for this change. */
    picked: running?.picked ?? [],
    /** True for a command that goes on after each change, so undo should not end it. */
    repeats: question?.round === true && tool !== 'copy',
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
      if ((isChange(next) || isDraw(next)) && !canEdit()) {
        setState(IDLE)
        return
      }
      const needsSelection = isChange(next) && NEEDS_SELECTION.has(next)
      if (needsSelection && selection.length > 0) {
        begin(next)
        return
      }
      if (next !== 'pan' && next !== 'zoom') onClear()
      setState({ ...IDLE, tool: next, draft: isDraw(next) ? startDraft(next) : null })
    },
    enter: () => {
      if (draft) {
        if (!advance(acceptOffer(draft, offeredHeight))) stop()
      } else if (tool === 'zoom') zoomTo('all')
      else if (question?.offer) answer(question.offer)
      else if (picking && selection.length > 0) begin(change)
      else stop()
    },
    /** Takes back the last point of the object that is being drawn. Returns false when there is none. */
    undoPoint: () => draft !== null && draft.points.length > 0 && mode === 'point' && advance(choose(draft, 'undo')),
    /** A point that was clicked or typed. */
    point: (at: Point) => {
      if (draft) advance(addPoint(draft, at))
      else if (question) answer({ kind: 'point', at })
      else if (tool === 'distance') {
        setState({ ...IDLE, tool, from: from && !to ? from : at, to: from && !to ? at : null })
      }
    },
    /** An object that was clicked. */
    pick: (pick: Picked) => void answer({ kind: 'pick', pick }),
    /** Typed words for a command that wants words, such as an option or a size. */
    word: (text: string): boolean => {
      if (draft) {
        const option = optionFor(optionsOf(draft), text)
        return advance(option ? choose(draft, option) : addNumber(draft, Number(text)))
      }
      if (question) {
        const option = optionFor(question.options ?? [], text)
        if (option) return answer({ kind: 'option', id: option })
        return Number.isFinite(Number(text)) && answer({ kind: 'number', value: Number(text) })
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

const offerOf = (offer: Answer | undefined) => (offer?.kind === 'number' ? offer.value : offer?.kind === 'option' ? offer.id : null)

const promptOf = (tool: Tool, hasFirst: boolean) => {
  if (tool === 'distance') return hasFirst ? ('second' as const) : ('first' as const)
  return tool === 'note' || tool === 'zoom' ? tool : null
}
