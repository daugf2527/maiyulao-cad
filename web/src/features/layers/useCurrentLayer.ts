import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { queries } from '../../lib/queries'
import { colorIn, FIRST } from './firstLayer'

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
    colorOf: (layer: string) => colorIn(layers, layer),
  }
}
export type CurrentLayer = ReturnType<typeof useCurrentLayer>
