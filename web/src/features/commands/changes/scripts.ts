import { boxOfAll } from '../../../../shared/box.ts'
import { MAX_CELLS, type ChangeAction, type Point, type Vec } from '../../../../shared/types.ts'
import { toPoint, toVec } from '../../../lib/edges.ts'
import { angle, distance } from '../../../lib/points.ts'
import type { Edit, ScriptTool } from '../../../lib/types.ts'
import type { Option } from '../options.ts'
import { dimension, radial, angular, straight } from '../objects/dimension.ts'
import { ellipse } from '../objects/ellipse.ts'
import { hatch } from '../objects/hatch.ts'
import { leader } from '../objects/leader.ts'
import { mtext } from '../objects/mtext.ts'
import { askNumber, askOption, askPick, askPoint, askSize, isAny, isPositive, offering, optionOf, wrongKind, type Asking } from './ask.ts'
import { corner } from './corner.ts'
import { breakUp, extend, trim } from './cutting.ts'
import type { Outcome } from './ending.ts'
import { join } from './join.ts'
import { offset } from './offset.ts'
import { FIRST_SETTINGS, type Context, type Ending, type Picked, type Question, type Script, type Settings } from './script.ts'

const isSize = (value: number) => value >= 0
const isCount = (value: number) => Number.isInteger(value) && value >= 1 && value <= MAX_CELLS
const minus = (a: Point, b: Point): Vec => [a.x - b.x, a.y - b.y]
const make = (action: ChangeAction): { edit: Edit } => ({ edit: { action } })

/** Any point of the chosen objects that is not the centre itself. A copy is placed by it. */
function handleOf({ selection }: Context, center: Vec): Vec {
  const [xmin, ymin, xmax, ymax] = boxOfAll(selection.map((entity) => entity.bbox))
  const away = (p: Vec) => distance(toPoint(p), toPoint(center))
  const [low, high]: [Vec, Vec] = [[xmin, ymin], [xmax, ymax]]
  return away(low) > away(high) ? low : high
}

function* move(): Asking<Ending | null> {
  const from = yield* askPoint({ prompt: 'base' })
  const to = yield* askPoint({ prompt: 'second', from, lifts: true })
  return make({ op: 'move', delta: minus(to, from) })
}

function* copy(): Asking<Ending | null> {
  const from = yield* askPoint({ prompt: 'base' })
  const to = yield* askPoint({ prompt: 'second', from, round: true })
  return { ...make({ op: 'copy', delta: minus(to, from) }), again: true }
}

/** ROTATE and SCALE ask the same: a base point, and then a value that can also be a copy or count from a reference. */
const around = (kind: 'rotate' | 'scale'): Script =>
  function* (context, settings) {
    const turns = kind === 'rotate'
    const read = turns ? angle : distance
    const from = yield* askPoint({ prompt: 'base' })
    const center = toVec(from)
    let copies = false
    let reference: number | null = null
    const last = turns ? settings.angle : settings.factor
    for (;;) {
      const prompt = reference === null ? (turns ? 'angle' : 'factor') : turns ? 'newAngle' : 'newLength'
      const options: Option[] = [...(copies ? [] : ['copy' as const]), ...(reference === null ? ['reference' as const] : [])]
      const value = yield* askSize({ prompt, from, options, lifts: !copies, number: turns ? isAny : isPositive, ...(last === null || reference !== null ? {} : offering(last)) }, read)
      if (value === 'copy') copies = true
      else if (value === 'reference') {
        reference = Number(yield* askSize(turns ? { prompt: 'refAngle', number: isAny, ...offering(0) } : { prompt: 'refLength', ...offering(1) }, read))
      } else {
        const copy_at = copies ? { copy_at: handleOf(context, center) } : {}
        if (turns) {
          const angle_deg = Number(value) - (reference ?? 0)
          if (angle_deg % 360 === 0) return null
          settings.angle = angle_deg
          return make({ op: 'rotate', center, angle_deg, ...copy_at })
        }
        const factor = Number(value) / (reference ?? 1)
        if (factor === 1 || factor === 0) return null
        settings.factor = factor
        return make({ op: 'scale', center, factor, ...copy_at })
      }
    }
  }

