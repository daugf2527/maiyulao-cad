import type { DimStyle } from '../../../shared/types.ts'
import { byName } from '../../../shared/tableName.ts'

/** Every drawing has this style, with these values (`DimStyle::standard` in acadrust). */
export const STANDARD: DimStyle = { name: 'Standard', height: 0.18, decimals: 4, comma: false }

/**
 * The style that new dimensions get: the one chosen, else the one the drawing uses (its `$DIMSTYLE`). Both are found in any
 * case, as the CLI finds them (`normalize_name`) and as `textHeightIn` on the server does, so the page and the AI write sizes with the same style.
 */
export function newDimStyle(dimStyles: readonly DimStyle[], chosen: string | null | undefined, inUse: string | undefined): DimStyle {
  return byName(dimStyles, chosen) ?? byName(dimStyles, inUse) ?? dimStyles[0] ?? STANDARD
}
