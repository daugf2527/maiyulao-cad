import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { LayerInfo } from '../../../shared/types'
import { queries } from '../../lib/queries'

/** Every drawing has this layer, and AutoCAD starts new drawings on it. */
const FIRST: LayerInfo = { name: '0', color: 7, hidden: false }
const ONLY_FIRST = [FIRST]

/** The layer that new objects go on. */
export function useCurrentLayer(docId: string) {
  const [name, setName] = useState(FIRST.name)
  const { data: layers = ONLY_FIRST } = useQuery(queries.layerTable(docId))
  /** Something on a hidden layer would vanish as soon as it is drawn. */
  const choices = useMemo(() => layers.filter(({ hidden }) => !hidden), [layers])
  return {
    name,
    setName,
    choices,
    /** AutoCAD's colour number of a layer. */
    colorOf: (layer: string) => layers.find((known) => known.name === layer)?.color ?? FIRST.color,
  }
}
export type CurrentLayer = ReturnType<typeof useCurrentLayer>
