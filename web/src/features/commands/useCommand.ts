import { useEffect, useEffectEvent, useRef, useState } from 'react'
import { MAX_TARGETS, type DimStyle, type Entity, type Point, type Shape } from '../../../shared/types.ts'
import type { CurveFinder } from '../../lib/curves.ts'
import { distance } from '../../lib/points.ts'
import type { DrawTool, Edit, Mode, PickStatus, ScriptTool, Tool } from '../../lib/types.ts'
import type { Problem } from './changes/ending.ts'
import { cutAll, type Crossed } from './changes/fence.ts'
import { previewsOf } from './changes/previews.ts'
import { FIRST_SETTINGS, fits, run, type Answer, type Picked } from './changes/script.ts'
import { isAdding, NEEDS_SELECTION, SCRIPTS } from './changes/scripts.ts'
import {
  addNumber, addPoint, anchorOf, choose, isDone, lineStart, offerFor, optionsOf, promptFor, shapesOf, startDraft, type Draft, type Sizes,
} from './draft.ts'
import { optionFor, type Option } from './options.ts'
import { readZoom, ZOOM_OPTIONS, type ZoomTo } from './zoom.ts'

type State = {
  tool: Tool
  /** True once the person has said which objects to change. */
  chosen: boolean
  /** The first selection stays fixed while the command asks for reference objects. */
  subjects?: Entity[]
  /** True when the objects were picked for this command, and not selected before it. They are let go when it is cancelled. */
  own: boolean
  /** Everything that a command that asks questions was told so far. */
  answers: Answer[]
  /** How many changes this command has made. Undo takes back only those, and the command goes on. */
  made: number
  /** The first point of DIST. */
  from: Point | null
  /** The object that is being drawn. */
  draft: Draft | null
}
const IDLE: State = { tool: 'select', chosen: false, own: false, answers: [], made: 0, from: null, draft: null }

/** A finished measurement. */
export type Measured = { from: Point; to: Point }

type Options = {
  selection: Entity[]
  picks: PickStatus
  /** Knows the exact lines of the drawing. Null until they are there. */
  finder: CurveFinder | null
  /** Tells the person why when the drawing cannot be changed now. */
  canEdit: () => boolean
  onEdit: (edit: Edit) => void
  onProblem: (problem: Problem) => void
  onDraw: (shapes: Shape[]) => void
  onClear: () => void
  /** Lets go of objects that were picked for a command which does not go on, also of a click that is still being looked up. */
  onDrop: () => void
  onZoom: (to: ZoomTo) => void
  /** Returns false when there is nothing to take back yet. */
  onUndo: () => boolean
  onSelectAll: () => void
  /** Selects the objects of the last change again. */
  onSelectPrevious: () => void
  /** Suits the other text in this drawing. */
  textHeight: number
  /** The style that new dimensions get. */
  dimStyle: DimStyle
  /** How many millimetres the CLI takes one drawing unit for when it scales a pattern. */
  patternUnit: number
}

const isDraw = (tool: Tool): tool is DrawTool => ['line', 'polyline', 'rectangle', 'circle', 'arc', 'text'].includes(tool)
const isScript = (tool: Tool): tool is ScriptTool => tool in SCRIPTS
const isCutting = (tool: Tool) => tool === 'trim' || tool === 'extend'
const NONE: Shape[] = []
const NO_VALUES: number[] = []