function* mirror(): Asking<Ending | null> {
  const from = yield* askPoint({ prompt: 'mirrorFirst' })
  const to = yield* askPoint({ prompt: 'mirrorSecond', from })
  const flipped = (keep_source: boolean) => make({ op: 'mirror', axis: [toVec(from), toVec(to)], keep_source })
  const erase = yield* askOption({ prompt: 'eraseSource', options: ['yes', 'no'], offer: optionOf('no'), shows: flipped(true).edit })
  return flipped(erase === 'no')
}

function* polar(settings: Settings) {
  const center = toVec(yield* askPoint({ prompt: 'arrayCenter' }))
  const items = yield* askNumber({ prompt: 'items', number: (n) => isCount(n) && n > 1, ...offering(settings.items) })
  settings.items = items
  const ring = (fill: number) => {
    // A full circle has no last object, because that would be on top of the first one.
    const step_deg = Math.abs(fill) >= 360 ? fill / items : fill / (items - 1)
    return make({ op: 'polar', center, items, step_deg })
  }
  const fits = (fill: number) => fill !== 0 && Math.abs(fill) <= 360
  return ring(yield* askNumber({ prompt: 'fillAngle', number: fits, ...offering(360), shows: ring(360).edit }))
}

function* array(context: Context, settings: Settings): Asking<Ending | null> {
  const kind = yield* askOption({ prompt: 'arrayKind', options: ['rectangular', 'polar'], offer: optionOf('rectangular') })
  if (kind === 'polar') return yield* polar(settings)
  const rows = yield* askNumber({ prompt: 'rows', number: isCount, ...offering(settings.rows) })
  const usual = Math.max(settings.columns, rows > 1 ? 1 : 2)
  const cols = yield* askNumber({ prompt: 'columns', number: (n) => isCount(n) && n * rows > 1 && n * rows <= MAX_CELLS, ...offering(usual) })
  Object.assign(settings, { rows, columns: cols })
  const grid = (dx: number, dy: number) => make({ op: 'array', rows, cols, spacing: [cols > 1 ? dx : 0, rows > 1 ? dy : 0] })

  // Half the size of the objects is left between them, as in AutoCAD.
  const [xmin, ymin, xmax, ymax] = boxOfAll(context.selection.map((entity) => entity.bbox))
  const [width, height] = [xmax - xmin, ymax - ymin]
  const roomy = (size: number) => Number((1.5 * (size || width || height || 1)).toPrecision(3))

  let dy = roomy(height)
  if (rows > 1) {
    const gap = yield* askGap({ prompt: 'rowGap', ...offering(dy), shows: grid(roomy(width), dy).edit })
    if (typeof gap !== 'number') return grid(gap[0] || roomy(width), gap[1] || dy)
    dy = gap
  }
  if (cols === 1) return grid(0, dy)
  const gap = yield* askGap({ prompt: 'columnGap', ...offering(roomy(width)), shows: grid(roomy(width), dy).edit })
  // The row spacing is already answered.
  return grid(typeof gap === 'number' ? gap : gap[0] || roomy(width), dy)
}
/** As in AutoCAD, two points can show the size of one cell, which is both distances at once. */
function* askGap(question: Question): Asking<number | Vec> {
  const answer = yield { number: (value) => value !== 0, ...question, click: 'point' }
  if (answer.kind === 'number') return answer.value
  if (answer.kind !== 'point') throw wrongKind(answer)
  return minus(yield* askPoint({ prompt: 'otherCorner', from: answer.at, box: true, shows: question.shows }), answer.at)
}

function* offsetScript(_: Context, settings: Settings): Asking<Ending | null> {
  const last = settings.offset
  const size = yield* askSize(
    { prompt: 'offsetDistance', options: ['through'], ...(last === null ? {} : offering(last)) },
    distance,
  )
  const by = typeof size === 'number' ? size : null
  if (by) settings.offset = by
  const { curve } = yield* askPick({ prompt: 'offsetObject', round: true })
  const at = yield* askPoint({ prompt: by ? 'offsetSide' : 'offsetThrough' })
  return { ...offset(curve, at, by), again: true }
}

/** Shift swaps the two for one click, as in AutoCAD. */
const cutting = (kind: 'trim' | 'extend'): Script =>
  function* ({ finder }) {
    const { curve, at, shift } = yield* askPick({ prompt: `${kind}Object`, round: true })
    if (!finder) return null
    return { ...((kind === 'trim') !== shift ? trim(curve, at, finder) : extend(curve, at, finder)), again: true }
  }

