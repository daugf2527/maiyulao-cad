import type { Box, Edge, SnapGeometry } from '../../shared/types.ts'
import { boxAround } from '../../shared/box.ts'
import { indexBoxes } from './boxIndex.ts'
import { boxOf, toPoint } from './edges.ts'
import { PACKED_EDGE_INDEX, type PackedEdgeIndex } from './snapPacked.ts'

export type IndexedEdge = SnapGeometry['edges'][number] & { box: Box }
type End = SnapGeometry['ends'][number] & { box: Box }
/** A sheet's lines, ready to be looked up by place or by object. */
export type EdgeIndex = Pick<SnapGeometry, 'layers' | 'objects'> & {
  edgesIn: (area: Box) => IndexedEdge[]
  endsIn: (area: Box) => End[]
  edgesOf: (owner: number) => Edge[]
}

/** What to leave out: layers that are hidden, and objects that have changed since the sheet was read. */
export type LeftOut = { hidden: ReadonlySet<string>; gone: ReadonlySet<string> }

export const isShown = ({ layers, objects }: EdgeIndex, { hidden, gone }: LeftOut, { layer, owner }: { layer: number; owner: number }) =>
  !hidden.has(layers[layer]!) && !gone.has(objects[owner]!.handle_hex)

export function indexEdges({ layers, objects, edges, ends }: SnapGeometry): EdgeIndex {
  /** Where the edges of each object begin. */
  const first = new Map<number, number>()
  edges.forEach(({ owner }, i) => {
    if (!first.has(owner)) first.set(owner, i)
  })
  return {
    layers,
    objects,
    edgesIn: indexBoxes(edges.map((edge): IndexedEdge => ({ ...edge, box: boxOf(edge) }))),
    endsIn: indexBoxes(ends.map((end): End => ({ ...end, box: boxAround(toPoint(end.at), 0) }))),
    edgesOf: (owner) => {
      const start = first.get(owner) ?? edges.length
      let end = start
      while (edges[end]?.owner === owner) end += 1
      return edges.slice(start, end)
    },
  }
}

const indexes = new WeakMap<SnapGeometry, EdgeIndex>()
/** Prepares a sheet the first time it is needed, and remembers it for the next command. */
export function edgeIndexOf(geometry: SnapGeometry): EdgeIndex {
  const packed = (geometry as SnapGeometry & { [PACKED_EDGE_INDEX]?: PackedEdgeIndex })[PACKED_EDGE_INDEX]
  if (packed) return packed
  const index = indexes.get(geometry) ?? indexEdges(geometry)
  indexes.set(geometry, index)
  return index
}