/** The running command: what it asks for next, and what it does with each answer. The steps are AutoCAD's. */
export function useCommand(options: Options) {
  const { selection, finder, canEdit, onEdit, onProblem, onDraw, onClear, onDrop, onZoom, onUndo, dimStyle, patternUnit } = options
  const [current, setState] = useState(IDLE)
  const { tool, draft, answers, from, ...state } = current
  const deferredEnter = useRef<State | null>(null)
  const [sizes, setSizes] = useState<Pick<Sizes, 'radius'>>({ radius: null })
  /** Where the last line ended. The next one can go on from there. */
  const [lastEnd, setLastEnd] = useState<Point | null>(null)
  const [settings, setSettings] = useState(FIRST_SETTINGS)
  /** The last distance. DIST has ended by then, but its answer stays on the drawing until the next command or Escape. */
  const [measured, setMeasured] = useState<Measured | null>(null)
  const textHeight = settings.textHeight ?? options.textHeight
  const context = { selection: state.subjects ?? selection, finder, dimStyle, textHeight, patternUnit }

  const script = isScript(tool) ? tool : null
  const picking = script !== null && NEEDS_SELECTION.has(script) && !(state.chosen && context.selection.length > 0)
  // Nothing is selected any more, such as after closing its card. The command asks again, and what is picked now is its own.
  if (picking && !state.own) setState((now) => ({ ...now, chosen: false, own: true }))
  const running = script && !picking ? run(SCRIPTS[script], answers, context, settings) : null
  const question = running?.question ?? null
  const step = draft && promptFor(draft)
  const mode: Mode =
    step === 'textLine' || question?.write ? 'write'
    : step === 'textJustify' ? 'wait'
    : draft || tool === 'distance' ? 'point'
    : question ? (question.click ?? 'wait')
    : tool === 'pan' || tool === 'note' || tool === 'zoom' ? tool
    : 'select'
  const adds = script !== null && isAdding(script)
  const canContinue = (draft?.tool === 'line' || draft?.tool === 'polyline') && draft.points.length === 0 && lastEnd !== null
  const drawOptions: Option[] = canContinue ? ['lastPoint'] : draft ? optionsOf(draft) : []
  const drawOffer = draft && offerFor(draft, { ...sizes, height: textHeight })

  /** The drawing can get locked while a command runs, such as when the AI starts to draw. What is half done then waits. */
  const mustWait = (finished: Draft) => shapesOf(finished).length > 0 && !canEdit()
  const keep = (finished: Draft) => {
    const shapes = shapesOf(finished)
    if (shapes.length === 0 || !canEdit()) return
    onDraw(shapes)
    const [shape] = shapes
    if (shape?.type === 'circle') setSizes({ radius: shape.radius })
    if (finished.tool === 'line' || finished.tool === 'polyline') setLastEnd((finished.closed ? finished.points[0] : finished.points.at(-1)) ?? null)
  }
  const stop = () => {
    // The copied objects stay selected for the next copy, so they are let go here.
    if (tool === 'copy' && state.made > 0) onClear()
    if (state.own) onDrop()
    // PAN and ZOOM are for looking at it.
    if (tool === 'select') setMeasured(null)
    // What was drawn so far stays, as in AutoCAD.
    if (draft) keep(draft)
    // A new radius counts even when no corner was made with it.
    if (running) setSettings(running.settings)
    setState(IDLE)
  }
  /** Goes on with the drawing. Returns false when the answer did not fit. */
  const advance = (next: Draft | null): boolean => {
    if (!next) return false
    if (isDone(next) && mustWait(next)) return true
    if (next.height !== null) setSettings((all) => ({ ...all, textHeight: next.height }))
    if (isDone(next)) keep(next)
    setState(isDone(next) ? IDLE : { ...IDLE, tool, draft: next })
    return true
  }
  /** Goes on with a change. The command decides from all its answers what comes next. Returns false when it has to wait. */
  const proceed = (next: ScriptTool, given: Answer[]): boolean => {
    const { ending, question: following, settings: used, kept } = run(SCRIPTS[next], given, context, settings)
    // A command that has just started has no answers yet.
    const made = given.length > 0 ? state.made : 0
    if (following) {
      const references = following.click === 'select'
      if (references) onDrop()
      setState({ ...IDLE, tool: next, chosen: true, own: references || state.own, answers: given, made, subjects: references ? selection : undefined })
      return true
    }
    if (ending && 'problem' in ending) {
      onProblem(ending.problem)
      // The person can try another object or point. A command without questions has nothing to go back to.
      if (given.length === 0) {
        if (state.own) onDrop()
        setState(IDLE)
      }
      return true
    }
    if (ending && !canEdit()) {
      // Only the order has nothing left to answer.
      if (next === 'drawOrder') stop()
      return false
    }
    if (ending && 'edit' in ending) onEdit(ending.edit)
    else if (ending) onDraw(ending.draw)
    else if (state.own) onDrop()
    // A new pattern counts for the next area too, and a new height also when no text was typed.
    setSettings(used)
    if (ending?.again) setState({ ...IDLE, tool: next, chosen: true, own: state.own, answers: given.slice(0, kept), made: made + 1 })
    else setState(IDLE)
    return true
  }
  /** Returns false when the question wants something else. */
  const answer = (given: Answer): boolean => {
    if (!script || !question || !fits(question, given)) return false
    // The same point twice has no direction and no distance.
    if (given.kind === 'point' && question.from && distance(question.from, given.at) === 0) return false
    proceed(script, [...answers, given])
    return true
  }
  const begin = (next: ScriptTool) => {
    if (selection.length > MAX_TARGETS) onProblem('EDIT_TOO_MANY')
    else proceed(next, [])
  }

  const zoomTo = (to: ZoomTo) => {
    onZoom(to)
    stop()
  }
  /** Takes back one step of the running command, as AutoCAD's Undo option does. Returns false when it has done nothing yet. */
  const undoStep = (): boolean => {
    if (draft) return draft.points.length > 0 && mode === 'point' && advance(choose(draft, 'undo'))
    if (running && question?.steps && answers.length > 0) {
      setState((now) => ({ ...now, answers: answers.slice(0, -1) }))
      return true
    }
    if (!running || state.made === 0) return false
    if (!canEdit()) return true
    // What was half done is dropped, and the command asks for the next object again.
    if (onUndo()) setState((now) => ({ ...now, made: now.made - 1, answers: question?.round ? answers : answers.slice(0, running.kept) }))
    return true
  }
  const enter = () => {
    if (tool === 'drawOrder' && options.picks === 'pending' && (picking || state.subjects)) {
      deferredEnter.current = current
      return
    }
    if (draft) {
      const next = canContinue ? addPoint(draft, lastEnd) : drawOffer === null ? null : addNumber(draft, drawOffer)
      if (!advance(next) && !mustWait(draft)) stop()
    } else if (tool === 'zoom') zoomTo('all')
    else if (question?.offer) answer(question.offer)
    else if (state.subjects && selection.length > 0) {
      const moved = new Set(state.subjects.map(({ handle_hex }) => handle_hex))
      const objects = selection.filter(({ handle_hex }) => !moved.has(handle_hex))
      if (!objects.length) onProblem('EDIT_REFERENCE')
      else if (objects.length > MAX_TARGETS) onProblem('EDIT_TOO_MANY')
      else answer({ kind: 'select', objects })
    } else if (picking && selection.length > 0) begin(script)
    else stop()
  }
  // Use the selection that includes the final click. Escape or a new command
  // replaces the command state, so its predecessor's Enter no longer counts.
  const confirm = useEffectEvent(() => {
    if (options.picks === 'ready' && current === deferredEnter.current) enter()
    deferredEnter.current = null
  })
  useEffect(() => {
    if (options.picks !== 'pending' && deferredEnter.current) confirm()
  }, [options.picks])

  const previews = script && question ? previewsOf(SCRIPTS[script], question, answers, context, settings) : null
  /** What dragging over these lines would do. Shift swaps the two commands, as it does for a click. */
  const cutBy = (crossed: Crossed[], shift: boolean): Edit | null =>
    finder && cutAll((tool === 'trim') !== shift ? 'trim' : 'extend', crossed, finder)

  return {
    tool,
    mode,
    /** The point that the next one counts from. */
    from: draft ? anchorOf(draft) : question ? (question.from ?? null) : from,
    measured,
    /** A reference click must reach past the objects being reordered. */
    subjects: state.subjects,
    prompt: picking ? ('objects' as const) : (step ?? question?.prompt ?? promptOf(tool, from !== null)),
    /** Numbers that belong in the prompt. */
    values: question?.values ?? NO_VALUES,
    /** What Enter answers. */
    offer: canContinue ? 'lastPoint' : tool === 'zoom' ? 'extents' : (drawOffer ?? offerOf(question?.offer)),
    options: draft ? drawOptions : tool === 'zoom' ? ZOOM_OPTIONS : [...(question?.options ?? []), ...(question?.round && state.made > 0 ? ['undo' as const] : [])],
    /** True when Enter ends this part of the command, so the page can offer a button for it. */
    canFinish: picking || state.subjects ? selection.length > 0 : step === 'next' || question?.round === true,
    /** What the drawing command has finished so far. */
    shapes: draft ? shapesOf(draft) : question?.draws ?? NONE,
    /** What it would be with one more point. */
    drawn: draft
      ? (at: Point | null) => shapesOf((at && addPoint(draft, at)) ?? draft)
      : previews && adds ? (at: Point | null) => previews.drawnBy(at && { kind: 'point', at }) : null,
    /** True while the next point is anywhere inside a closed area. */
    inside: question?.inside === true,
    /** True while the next point is the opposite corner of a box. */
    boxed: draft?.tool === 'rectangle' || question?.box === true,
    /** False when a line to the last point would only be in the way. */
    ruler: draft ? draft.tool === 'circle' || draft.tool === 'arc' || draft.tool === 'text' : !question?.bare,
    /** What the change would be with one more point, or as it is now. */
    changed: previews && !adds ? (at: Point | null) => previews.editBy(at && { kind: 'point', at }) : null,
    /** What a click on this object would do. */
    changedBy: (pick: Picked) => previews?.editBy({ kind: 'pick', pick }) ?? null,
    /** Only TRIM and EXTEND take many lines with one drag. */
    fence: isCutting(tool)
      ? {
          preview: cutBy,
          onCross: (crossed: Crossed[], shift: boolean) => {
            const edit = cutBy(crossed, shift)
            if (!edit || !canEdit()) return
            onEdit(edit)
            setState((now) => ({ ...now, made: now.made + 1 }))
          },
        }
      : null,
    /** The chosen objects are about to leave their place. */
    lifting: question?.lifts === true,
    /** Objects that were clicked for this change. */
    picked: running?.picked ?? [],
    writing: script && question?.write
      ? {
          ...question.write,
          rotation: 0,
          earlier: answers.some(({ kind }) => kind === 'text'),
          onLine: (value: string) => void answer({ kind: 'text', value }),
          // An empty line ends it.
          onFinish: (value: string) => proceed(script, [...answers, ...(value.trim() === '' ? [''] : [value, '']).map((line): Answer => ({ kind: 'text', value: line }))]),
        }
      : draft && mode === 'write'
      ? {
          at: lineStart(draft, draft.lines.length),
          height: draft.height!,
          rotation: draft.rotation!,
          justify: draft.justify,
          earlier: draft.lines.length > 0,
          onLine: (text: string) => void advance({ ...draft, lines: [...draft.lines, text] }),
          onFinish: (text: string) => {
            const finished = { ...draft, lines: [...draft.lines, text] }
            if (mustWait(finished)) return false
            keep(finished)
            setState(IDLE)
            return true
          },
        }
      : null,
    stop,
    /** For another sheet, where the last distance means nothing. */
    forgetMeasured: () => setMeasured(null),
    start: (next: Tool) => {
      if (draft) keep(draft)
      if (running) setSettings(running.settings)
      // Another button was pressed in the middle of a command, which cancels it. The new one asks for its own objects.
      if (state.own) onDrop()
      if (next !== 'pan' && next !== 'zoom') setMeasured(null)
      if ((isScript(next) || isDraw(next)) && !canEdit()) {
        setState(IDLE)
        return
      }
      const needsSelection = isScript(next) && NEEDS_SELECTION.has(next)
      if (needsSelection && !state.own && selection.length > 0) {
        begin(next)
        return
      }
      if (next !== 'pan' && next !== 'zoom') onClear()
      setState({ ...IDLE, tool: next, own: needsSelection, draft: isDraw(next) ? startDraft(next) : null })
    },
    enter,
    undoStep,
    zoomTo,
    /** A point that was clicked or typed. */
    point: (at: Point) => {
      if (draft) advance(addPoint(draft, at))
      else if (question) answer({ kind: 'point', at })
      else if (tool === 'distance' && !from) setState({ ...IDLE, tool, from: at })
      else if (tool === 'distance' && from) {
        setMeasured({ from, to: at })
        setState(IDLE)
      }
    },
    /** An object that was clicked. */
    pick: (pick: Picked) => void answer({ kind: 'pick', pick }),
    /** Typed words for a command that wants words, such as an option or a size. */
    word: (text: string): boolean => {
      if (draft) {
        if (canContinue && optionFor(['lastPoint'], text)) return advance(addPoint(draft, lastEnd))
        const option = optionFor(optionsOf(draft), text)
        return advance(option ? choose(draft, option) : addNumber(draft, Number(text)))
      }
      if (picking || state.subjects) {
        const all = optionFor(['all'], text)
        if (!all && !optionFor(['previous'], text)) return false
        if (all) options.onSelectAll()
        else options.onSelectPrevious()
        return true
      }
      if (question) {
        const option = optionFor(question.options ?? [], text)
        if (option && option !== 'undo') return answer({ kind: 'option', id: option })
        if (optionFor(['undo'], text) && undoStep()) return true
        return Number.isFinite(Number(text)) && answer({ kind: 'number', value: Number(text) })
      }
      const to = tool === 'zoom' ? readZoom(text) : null
      if (to !== null) zoomTo(to)
      return to !== null
    },
  }
}

const offerOf = (offer: Answer | undefined) => (offer?.kind === 'number' ? offer.value : offer?.kind === 'option' ? offer.id : null)

const promptOf = (tool: Tool, hasFirst: boolean) => {
  if (tool === 'distance') return hasFirst ? ('second' as const) : ('first' as const)
  return tool === 'note' || tool === 'zoom' ? tool : null
}
