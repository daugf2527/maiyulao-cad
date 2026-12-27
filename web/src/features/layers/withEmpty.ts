import type { LayerInfo } from '../../../shared/types.ts'
import type { LayerGroup } from '../../lib/types.ts'

/** The layers with something on this sheet first, and then the empty ones. A new drawing has only those. */
export function withEmpty(used: LayerGroup[], all: LayerInfo[]): LayerGroup[] {
  const known = new Set(used.map(({ layer }) => layer))
  return [...used, ...all.flatMap(({ name }) => (known.has(name) ? [] : [{ layer: name, count: 0 }]))]
}
