import { useMemo, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { boxSize } from '../../../shared/box.ts'
import { queries } from '../../lib/queries.ts'
import type { Doc, Theme } from '../../lib/types.ts'
import { prepareSvg } from '../viewer/canvas/prepareSvg.ts'
import { validateSvgEnvelope } from '../viewer/canvas/svgDisplayList.ts'
import { canOffscreenPaint, HEAVY } from '../viewer/canvas/usePaint.ts'

type Options = {
  doc: Doc
  before: Doc | null
  theme: Theme
  showBefore: boolean
  needAudit?: boolean
  needSnap?: boolean
  needSnapKey?: string | null
}

const DEFAULT_MEGA_SHEET_ENTITIES = 250_000

/** Everything known about the open sheet. Panels ask for their own details with the same shared queries. */
export function useSheet({ doc, before, theme, showBefore, needAudit = false, needSnap = true, needSnapKey }: Options) {
  const [layout, setLayout] = useState('auto')
  const [detailsId, setDetailsId] = useState(doc.id)
  const [disableBinFor, setDisableBinFor] = useState<string | null>(null)
  const [workerError, setWorkerError] = useState<{ key: string; error: Error } | null>(null)

  const inspect = useQuery({ ...queries.inspect(detailsId, layout), placeholderData: keepPreviousData })
  const info = inspect.data?.inspect
  // "auto" lets the CLI pick the best sheet. After that, always ask for it by name.
  const sheet = layout === 'auto' ? info?.active_layout : layout
  const enabled = sheet !== undefined
  const megaSheet = info?.expansion_deferred === true
    || (info?.visible_entities ?? 0) > (info?.mega_sheet_entities ?? DEFAULT_MEGA_SHEET_ENTITIES)
  const name = sheet ?? ''
  const shownDoc = showBefore && before ? before : doc
  const renderKey = `${shownDoc.id}\0${name}\0${theme}`
  const allowBinary = disableBinFor !== renderKey

  const drawing = useQuery({ ...queries.drawing(shownDoc.id, name, theme, allowBinary), enabled })
  const hasPicture = drawing.data !== undefined
  // After an edit the picture comes first. The counts and checks wait for it, so they do not slow it down.
  if (detailsId !== doc.id && !drawing.isPlaceholderData) setDetailsId(doc.id)

  const layers = useQuery({ ...queries.layers(detailsId, name), enabled })
  const measure = useQuery({ ...queries.measure(detailsId, name, megaSheet), enabled: enabled && hasPicture })
  const audit = useQuery({ ...queries.audit(detailsId, name), enabled: enabled && needAudit })
  const diff = useQuery({ ...queries.diff(before?.id ?? '', detailsId, name), enabled: enabled && before !== null })
  // The first click and snaps share one scene on standard drawings; mega sheets defer `snap.bin` until a drawing tool opens.
  const snapId = showBefore && before ? before.id : detailsId
  const snapWanted = needSnapKey !== undefined ? needSnapKey === `${snapId}\0${name}` : needSnap
  const snap = useQuery({ ...queries.snap(snapId, name), enabled: enabled && (!megaSheet || snapWanted) })

  const picture = useMemo(() => {
    try {
      if (!drawing.data) return { svg: null, rawSvg: null, drawBin: null, error: null }
      if (drawing.data.binary) {
        if (!allowBinary || !canOffscreenPaint()) return { svg: null, rawSvg: null, drawBin: null, error: null }
        return { svg: null, rawSvg: null, drawBin: drawing.data.binary, error: null }
      }
      if (drawing.data.elements >= HEAVY && canOffscreenPaint()) {
        validateSvgEnvelope(drawing.data.svg)
        return { svg: null, rawSvg: drawing.data.svg, drawBin: null, error: null }
      }
      return { svg: prepareSvg(drawing.data.svg, theme), rawSvg: null, drawBin: null, error: null }
    } catch (error) {
      return { svg: null, rawSvg: null, drawBin: null, error }
    }
  }, [drawing.data, theme, allowBinary])
  const layerList = useMemo(() => [...(layers.data?.groups ?? [])].sort((a, b) => b.count - a.count), [layers.data])
  const names = useMemo(() => {
    const all = [...(info?.layouts ?? []), ...(info?.other_layouts ?? [])].map((l) => l.name)
    return [...new Set(all)].sort((a, b) => Number(b === 'Model') - Number(a === 'Model'))
  }, [info])
  const activeWorkerError = workerError?.key === renderKey ? workerError.error : null
  const onRenderError = (error: Error) => {
    if (picture.drawBin !== null) {
      setDisableBinFor(renderKey)
      return
    }
    setWorkerError({ key: renderKey, error })
  }

  return {
    info,
    sheet,
    megaSheet,
    names,
    setLayout,
    shownDoc,
    /** The version that the panels describe. It is one step behind until the new picture is there. */
    detailsId,
    settling: detailsId !== doc.id,
    drawing: drawing.data,
    svg: picture.svg,
    rawSvg: picture.rawSvg,
    drawBin: picture.drawBin,
    /** In one of the three ways to draw it. */
    hasPicture: Boolean(picture.svg || picture.rawSvg || picture.drawBin),
    layers: layerList,
    units: measure.data?.units,
    blocks: measure.data?.by_block ?? [],
    issues: audit.data?.dim_anomalies ?? [],
    diff: diff.data,
    snap,
    snapId,
    /** A small distance that suits the size of this drawing, in world units. */
    small: drawing.data ? boxSize(drawing.data.bbox) * 0.03 : 1,
    workerFailed: activeWorkerError !== null,
    onRenderError,
    error: inspect.error ?? drawing.error ?? picture.error ?? activeWorkerError,
    retry: () => {
      setDisableBinFor(null)
      setWorkerError(null)
      if (inspect.isError) return void inspect.refetch()
      void drawing.refetch()
      if (snap.isError) void snap.refetch()
    },
  }
}
