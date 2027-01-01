import { boxOfAll, overlaps } from '../../shared/box.ts'
import type { Box, Entity, Part, SnapGeometry } from '../../shared/types.ts'
import { runCli, type Json } from '../cli/run.ts'
import { keepFingerprint } from '../documents/fingerprint.ts'
import { share } from '../documents/jobs.ts'
import type { StoredDoc } from '../documents/store.ts'
import { snapGeometry } from './snapGeometry.ts'

/** What `query --include-points` prints for each visible piece. Pieces inside a block have a path to it. */
export type CliEntity = Part & Pick<Entity, 'handle_hex' | 'text' | 'length' | 'area'> & { insert_handle_path?: string[] }
/** What `query --type INSERT` prints. Blocks inside other blocks have a longer path. */
export type CliInsert = {
  handle_hex: string
  layer: string
  raw_block_name: string
  insert_handle_path: string[]
  bbox: Box | null
}

/** Everything on one sheet, kept in memory so a click is answered at once. */
export type Scene = {
  units: unknown
  objects: Map<string, Entity>
  /** For the pieces inside a block, the objects that they are a part of. One block can be in many places. */
  owners: Map<string, string[]>
  snap: SnapGeometry
}

/** Joins the CLI's loose pieces into whole objects, so a click on part of a block selects the block. */
export function groupObjects(entities: CliEntity[], inserts: CliInsert[]): Map<string, Entity> {
  const blocks = new Map(inserts.filter((i) => i.insert_handle_path.length === 1).map((i) => [i.handle_hex, i]))
  const objects = new Map<string, Entity>()
  for (const { insert_handle_path: path, handle_hex, text, length, area, ...piece } of entities) {
    const part: Part = { etype: piece.etype, layer: piece.layer, bbox: piece.bbox, points: piece.points, closed: piece.closed }
    const top = path?.[0]
    const key = top ?? handle_hex
    const known = objects.get(key)
    if (known) {
      known.parts.push(part)
      known.bbox = boxOfAll([known.bbox, part.bbox])
      if (!top) {
        known.length += length
        known.area += area
      }
    } else if (top) {
      const block = blocks.get(top)
      objects.set(top, {
        handle_hex: top, etype: 'INSERT', layer: block?.layer ?? part.layer, bbox: part.bbox, text: null, length: 0, area: 0,
        block: block?.raw_block_name, parts: [part],
      })
    } else {
      objects.set(handle_hex, { handle_hex, etype: part.etype, layer: part.layer, bbox: part.bbox, text, length, area, parts: [part] })
    }
  }
  return objects
}

export function ownersOf(entities: CliEntity[]): Map<string, string[]> {
  const owners = new Map<string, Set<string>>()
  for (const { insert_handle_path: path = [], handle_hex } of entities) {
    const [top, ...blocks] = path
    if (top) for (const piece of [...blocks, handle_hex]) owners.set(piece, (owners.get(piece) ?? new Set()).add(top))
  }
  return new Map([...owners].map(([piece, tops]) => [piece, [...tops]]))
}

async function readScene(doc: StoredDoc, sheetArgs: string[], signal: AbortSignal): Promise<Scene> {
  const query = (...args: string[]): Promise<Json> => runCli(['query', doc.file, ...sheetArgs, '--limit=0', ...args], { signal })
  const [all, blocks] = await Promise.all([query('--include-points'), query('--type=INSERT')])
  keepFingerprint(doc, all)
  const entities = all.entities as CliEntity[]
  return {
    units: all.units,
    objects: groupObjects(entities, (blocks.instances ?? []) as CliInsert[]),
    owners: ownersOf(entities),
    snap: snapGeometry(entities),
  }
}

export const sceneOf = (doc: StoredDoc, sheetArgs: string[], asker: AbortSignal) =>
  share(doc.jobs, `scene ${sheetArgs.join(' ')}`, asker, (signal) => readScene(doc, sheetArgs, signal))

/** The objects with a piece in the box. The page then checks the exact lines. */
export function objectsIn(scene: Scene, box: Box, limit: number) {
  const entities: Entity[] = []
  for (const object of scene.objects.values()) {
    if (!overlaps(box, object.bbox) || !object.parts.some((part) => overlaps(box, part.bbox))) continue
    if (entities.length === limit) return { units: scene.units, entities, truncated: true }
    entities.push(object)
  }
  return { units: scene.units, entities, truncated: false }
}

