import { inInches } from '../../../shared/blankSheet.ts'

/** Between the lines of ANSI37 at a scale of 1, in drawing units (`raw_pat_def` in hatch_patterns.rs). The inch library has them in inches. */
const [SPACE_MM, SPACE_IN] = [3.175, 0.125]
/** Metres: 300 mm, and 12 inches. */
const [TILE, TILE_IN] = [0.3, 0.3048]

/** The scale of ANSI37 for usual floor tiles. The unit of a drawing says nothing about its patterns, so the AI cannot know it. */
export function tileScale(units: { name: string; to_meters: number | null } | undefined, inchPatterns: boolean | undefined): number | undefined {
  if (!units?.to_meters) return undefined
  const isInches = inInches(units)
  return Number(((isInches ? TILE_IN : TILE) / units.to_meters / ((inchPatterns ?? isInches) ? SPACE_IN : SPACE_MM)).toPrecision(4))
}
