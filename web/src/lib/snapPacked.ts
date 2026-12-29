import Flatbush from 'flatbush'
import type { Box, Edge, SnapGeometry } from '../../shared/types.ts'
import { boxAround } from '../../shared/box.ts'
import { boxOf } from './edges.ts'
import {
  badSnap, checkFinite4, checkFinite5, checkIndex, decodeSnapStrings,
  mergeEdgeChain, parseSnapHeader, type SnapHeader,
} from './snapBinary.ts'

export const PACKED_EDGE_INDEX = Symbol('packedEdgeIndex')

export type PackedSnapData = {
  raw: ArrayBuffer
  header: SnapHeader
  layers: string[]
  objects: SnapGeometry['objects']
  edgeTreeData: ArrayBufferLike | null
  endTreeData: ArrayBufferLike | null
  ownerOffsets: Uint32Array
  ownerEdges: Uint32Array
  ownerSegCounts: Uint32Array
}

/** Build zero-copy `Flatbush` packed Hilbert R-trees and owner CSR directly over `SnapBinaryV1`. */
export function packSnapBinary(raw: ArrayBuffer): PackedSnapData {
  const header = parseSnapHeader(raw)
  const { layers, objects } = decodeSnapStrings(raw, header)
  const segCoords = new Float64Array(raw, header.segCoordsOffset, header.segCount * 4)
  const segMeta = new Uint32Array(raw, header.segMetaOffset, header.segCount * 2)
  const arcCoords = new Float64Array(raw, header.arcCoordsOffset, header.arcCount * 5)
  const arcMeta = new Uint32Array(raw, header.arcMetaOffset, header.arcCount * 2)
  const endCoords = new Float64Array(raw, header.endCoordsOffset, header.endCount * 2)
  const endMeta = new Uint32Array(raw, header.endMetaOffset, header.endCount * 2)

  const totalEdges = header.segCount + header.arcCount
  const ownerCounts = new Uint32Array(header.objectCount)
  const ownerSegCounts = new Uint32Array(header.objectCount)
  const edgeTree = totalEdges > 0 ? new Flatbush(totalEdges, 16, Float64Array) : null

  for (let i = 0; i < header.segCount; i += 1) {
    const c = i * 4
    const m = i * 2
    const [ax, ay, bx, by] = [segCoords[c]!, segCoords[c + 1]!, segCoords[c + 2]!, segCoords[c + 3]!]
    const [layer, owner] = [segMeta[m]!, segMeta[m + 1]!]
    checkFinite4(ax, ay, bx, by); checkIndex(layer, owner, header)
    ownerCounts[owner] = ownerCounts[owner]! + 1
    ownerSegCounts[owner] = ownerSegCounts[owner]! + 1
    edgeTree!.add(Math.min(ax, bx), Math.min(ay, by), Math.max(ax, bx), Math.max(ay, by))
  }
  for (let i = 0; i < header.arcCount; i += 1) {
    const c = i * 5
    const m = i * 2
    const [cx, cy, r, start, sweep] = [arcCoords[c]!, arcCoords[c + 1]!, arcCoords[c + 2]!, arcCoords[c + 3]!, arcCoords[c + 4]!]
    const [layer, owner] = [arcMeta[m]!, arcMeta[m + 1]!]
    checkFinite5(cx, cy, r, start, sweep); checkIndex(layer, owner, header)
    ownerCounts[owner] = ownerCounts[owner]! + 1
    const bb = boxOf({ center: [cx, cy], radius: r, start, sweep })
    edgeTree!.add(bb[0], bb[1], bb[2], bb[3])
  }
  edgeTree?.finish()

  const endTree = header.endCount > 0 ? new Flatbush(header.endCount, 16, Float64Array) : null
  for (let i = 0; i < header.endCount; i += 1) {
    const c = i * 2
    const m = i * 2
    const [x, y] = [endCoords[c]!, endCoords[c + 1]!]
    const [layer, owner] = [endMeta[m]!, endMeta[m + 1]!]
    if (!Number.isFinite(x) || !Number.isFinite(y)) throw badSnap('non-finite coordinate')
    checkIndex(layer, owner, header)
    endTree!.add(x, y, x, y)
  }
  endTree?.finish()

  const ownerOffsets = new Uint32Array(header.objectCount + 1)
  for (let o = 0; o < header.objectCount; o += 1) ownerOffsets[o + 1] = ownerOffsets[o]! + ownerCounts[o]!
  const cursor = new Uint32Array(ownerOffsets)
  const ownerEdges = new Uint32Array(totalEdges)
  for (let i = 0; i < header.segCount; i += 1) {
    const owner = segMeta[i * 2 + 1]!
    ownerEdges[cursor[owner]!] = i
    cursor[owner] = cursor[owner]! + 1
  }
  for (let i = 0; i < header.arcCount; i += 1) {
    const owner = arcMeta[i * 2 + 1]!
    ownerEdges[cursor[owner]!] = header.segCount + i
    cursor[owner] = cursor[owner]! + 1
  }
  return {
    raw, header, layers, objects,
    edgeTreeData: edgeTree ? edgeTree.data : null,
    endTreeData: endTree ? endTree.data : null,
    ownerOffsets, ownerEdges, ownerSegCounts,
  }
}

