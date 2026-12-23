import { useMemo, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { boxSize } from '../../lib/box'
import { queries } from '../../lib/queries'
import type { Doc, Theme } from '../../lib/types'
import { layerColors, prepareSvg } from '../viewer/canvas/prepareSvg'

type Options = { doc: Doc; before: Doc | null; theme: Theme; showBefore: boolean }

/** Everything known about the open sheet. Panels ask for their own details with the same shared queries. */
export function useSheet({ doc, before, theme, showBefore }: Options) {
  const [layout, setLayout] = useState('auto')
  const inspect = useQuery({ ...queries.inspect(doc.id, layout), placeholderData: keepPreviousData })
  const info = inspect.data?.inspect
  // "auto" lets the CLI pick the best sheet. After that, always ask for it by name.
  const sheet = layout === 'auto' ? info?.active_layout : layout
  const enabled = sheet !== undefined
  const name = sheet ?? ''
  const shownDoc = showBefore && before ? before : doc

  const drawing = useQuery({
    ...queries.drawing(shownDoc.id, name, theme),
    enabled,
    // Keep the old picture while only the theme or the version changes, so the screen does not flash.
    placeholderData: (previous, query) =>
      query?.queryKey[2] === name && [doc.id, before?.id].includes(query.queryKey[1]) ? previous : undefined,
  })
  const layers = useQuery({ ...queries.layers(doc.id, name), enabled })
  const measure = useQuery({ ...queries.measure(doc.id, name), enabled })
  const audit = useQuery({ ...queries.audit(doc.id, name), enabled })
  const diff = useQuery({ ...queries.diff(before?.id ?? '', doc.id, name), enabled: enabled && before !== null })

  const svg = useMemo(() => (drawing.data ? prepareSvg(drawing.data.svg, theme) : null), [drawing.data, theme])
  const colors = useMemo(() => (svg ? layerColors(svg) : new Map<string, string>()), [svg])
  const layerList = useMemo(() => [...(layers.data?.groups ?? [])].sort((a, b) => b.count - a.count), [layers.data])
  const names = useMemo(() => {
    const all = [...(info?.layouts ?? []), ...(info?.other_layouts ?? [])].map((l) => l.name)
    return [...new Set(all)].sort((a, b) => Number(b === 'Model') - Number(a === 'Model'))
  }, [info])

  return {
    info,
    sheet,
    names,
    setLayout,
    shownDoc,
    drawing: drawing.data,
    svg,
    colors,
    layers: layerList,
    units: measure.data?.units,
    blocks: measure.data?.by_block ?? [],
    issues: audit.data?.dim_anomalies ?? [],
    diff: diff.data,
    /** A small distance that suits the size of this drawing, in world units. */
    small: drawing.data ? boxSize(drawing.data.bbox) * 0.03 : 1,
    error: inspect.error ?? drawing.error,
    retry: () => void (inspect.isError ? inspect.refetch() : drawing.refetch()),
  }
}
