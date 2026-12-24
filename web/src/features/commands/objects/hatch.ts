import { HATCH_PATTERNS, MAX_FILL_HOLES, MAX_FILL_POINTS, type HatchPattern, type Shape } from '../../../../shared/types.ts'
import { sideOf, type Region } from '../../../lib/region.ts'
import { pointsOf } from '../../../lib/shapes.ts'
import { askNumber, askOption, isAny, isPositive, offering, optionOf, wrongKind, type Asking } from '../changes/ask.ts'
import { problem } from '../changes/ending.ts'
import type { Context, Ending, Settings } from '../changes/script.ts'

/** How far apart the lines of ANSI31 are, in millimetres (`ANSI31_RAW` in hatch_patterns.rs). */
const SPACING = 3.175
/** A new pattern gets about this many lines across the first area. */
const LINES = 40

/** A round scale that suits the area. */
export const usualScale = (region: Region, patternUnit: number) => Number(((sideOf(region) * patternUnit) / LINES / SPACING).toPrecision(1))

function fillOf({ outer, holes }: Region, { pattern, scale, angle }: Settings['hatch'], patternUnit: number): Shape {
  const inside = holes.map((hole) => pointsOf(hole.edges))
  return {
    type: 'hatch', ...pointsOf(outer.edges), holes: inside.map(({ points }) => points), hole_bulges: inside.map(({ bulges }) => bulges), pattern,
    ...(pattern === 'SOLID' ? {} : { pattern_scale: scale ?? usualScale({ outer, holes }, patternUnit), pattern_angle: angle }),
  }
}
const isTooDetailed = ({ outer, holes }: Region) =>
  holes.length > MAX_FILL_HOLES || holes.reduce((sum, { edges }) => sum + pointsOf(edges).points.length, pointsOf(outer.edges).points.length) > MAX_FILL_POINTS
const isPattern = (id: string): id is HatchPattern => HATCH_PATTERNS.some((pattern) => pattern === id)

/** Fills one closed area after another. */
export function* hatch({ finder, patternUnit }: Context, settings: Settings): Asking<Ending | null> {
  for (;;) {
    const use = settings.hatch
    const solid = use.pattern === 'SOLID'
    const answer = yield {
      prompt: 'hatchInside', click: 'point', inside: true, round: true, options: ['pattern', ...(solid ? [] : ['scale', 'angle'] as const)],
      values: [use.pattern, ...(solid || use.scale === null ? [] : [use.scale])],
    }
    if (answer.kind === 'point') {
      const region = finder ? finder.regionAt(answer.at) : 'waiting'
      if (region === 'waiting') return problem('EDIT_WAIT')
      if (region === 'busy') return problem('EDIT_AREA_BUSY')
      if (!region) return problem('EDIT_NO_AREA')
      if (isTooDetailed(region)) return problem('EDIT_AREA_BUSY')
      // The next area gets the same lines as this one.
      if (!solid) settings.hatch = { ...use, scale: use.scale ?? usualScale(region, patternUnit) }
      return { draw: [fillOf(region, settings.hatch, patternUnit)], again: true }
    }
    if (answer.kind !== 'option') throw wrongKind(answer)
    if (answer.id === 'pattern') {
      const pattern = yield* askOption({ prompt: 'hatchPattern', options: [...HATCH_PATTERNS], offer: optionOf(use.pattern) })
      if (isPattern(pattern)) settings.hatch = { ...use, pattern }
    } else if (answer.id === 'scale') {
      settings.hatch = { ...use, scale: yield* askNumber({ prompt: 'hatchScale', number: isPositive, ...offering(use.scale ?? 1) }) }
    } else settings.hatch = { ...use, angle: yield* askNumber({ prompt: 'hatchAngle', number: isAny, ...offering(use.angle) }) }
  }
}
