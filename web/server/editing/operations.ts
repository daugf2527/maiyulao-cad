import { apply, grow, turn, type Matrix } from '../../shared/matrix.ts'
import type { AddAction, CurveAction, Cut, EachAction, EditTarget, Shape, Vec } from '../../shared/types.ts'

type Operation = Record<string, unknown>

/** What the CLI's `array` takes (`weight` in construction.rs). Its `copy` also takes the rest, such as text. */
const ARRAYS = new Set(['LINE', 'ARC', 'CIRCLE', 'LWPOLYLINE', 'INSERT'])

const named = ({ handle_hex, etype, block }: EditTarget) => ({ handle_hex, etype, ...(block === undefined ? {} : { block }) })

/**
 * The CLI turns and scales in place only, so a copy is made first, where `at` ends up.
 * Turning or scaling it around that same point then puts all of it in its place.
 */
function placed(target: EditTarget, id: string, at: Vec, place: Matrix, change: Operation): Operation[] {
  const { handle_hex, ...kind } = named(target)
  const to = apply(place, at)
  return [{ op: 'copy', handle_hex, ...kind, id, delta: [to[0] - at[0], to[1] - at[1]] }, { ref: id, ...kind, center: to, ...change }]
}

/**
 * The CLI only cuts an end off where another object crosses it. It can lose that crossing by a rounding error when the
 * other object was cut there too, or stop at an earlier one. So it gets a short line at the right place, which goes again.
 */
function cutUp({ handle_hex, ...cut }: Cut, target: EditTarget, id: string): Operation[] {
  if (cut.op === 'delete') return [{ op: 'delete', ...named(target) }]
  if (cut.op !== 'trim') return [{ ...cut, handle_hex }]
  const [from, to] = cut.across
  return [{ op: 'add', type: 'line', id, from, to }, { op: 'trim', handle_hex, against: [id], pick: cut.pick }, { op: 'delete', ref: id, etype: 'LINE' }]
}

/** What the CLI has to do for one of the chosen objects. */
function forOne(action: EachAction, target: EditTarget, id: string): Operation[] {
  switch (action.op) {
    case 'copy':
      return [{ ...action, ...named(target), id }]
    case 'rotate': {
      const { copy_at: at, center, angle_deg } = action
      return at ? placed(target, id, at, turn(center, angle_deg), { op: 'rotate', angle_deg }) : [{ ...action, ...named(target) }]
    }
    case 'scale': {
      const { copy_at: at, center, factor } = action
      return at ? placed(target, id, at, grow(center, factor), { op: 'scale', factor }) : [{ ...action, ...named(target) }]
    }
    case 'set':
      return [{ ...action, handle_hex: target.handle_hex }]
    case 'cuts':
      return action.cuts.filter((cut) => cut.handle_hex === target.handle_hex).flatMap((cut, i) => cutUp(cut, target, `${id}.${i}`))
    case 'mirror':
      return [{ ...action, handles: [target.handle_hex] }]
    case 'array': {
      const { rows, cols, spacing: [dx, dy] } = action
      if (ARRAYS.has(target.etype)) return [{ ...action, handle_hex: target.handle_hex }]
      // One edit may use an object as a source only once, so each copy is made from the one before it.
      const { handle_hex, ...kind } = named(target)
      return Array.from({ length: rows * cols - 1 }, (_, i) => ({
        op: 'copy', ...(i === 0 ? { handle_hex } : { ref: `${id}.${i - 1}` }), ...kind, id: `${id}.${i}`,
        delta: (i + 1) % cols === 0 ? [(1 - cols) * dx, dy] : [dx, 0],
      }))
    }
    case 'polar': {
      // Two mirrors turn by twice the angle between them. Unlike a copy, a mirror may use the same source again.
      const { center, items, step_deg } = action
      const axisAt = (degrees: number): [Vec, Vec] => [center, apply(turn(center, degrees), [center[0] + 1, center[1]])]
      return Array.from({ length: items - 1 }, (_, i) => [
        { op: 'mirror', handles: [target.handle_hex], axis: axisAt(0), keep_source: true, id: `${id}.${i}` },
        { op: 'mirror', handles: [`${id}.${i}`], axis: axisAt(((i + 1) * step_deg) / 2), keep_source: false },
      ]).flat()
    }
    default:
      return [{ ...action, ...named(target) }]
  }
}

/** `owner` is the object that the operation is about. */
export const eachOperation = (action: EachAction, targets: EditTarget[]) =>
  targets.flatMap((target, i) => forOne(action, target, `copy${i}`).map((operation) => ({ owner: target.handle_hex, operation })))

const TOGETHER: CurveAction['op'][] = ['join', 'fillet', 'chamfer']
export function curveOperation(action: CurveAction, targets: EditTarget[]): Operation {
  const handles = targets.map((target) => target.handle_hex)
  return TOGETHER.includes(action.op) ? { ...action, handles } : { ...action, handle_hex: handles[0] }
}

/**
 * The CLI multiplies the distance between the lines of a pattern by the scale twice (`pattern` in properties.rs, issue #541),
 * so it gets the square root. The smoke test counts the lines, and fails when the CLI no longer needs this.
 */
const once = (shape: Shape): Shape => (shape.type === 'hatch' && shape.pattern_scale !== undefined ? { ...shape, pattern_scale: Math.sqrt(shape.pattern_scale) } : shape)

export const additions = ({ shapes, ...common }: AddAction): Operation[] => shapes.map((shape) => ({ ...common, ...once(shape) }))
