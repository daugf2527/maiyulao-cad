import { useMemo, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { boxSize } from '../../../shared/box.ts'
import { queries } from '../../lib/queries.ts'
import type { Doc, Theme } from '../../lib/types.ts'
import { prepareSvg } from '../viewer/canvas/prepareSvg.ts'

type Options = { doc: Doc; before: Doc | null; theme: Theme; showBefore: boolean }

/** Everything known about the open sheet. Panels ask for their own details with the same shared queries. */
export function useSheet({ doc, before, theme, showBefore }: Options) {
  const [layout, setLayout] = useState('auto')
  const [detailsId, setDetailsId] = useState(doc.id)

  const inspect = useQuery({ ...queries.inspect(detailsId, layout), placeholderData: keepPreviousData })
  const info = inspect.data?.inspect
  // "auto" lets the CLI pick the best sheet. After that, always ask for it by name.
  const sheet = layout === 'auto' ? info?.active_layout : layout
  const enabled = sheet !== undefined
  const name = sheet ?? ''
  const shownDoc = showBefore && before ? before : doc

  const drawing = useQuery({ ...queries.drawing(shownDoc.id, name, theme), enabled })
  // After an edit the picture comes first. The counts and checks wait for it, so they do not slow it down.
  if (detailsId !== doc.id && !drawing.isPlaceholderData) setDetailsId(doc.id)

  const layers = useQuery({ ...queries.layers(detailsId, name), enabled })
  const measure = useQuery({ ...queries.measure(detailsId, name), enabled })
  const audit = useQuery({ ...queries.audit(detailsId, name), enabled })
  const diff = useQuery({ ...queries.diff(before?.id ?? '', detailsId, name), enabled: enabled && before !== null })
  // The first click and snaps share one scene. Read it alongside the picture as soon as the sheet is known.
  const snapId = showBefore && before ? before.id : detailsId
  const snap = useQuery({ ...queries.snap(snapId, name), enabled })

  const picture = useMemo(() => {
    try {
      return { svg: drawing.data ? prepareSvg(drawing.data.svg, theme) : null, error: null }
    } catch (error) {
      return { svg: null, error }
    }
  }, [drawing.data, theme])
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
    /** The version that the panels describe. It is one step behind until the new picture is there. */
    detailsId,
    settling: detailsId !== doc.id,
    drawing: drawing.data,
    svg: picture.svg,
    layers: layerList,
    units: measure.data?.units,
    blocks: measure.data?.by_block ?? [],
    issues: audit.data?.dim_anomalies ?? [],
    diff: diff.data,
    snap,
    snapId,
    /** A small distance that suits the size of this drawing, in world units. */
    small: drawing.data ? boxSize(drawing.data.bbox) * 0.03 : 1,
    error: inspect.error ?? drawing.error ?? picture.error,
    retry: () => {
      if (inspect.isError) return void inspect.refetch()
      void drawing.refetch()
      if (snap.isError) void snap.refetch()
    },
  }
}
