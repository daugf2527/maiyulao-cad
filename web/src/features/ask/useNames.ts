import { useMemo } from 'react'
import { useQuery } from '@tanstack/react-query'
import { queries } from '../../lib/queries'
import type { Mention } from './mentions'

type Name = Mention & { count?: number }

/** The layers and blocks of the sheet, for the list behind `@`. It asks for them only while that list is open. */
export function useNames(docId: string, layout: string, enabled: boolean): { names: Name[]; loading: boolean } {
  const layers = useQuery({ ...queries.layers(docId, layout), enabled })
  const measure = useQuery({ ...queries.measure(docId, layout), enabled })
  const names = useMemo(() => [
    ...(layers.data?.groups ?? []).map(({ layer, count }): Name => ({ kind: 'layer', name: layer, count })),
    ...(measure.data?.by_block ?? []).map(({ block, count }): Name => ({ kind: 'block', name: block, count })),
  ], [layers.data, measure.data])
  return { names, loading: layers.isFetching || measure.isFetching }
}
