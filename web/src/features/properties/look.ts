import type { Entity, Own, Settings } from '../../../shared/types.ts'
import type { SetStep } from '../../lib/types.ts'

/** DXF's own words and numbers for a value that comes from somewhere else. */
export const BY_LAYER = { color: 256, lineType: 'ByLayer', weight: -1 }
export const BY_BLOCK = { color: 0, lineType: 'ByBlock', weight: -2 }
export const DEFAULT_WEIGHT = -3

/** What one object looks like. `null` is a value that could not be read. */
export type Look = { layer: string; color: number | string | null; lineType: string | null; weight: number | null }

/** The newest values that were set for each object. */
export function settingsOf(steps: SetStep[]): Map<string, Settings> {
  const all = new Map<string, Settings>()
  for (const { handles, settings } of steps) {
    for (const handle of handles) {
      const before = all.get(handle)
      // Each text of a block changes on its own.
      const attributes = settings.attributes && { ...before?.attributes, ...settings.attributes }
      all.set(handle, { ...before, ...settings, ...(attributes && { attributes }) })
    }
  }
  return all
}

/** `own` is null when the values of the drawing are not known. */
export function lookOf(entity: Entity, own: Record<string, Own> | null, set?: Settings): Look {
  const known = own ? { ...BY_LAYER, ...own[entity.handle_hex] } : { color: null, lineType: null, weight: null }
  return {
    layer: set?.layer ?? entity.layer,
    color: set?.color ?? known.color,
    lineType: set?.linetype ?? known.lineType,
    weight: set?.lineweight ?? known.weight,
  }
}

/** The value that all objects share, or undefined when they differ. */
export function shared<K extends keyof Look>(looks: Look[], key: K): Look[K] | undefined {
  const first = looks[0]?.[key]
  return looks.every((look) => look[key] === first) ? first : undefined
}

const same = (a: string | null, b: string) => a?.toLowerCase() === b.toLowerCase()

/** False when the object already has all of these values. The CLI refuses an edit that changes nothing. */
export const differs = (look: Look, { layer, color, linetype, lineweight }: Settings) =>
  (layer !== undefined && look.layer !== layer) ||
  (color !== undefined && look.color !== color) ||
  (linetype !== undefined && !same(look.lineType, linetype)) ||
  (lineweight !== undefined && look.weight !== lineweight)
