import type { Box } from './types.ts'

/** What a new drawing can be in. One in inches is for feet and inches. */
export const NEW_UNITS = ['mm', 'in'] as const
export type NewUnits = (typeof NEW_UNITS)[number]

/** How the CLI names the unit of a drawing. It writes the name with a capital. */
type Units = { name: string; to_meters: number | null }
export const inInches = (units?: Units) => ['inches', 'feet'].includes(units?.name.toLowerCase() ?? '')

const METRES = [20, 12] as const
const FEET = [60, 40] as const
const METRES_IN_FOOT = 0.3048

const size = (value: number) => Number(value.toPrecision(9))

/** The part of an empty sheet to show, about one floor of a house. Without a known unit it is as big as one in millimeters. */
export function blankBox(units?: Units): Box {
  const unit = units?.to_meters || 0.001
  const [width, height] = inInches(units) ? FEET.map((feet) => (feet * METRES_IN_FOOT) / unit) : METRES.map((metres) => metres / unit)
  return [0, 0, size(width!), size(height!)]
}
