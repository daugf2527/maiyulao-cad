import type { Point } from '../../../../shared/types.ts'
import type { Option } from '../options.ts'
import type { Answer, Picked, Question } from './script.ts'

export type Asking<T> = Generator<Question, T, Answer>

export const isPositive = (value: number) => value > 0
export const isAny = () => true
export const optionOf = (id: Option): Answer => ({ kind: 'option', id })
/** Enter takes this value. */
export const offering = (value: number): Pick<Question, 'offer'> => ({ offer: { kind: 'number', value } })

/** `fits` in script.ts lets only the kinds through that a question asks for. */
export const wrongKind = (answer: Answer) => new TypeError(`This question does not take a ${answer.kind}.`)

export function* askPoint(question: Question): Asking<Point> {
  const answer = yield { ...question, click: 'point' }
  if (answer.kind !== 'point') throw wrongKind(answer)
  return answer.at
}
export function* askPick(question: Question): Asking<Picked> {
  const answer = yield { ...question, click: 'pick' }
  if (answer.kind !== 'pick') throw wrongKind(answer)
  return answer.pick
}
export function* askNumber(question: Question): Asking<number> {
  const answer = yield question
  if (answer.kind !== 'number') throw wrongKind(answer)
  return answer.value
}
export function* askOption(question: Question): Asking<Option> {
  const answer = yield question
  if (answer.kind !== 'option') throw wrongKind(answer)
  return answer.id
}
/** A size that is typed or shown on the drawing: with one point, counted from `from`, or else with two. */
export function* askSize(question: Question, read: (from: Point, to: Point) => number): Asking<number | Option> {
  const answer = yield { number: isPositive, ...question, click: 'point' }
  if (answer.kind === 'number') return answer.value
  if (answer.kind === 'option') return answer.id
  if (answer.kind !== 'point') throw wrongKind(answer)
  return read(question.from ?? answer.at, question.from ? answer.at : yield* askPoint({ prompt: 'second', from: answer.at }))
}
