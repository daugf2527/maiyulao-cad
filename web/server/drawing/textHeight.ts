import { byName } from '../../shared/tableName.ts'
import { usualHeight } from '../../shared/textHeight.ts'
import type { Properties } from '../../shared/types.ts'
import type { Json } from '../cli/run.ts'

/** From what `inspect` says about a sheet. The same as on the page, so what the person and the AI draw fits together. */
export function textHeightIn(inspect: Json, isNew: boolean, properties?: Pick<Properties, 'dimStyles' | 'dimStyle'> | void): number {
  const { texts = [], bbox } = inspect as { texts?: { height: number }[]; bbox?: { width: number; height: number } | null }
  const style = properties ? byName(properties.dimStyles, properties.dimStyle) : undefined
  return usualHeight(texts, bbox ? Math.hypot(bbox.width, bbox.height) : 0, style?.height, isNew)
}
