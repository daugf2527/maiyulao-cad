import type { Inspect } from '../../lib/types.ts'

type Counted = Pick<Inspect['inspect'], 'visible_entities' | 'expansion_deferred'>

/**
 * The number of objects to show for a sheet, or undefined while it is not known yet. A deferred
 * opening only counts top-level objects (an array of 400 cells counts as 1), so its number is
 * not the sheet's; the detail answer brings the placed count.
 */
export const placedObjects = (data: Counted): number | undefined =>
  data.expansion_deferred === true ? undefined : data.visible_entities