function* breakScript(): Asking<Ending | null> {
  const { curve, at } = yield* askPick({ prompt: 'breakObject' })
  let from = at
  let options: Option[] = ['firstPoint', 'here']
  for (;;) {
    const answer = yield { prompt: 'breakSecond', from, options, click: 'point' }
    if (answer.kind === 'point') return breakUp(curve, from, answer.at)
    if (answer.kind !== 'option') throw wrongKind(answer)
    if (answer.id === 'here') return breakUp(curve, from, null)
    from = yield* askPoint({ prompt: 'breakFirst' })
    options = ['here']
  }
}

const rounding = (kind: 'fillet' | 'chamfer'): Script =>
  function* (_, settings) {
    const rounds = kind === 'fillet'
    const setup: Option = rounds ? 'radius' : 'distance'
    let many = false
    const picks: Picked[] = []
    while (picks.length < 2) {
      const first = picks.length === 0
      const answer = yield {
        prompt: rounds ? (first ? 'roundFirst' : 'roundSecond') : first ? 'cutFirst' : 'cutSecond',
        click: 'pick',
        options: [setup, ...(many || !first ? [] : ['multiple' as const])],
        values: rounds ? [settings.radius] : settings.distances,
        round: first,
      }
      if (answer.kind === 'pick') picks.push(answer.pick)
      else if (answer.kind !== 'option') throw wrongKind(answer)
      else if (answer.id === 'multiple') many = true
      else if (rounds) {
        const { radius } = settings
        settings.radius = Number(yield* askSize({ prompt: 'filletRadius', number: isSize, ...offering(radius) }, distance))
      } else {
        const [last] = settings.distances
        const one = Number(yield* askSize({ prompt: 'chamferFirst', number: isSize, ...offering(last) }, distance))
        // The CLI wants both distances, or none.
        const both = (value: number) => (one === 0 ? value === 0 : value > 0)
        const two = Number(yield* askSize({ prompt: 'chamferSecond', number: both, ...offering(one) }, distance))
        settings.distances = [one, two]
      }
    }
    const [a, b] = picks as [Picked, Picked]
    // With Shift the two lines meet in a sharp corner, whatever the size is.
    const { radius, distances } = b.shift ? FIRST_SETTINGS : settings
    return { ...corner(a, b, rounds ? { radius } : { distances }), again: many }
  }

/** A command that asks nothing more once the objects are chosen. */
const atOnce = (change: (context: Context) => Outcome): Script =>
  (context) => ({ next: () => ({ done: true, value: change(context) }) })

/** Every command that changes objects, or adds one that `draft.ts` does not draw, as the questions it asks. The order is AutoCAD's. */
export const SCRIPTS: Record<ScriptTool, Script> = {
  move,
  copy,
  rotate: around('rotate'),
  scale: around('scale'),
  mirror,
  array,
  erase: atOnce(() => make({ op: 'delete' })),
  drawOrder: function* ({ selection }) {
    const to = yield* askOption({ prompt: 'order', options: ['under', 'front', 'back'] })
    if (to === 'front' || to === 'back') return make({ op: 'draw_order', to })
    const answer = yield { prompt: 'references', click: 'select' }
    if (answer.kind !== 'select') throw wrongKind(answer)
    const below = answer.objects.map(({ handle_hex }) => handle_hex)
    return { edit: { action: { op: 'draw_order', below }, targets: selection } }
  },
  join: atOnce(({ selection }) => join(selection)),
  offset: offsetScript,
  trim: cutting('trim'),
  extend: cutting('extend'),
  break: breakScript,
  fillet: rounding('fillet'),
  chamfer: rounding('chamfer'),
  ellipse,
  hatch,
  leader,
  mtext,
  dimension,
  dimLinear: (context) => straight('linear', context),
  dimAligned: (context) => straight('aligned', context),
  dimRadius: (context) => radial('radius', context),
  dimDiameter: (context) => radial('diameter', context),
  dimAngular: angular,
}
/** These work on the objects that are chosen first. The others ask for one object after another. */
export const NEEDS_SELECTION: ReadonlySet<ScriptTool> = new Set(['move', 'copy', 'rotate', 'scale', 'mirror', 'array', 'erase', 'drawOrder', 'join'])
const CHANGES_ONE: ReadonlySet<ScriptTool> = new Set(['offset', 'trim', 'extend', 'break', 'fillet', 'chamfer'])
/** These add something new, and leave everything else as it is. */
export const isAdding = (tool: ScriptTool) => !NEEDS_SELECTION.has(tool) && !CHANGES_ONE.has(tool)
