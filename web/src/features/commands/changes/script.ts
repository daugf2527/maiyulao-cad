import type { Entity, Point } from '../../../../shared/types.ts'
import type { Curve, CurveFinder } from '../../../lib/curves.ts'
import type { Edit } from '../../../lib/types.ts'
import type { Option } from '../options.ts'
import type { Outcome, Problem } from './ending.ts'

export type ChangePrompt =
  | 'base' | 'second' | 'first' | 'angle' | 'refAngle' | 'newAngle' | 'factor' | 'refLength' | 'newLength' | 'mirrorFirst' | 'mirrorSecond'
  | 'eraseSource' | 'arrayKind' | 'rows' | 'columns' | 'rowGap' | 'columnGap' | 'otherCorner' | 'arrayCenter' | 'items' | 'fillAngle'
  | 'offsetDistance' | 'offsetObject' | 'offsetSide' | 'offsetThrough' | 'trimObject' | 'extendObject' | 'breakObject' | 'breakFirst' | 'breakSecond'
  | 'filletRadius' | 'chamferFirst' | 'chamferSecond' | 'roundFirst' | 'roundSecond' | 'cutFirst' | 'cutSecond'

/** One object that was clicked, and where. */
export type Picked = { curve: Curve; at: Point; shift: boolean }
export type Answer =
  | { kind: 'point'; at: Point }
  | { kind: 'number'; value: number }
  | { kind: 'option'; id: Option }
  | { kind: 'pick'; pick: Picked }

export type Question = {
  prompt: ChangePrompt
  /** What a click on the drawing answers. */
  click?: Exclude<Answer['kind'], 'number' | 'option'>
  /** Which typed numbers fit. */
  number?: (value: number) => boolean
  options?: Option[]
  /** What Enter answers. Without it, Enter ends the command. */
  offer?: Answer
  /** Sizes in use that the prompt mentions, such as the radius. */
  values?: number[]
  /** The point that a distance and an angle count from. */
  from?: Point
  /** What the change would be so far, while the last details are asked. */
  shows?: Edit
  /** True while the chosen objects themselves follow the pointer, and not a copy. */
  lifts?: boolean
  /** A command that goes on after a change starts again here. */
  round?: boolean
}

/** The sizes that were used last. The next command offers them again, as AutoCAD does. */
export type Settings = {
  offset: number | null
  radius: number
  /** ROTATE and SCALE offer nothing the first time, because 0 and 1 change nothing. */
  angle: number | null
  factor: number | null
  distances: [number, number]
  rows: number
  columns: number
  items: number
}
export const FIRST_SETTINGS: Settings = { offset: null, radius: 0, angle: null, factor: null, distances: [0, 0], rows: 3, columns: 4, items: 6 }

export type Context = { selection: Entity[]; finder: CurveFinder | null }
export type Ending = Outcome & { again?: boolean }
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

export function fits({ click, number, options }: Question, answer: Answer): boolean {
  if (answer.kind === 'number') return number?.(answer.value) ?? false
  return answer.kind === 'option' ? (options?.includes(answer.id) ?? false) : answer.kind === click
}

/** What one more answer would do. A problem means that the answer does not work, so the question stays. */
export function preview(script: Script, answers: Answer[], context: Context, settings: Settings): Edit | Problem | null {
  const { question, ending } = run(script, answers, context, settings)
  if (question) return question.shows ?? null
  return ending && ('edit' in ending ? ending.edit : ending.problem)
}