export type PackedIndexedEdge = SnapGeometry['edges'][number] & { box: Box }
export type PackedIndexedEnd = SnapGeometry['ends'][number] & { box: Box }
export type PackedEdgeIndex = Pick<SnapGeometry, 'layers' | 'objects'> & {
  edgesIn: (area: Box) => PackedIndexedEdge[]
  endsIn: (area: Box) => PackedIndexedEnd[]
  edgesOf: (owner: number) => Edge[]
}

/** Create a zero-copy `EdgeIndex` backed by `Flatbush.from(...)` without allocating full edge arrays. */
export function createPackedEdgeIndex(p: PackedSnapData): PackedEdgeIndex {
  const { raw, header, layers, objects, ownerOffsets, ownerEdges, ownerSegCounts } = p
  const segCoords = new Float64Array(raw, header.segCoordsOffset, header.segCount * 4)
  const segMeta = new Uint32Array(raw, header.segMetaOffset, header.segCount * 2)
  const arcCoords = new Float64Array(raw, header.arcCoordsOffset, header.arcCount * 5)
  const arcMeta = new Uint32Array(raw, header.arcMetaOffset, header.arcCount * 2)
  const endCoords = new Float64Array(raw, header.endCoordsOffset, header.endCount * 2)
  const endMeta = new Uint32Array(raw, header.endMetaOffset, header.endCount * 2)
  const edgeTree = p.edgeTreeData ? Flatbush.from(p.edgeTreeData) : null
  const endTree = p.endTreeData ? Flatbush.from(p.endTreeData) : null
  const totalEdges = header.segCount + header.arcCount
  // Cache each materialized edge by packed index so `regionFinder` sees stable `===` identity.
  const edgeCache = new Array<PackedIndexedEdge | undefined>(totalEdges)

  const materialize = (idx: number): PackedIndexedEdge => {
    if (idx < 0 || idx >= totalEdges) throw badSnap('edge index out of bounds')
    const cached = edgeCache[idx]
    if (cached) return cached
    let out: PackedIndexedEdge
    if (idx < header.segCount) {
      const c = idx * 4
      const m = idx * 2
      const [ax, ay, bx, by] = [segCoords[c]!, segCoords[c + 1]!, segCoords[c + 2]!, segCoords[c + 3]!]
      out = {
        a: [ax, ay], b: [bx, by], layer: segMeta[m]!, owner: segMeta[m + 1]!,
        box: [Math.min(ax, bx), Math.min(ay, by), Math.max(ax, bx), Math.max(ay, by)],
      }
    } else {
      const ai = idx - header.segCount
      const c = ai * 5
      const m = ai * 2
      const edge = {
        center: [arcCoords[c]!, arcCoords[c + 1]!] as [number, number],
        radius: arcCoords[c + 2]!, start: arcCoords[c + 3]!, sweep: arcCoords[c + 4]!,
        layer: arcMeta[m]!, owner: arcMeta[m + 1]!,
      }
      out = { ...edge, box: boxOf(edge) }
    }
    edgeCache[idx] = out
    return out
  }

  return {
    layers,
    objects,
    edgesIn: (area) => {
      if (!edgeTree) return []
      const hits = edgeTree.search(area[0], area[1], area[2], area[3])
      const out: PackedIndexedEdge[] = new Array(hits.length)
      for (let i = 0; i < hits.length; i += 1) out[i] = materialize(hits[i]!)
      return out
    },
    endsIn: (area) => {
      if (!endTree) return []
      const hits = endTree.search(area[0], area[1], area[2], area[3])
      const out: PackedIndexedEnd[] = new Array(hits.length)
      for (let i = 0; i < hits.length; i += 1) {
        const ei = hits[i]!
        const [x, y] = [endCoords[ei * 2]!, endCoords[ei * 2 + 1]!]
        out[i] = { at: [x, y], layer: endMeta[ei * 2]!, owner: endMeta[ei * 2 + 1]!, box: boxAround({ x, y }, 0) }
      }
      return out
    },
    edgesOf: (owner) => {
      const start = ownerOffsets[owner] ?? 0
      const end = ownerOffsets[owner + 1] ?? start
      const list: SnapGeometry['edges'] = new Array(end - start)
      for (let i = start; i < end; i += 1) list[i - start] = materialize(ownerEdges[i]!)
      const sc = ownerSegCounts[owner] ?? 0
      return sc > 0 && sc < list.length ? mergeEdgeChain(list, sc) : list
    },
  }
}

/** Expose packed zero-copy buffers as `SnapGeometry` with lazy `edges`/`ends` getters. */
export function packedToSnapGeometry(p: PackedSnapData): SnapGeometry {
  const index = createPackedEdgeIndex(p)
  let allEdges: SnapGeometry['edges'] | null = null
  let allEnds: SnapGeometry['ends'] | null = null
  const geom = { layers: p.layers, objects: p.objects } as SnapGeometry & { [PACKED_EDGE_INDEX]?: PackedEdgeIndex }
  geom[PACKED_EDGE_INDEX] = index
  Object.defineProperty(geom, 'edges', {
    enumerable: true,
    get: () => (allEdges ??= index.edgesIn([-Infinity, -Infinity, Infinity, Infinity])),
  })
  Object.defineProperty(geom, 'ends', {
    enumerable: true,
    get: () => (allEnds ??= index.endsIn([-Infinity, -Infinity, Infinity, Infinity])),
  })
  return geom
}
