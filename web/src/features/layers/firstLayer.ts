import type { LayerInfo } from '../../../shared/types.ts'
import { byName } from '../../../shared/tableName.ts'

/** Every drawing has this layer, and AutoCAD starts new drawings on it. */
export const FIRST: LayerInfo = { name: '0', color: 7, hidden: false }

/** AutoCAD's colour number of a layer, found in any case as the CLI finds it, so `wall` is drawn in the colour of `Wall`. */
export const colorIn = (layers: readonly LayerInfo[], layer: string): number => byName(layers, layer)?.color ?? FIRST.color
