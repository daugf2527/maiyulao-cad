import { useState } from 'react'
import { named as namedIn } from '../../../shared/names'
import type { DimStyle, OwnLook, Settings } from '../../../shared/types'
import { BY_LAYER, type Look } from './look'

/** Every drawing has this style, with these values (`DimStyle::standard` in acadrust). */
const STANDARD: DimStyle = { name: 'Standard', height: 0.18, decimals: 4, comma: false }

type Options = { layer: string; dimStyles: DimStyle[]; /** The one that the drawing uses. */ dimStyle: string | undefined }

/** How the next new objects look. They follow their layer until something else is chosen. */
export function useNewLook({ layer, dimStyles, dimStyle }: Options) {
  const [own, setOwn] = useState<OwnLook>({})
  const [style, setStyle] = useState<string | null>(null)
  // The drawing may write the name of the style it uses in another case than its table.
  const named = (name: string | null | undefined) => namedIn(dimStyles, name)
  const look: Look = { layer, color: own.color ?? BY_LAYER.color, lineType: own.linetype ?? BY_LAYER.lineType, weight: own.lineweight ?? BY_LAYER.weight }
  return {
    look,
    /** Only what does not follow the layer. */
    own,
    dimStyle: named(style) ?? named(dimStyle) ?? dimStyles[0] ?? STANDARD,
    setDimStyle: setStyle,
    set: ({ color = look.color as number, linetype = look.lineType!, lineweight = look.weight! }: Settings) =>
      setOwn({
        ...(color !== BY_LAYER.color && { color }),
        ...(linetype.toLowerCase() !== BY_LAYER.lineType.toLowerCase() && { linetype }),
        ...(lineweight !== BY_LAYER.weight && { lineweight }),
      }),
  }
}
export type NewLook = ReturnType<typeof useNewLook>
