import type { DimStyle, Entity, HatchPattern, Justify, Point, Shape } from '../../../../shared/types.ts'
import type { Curve, CurveFinder } from '../../../lib/curves.ts'
import type { Edit } from '../../../lib/types.ts'
import type { Option } from '../options.ts'
import type { Addition, Outcome } from './ending.ts'

export type ChangePrompt =
  | 'base' | 'second' | 'first' | 'angle' | 'refAngle' | 'newAngle' | 'factor' | 'refLength' | 'newLength' | 'mirrorFirst' | 'mirrorSecond'
  | 'order' | 'references'
  | 'eraseSource' | 'arrayKind' | 'rows' | 'columns' | 'rowGap' | 'columnGap' | 'otherCorner' | 'arrayCenter' | 'items' | 'fillAngle'
  | 'offsetDistance' | 'offsetObject' | 'offsetSide' | 'offsetThrough' | 'trimObject' | 'extendObject' | 'breakObject' | 'breakFirst' | 'breakSecond'
  | 'ellipseFirst' | 'ellipseSecond' | 'ellipseEnd' | 'ellipseOther' | 'center' | 'sizeFirst' | 'sizeSecond' | 'sizeLine' | 'sizeRound' | 'sizeSide' | 'sizeSideOther'
  | 'leaderFirst' | 'leaderNext' | 'textLine' | 'paragraph' | 'corner' | 'textHeight' | 'hatchInside' | 'hatchPattern' | 'hatchScale' | 'hatchAngle'
  | 'filletRadius' | 'chamferFirst' | 'chamferSecond' | 'roundFirst' | 'roundSecond' | 'cutFirst' | 'cutSecond'

/** One object that was clicked, and where. */
export type Picked = { curve: Curve; at: Point; shift: boolean }
export type Answer =
  | { kind: 'point'; at: Point }
  | { kind: 'number'; value: number }
  | { kind: 'option'; id: Option }
  | { kind: 'select'; objects: Entity[] }
  | { kind: 'pick'; pick: Picked }
  | { kind: 'text'; value: string }
/** A text that is typed in its own place. With a `width` it has several lines. */
export type Write = { at: Point; height: number; justify: Justify; width?: number }

export type Question = {
  prompt: ChangePrompt
  /** What a click on the drawing answers. */
  click?: 'point' | 'pick' | 'select'
  /** Which typed numbers fit. */
  number?: (value: number) => boolean
  options?: Option[]
  /** What Enter answers. Without it, Enter ends the command. */
  offer?: Answer
  /** What is in use and the prompt mentions, such as the radius. */
  values?: (number | HatchPattern)[]
  /** The point that a distance and an angle count from. */
  from?: Point
  /** What the change would be so far, while the last details are asked. */
  shows?: Edit
  /** The same for a command that adds something. */
  draws?: Shape[]
  write?: Write
  /** The point is anywhere inside an area, so nothing pulls it toward a line. */
  inside?: boolean
  /** The point is the opposite corner of a box, so ortho does not hold it straight. */
  box?: boolean
  /** No line from the last point to the pointer. */
  bare?: boolean
  /** Undo takes back the last answer. */
  steps?: boolean
  /** True while the chosen objects themselves follow the pointer, and not a copy. */
  lifts?: boolean
  /** A command that goes on after a change starts again here. */
  round?: boolean
}

/** The sizes that were used last. The next command offers them again, as AutoCAD does. */
export type Settings = {
  /** Without one, new text suits the other text in the drawing. */
  textHeight: number | null
  offset: number | null
  radius: number
  /** ROTATE and SCALE offer nothing the first time, because 0 and 1 change nothing. */
  angle: number | null
  factor: number | null
  distances: [number, number]
  rows: number
  columns: number
  items: number
  /** Without a scale, one is worked out that suits the first area. */
  hatch: { pattern: HatchPattern; scale: number | null; angle: number }
}
export const FIRST_SETTINGS: Settings = {
  textHeight: null, offset: null, radius: 0, angle: null, factor: null, distances: [0, 0], rows: 3, columns: 4, items: 6, hatch: { pattern: 'ANSI31', scale: null, angle: 0 },
}

export type Context = {
  selection: Entity[]
  finder: CurveFinder | null
  /** The style and the text height that new sizes and texts get. */
  dimStyle: DimStyle
  textHeight: number
  /** How many millimetres the CLI takes one drawing unit for when it scales a pattern. */
  patternUnit: number
}
export type Ending = (Outcome | Addition) & { again?: boolean }
/**
 * A command, written as the questions that it asks. It is run again from the start with all answers for every
 * preview, so it must not keep anything outside itself. It may change `settings`, which is its own copy.
 */
export type Script = (context: Context, settings: Settings) => Iterator<Question, Ending | null, Answer>

type Run = {
  /** The next question, or null when the command has all it needs. */
  question: Question | null
  ending: Ending | null
  settings: Settings
  /** What was clicked since the command last started again. */
  picked: Curve[]
  /** How many answers stay when the command goes on. */
  kept: number
}

export function run(script: Script, answers: Answer[], context: Context, settings: Settings): Run {
  const own: Settings = { ...settings }
  const steps = script(context, own)
  let step = steps.next()
  let kept = 0
  let picked: Curve[] = []
  for (const [i, answer] of answers.entries()) {
    if (step.done) break
    if (step.value.round) [kept, picked] = [i, []]
    if (answer.kind === 'pick') picked.push(answer.pick.curve)
    step = steps.next(answer)
  }
  return step.done
    ? { question: null, ending: step.value, settings: own, picked, kept }
    : { question: step.value, ending: null, settings: own, picked, kept }
}

export function fits({ click, number, options, write }: Question, answer: Answer): boolean {
  if (answer.kind === 'number') return number?.(answer.value) ?? false
  if (answer.kind === 'text') return write !== undefined
  return answer.kind === 'option' ? (options?.includes(answer.id) ?? false) : answer.kind === click
}

/** What one more answer would do. A problem means that the answer does not work, so the question stays. */
export function preview(script: Script, answers: Answer[], context: Context, settings: Settings): Ending | null {
  const { question, ending } = run(script, answers, context, settings)
  return question ? shownBy(question) : ending
}
/** What a question shows before it is answered. */
export const shownBy = ({ shows, draws }: Question): Ending | null => (shows ? { edit: shows } : draws ? { draw: draws } : null)
