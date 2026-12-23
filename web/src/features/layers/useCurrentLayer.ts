import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import type { LayerInfo } from '../../../shared/types'
import { queries } from '../../lib/queries'

/** Every drawing has this layer, and AutoCAD starts new drawings on it. */
const FIRST: LayerInfo = { name: '0', color: 7, hidden: false }

/** The layer that new objects go on. */
export function useCurrentLayer(docId: string) {
  const [name, setName] = useState(FIRST.name)
  const { data: layers = [FIRST] } = useQuery(queries.layerTable(docId))
  return {
    name,
    setName,
    /** Something on a hidden layer would vanish as soon as it is drawn. */
    choices: layers.filter(({ hidden }) => !hidden),
    /** AutoCAD's colour number of a layer. */
    colorOf: (layer: string) => layers.find((known) => known.name === layer)?.color ?? FIRST.color,
  }
}
export type CurrentLayer = ReturnType<typeof useCurrentLayer>
