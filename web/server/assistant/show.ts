import type { Shown } from '../../shared/chat.ts'
import type { Box } from '../../shared/types.ts'
import { boxOfAll, overlaps } from '../../shared/box.ts'
import { CliError, type Json } from '../cli/run.ts'
import { askOnce, type StoredDoc } from '../documents/store.ts'
import { objectsIn, sceneOf, type Scene } from '../drawing/scene.ts'
import { MAX_NAME } from '../names.ts'
import { tableKey } from '../../shared/tableName.ts'
import { list } from './json.ts'

/** The page can ask for this many objects at once. More are shown as one area. */
const MAX_SHOWN = 4096
const MAX_ASKED = 1000
const MAX_HITS = 500
/** So many names help the AI to try again. */
const MAX_NAMES = 40

const wrong = (message: string) => new CliError('SHOW', message)
const short = (value: number) => Number(value.toPrecision(10))
const plain = (value: string) => value.replace(/\s+/g, ' ').trim().toLowerCase()

const many = (value: unknown): unknown[] => (Array.isArray(value) ? value : [])

type Room = { id: number; bbox: Box; labels?: string[]; area_m2?: number | null }
type Found = Pick<Shown, 'box' | 'handles' | 'room' | 'layer'> & { missing?: string[]; note?: string; texts?: string[] }

/** What the AI can point at. It gives exactly one of these. */
const KINDS = ['handles', 'layer', 'room', 'text', 'box'] as const
type Kind = (typeof KINDS)[number]

type Where = { doc: StoredDoc; sheet: string[]; scene: Scene; signal: AbortSignal }

function byHandles({ scene }: Where, given: unknown): Found {
  const asked = [...new Set(many(given).map((one) => (typeof one === 'string' ? one.toUpperCase() : JSON.stringify(one))))]
  if (asked.length === 0) throw wrong('Give the handles as a list of texts, such as ["2A1", "2A2"].')
  if (asked.length > MAX_ASKED) throw wrong(`At most ${MAX_ASKED} handles. Show a layer or a box instead.`)
  const missing: string[] = []
  const handles = new Set<string>()
  let isInside = false
  for (const handle of asked) {
    const owners = scene.objects.has(handle) ? [handle] : scene.owners.get(handle)
    if (!owners) missing.push(handle)
    else if (owners[0] !== handle) isInside = true
    owners?.forEach((owner) => handles.add(owner))
  }
  if (handles.size === 0) throw wrong('None of these handles is a visible object on this sheet. They may be erased, on another sheet, or on a layer that is off or frozen.')
  const box = boxOfAll([...handles].map((handle) => scene.objects.get(handle)!.bbox))
  return { box, handles: [...handles], missing, ...(isInside && { note: 'Some handles are pieces of a block, so the whole block is selected.' }) }
}

/** A layer is found in any case, as the CLI finds it (`normalize_name`), and the page hears the name the drawing gives it. */
function byLayer({ scene }: Where, name: unknown): Found {
  const key = typeof name === 'string' ? tableKey(name) : undefined
  const isIt = (layer: string) => key !== undefined && tableKey(layer) === key
  const boxes: Box[] = []
  const handles: string[] = []
  const names = new Set<string>()
  let found: string | undefined
  for (const { handle_hex, layer, bbox, parts } of scene.objects.values()) {
    const on = isIt(layer) ? [bbox] : parts.flatMap((part) => (isIt(part.layer) ? [part.bbox] : []))
    if (on.length > 0) handles.push(handle_hex)
    boxes.push(...on)
    found ??= isIt(layer) ? layer : parts.find((part) => isIt(part.layer))?.layer
    parts.forEach((part) => names.add(part.layer))
  }
  if (handles.length === 0) throw wrong(`Nothing visible on that layer on this sheet. Layers with something: ${JSON.stringify([...names].slice(0, MAX_NAMES))}`)
  return { box: boxOfAll(boxes), handles, layer: found ?? String(name) }
}

const WORD = '[\\p{Script=Latin}\\p{N}]'
/** The words stand on their own in the label. Chinese has no spaces, so there any place counts. A part of a number is another number. */
function isPart(label: string, words: string) {
  if (!words || /^[\p{N}\p{P}\s]+$/u.test(words)) return false
  const escaped = words.replace(/[\\^$.*+?()[\]{}|/]/g, '\\$&')
  const edge = (char: string) => new RegExp(WORD, 'u').test(char)
  return new RegExp(`${edge(words.at(0)!) ? `(?<!${WORD})` : ''}${escaped}${edge(words.at(-1)!) ? `(?!${WORD})` : ''}`, 'u').test(label)
}

async function byRoom({ doc, sheet, signal }: Where, asked: unknown): Promise<Found> {
  const answer = await askOnce(doc, ['measure', doc.file, ...sheet, '--rooms', '--limit=0'], signal)
  const rooms = list(answer.rooms) as unknown as Room[]
  const has = (fits: (label: string) => boolean) => rooms.filter(({ labels = [] }) => labels.map(plain).some(fits))
  const words = plain(String(asked))
  const [byName, byPart] = [has((label) => label === words), has((label) => isPart(label, words))]
  const byId = rooms.filter(({ id }) => id === asked)
  // The AI often gives the number that is written in the room as a number.
  const found = byId.length > 0 ? byId : byName.length > 0 ? byName : byPart
  const [room] = found
  if (room && found.length === 1) return { box: room.bbox, handles: [], room: room.id, texts: room.labels }
  if (rooms.length === 0) throw wrong('No closed rooms were found on this sheet. Show handles, a text or a box instead.')
  const known = (found.length > 0 ? found : rooms).slice(0, MAX_NAMES).map(({ id, labels, area_m2 }) => ({ room: id, texts: labels, area_m2 }))
  throw wrong(`${found.length > 0 ? 'More than one room fits. Give the number of one of them.' : 'There is no such room.'} ${JSON.stringify(known)}`)
}

async function byText({ doc, sheet, scene, signal }: Where, asked: unknown): Promise<Found> {
  // The CLI cannot be started with some control characters.
  // Nor with half of an emoji, which a cut at the limit can leave behind.
  const words = typeof asked === 'string' ? asked.replace(/\p{Cc}/gu, ' ').trim().slice(0, MAX_NAME).replace(/\p{Cs}/gu, '').trim() : ''
  if (!words) throw wrong('Give the text to look for.')
  const answer = await askOnce(doc, ['query', doc.file, ...sheet, `--text=${words}`, `--limit=${MAX_HITS}`], signal)
  const hits = list(answer.hits) as unknown as { handle_hex: string; insert_handle_path?: string[]; bbox?: Box }[]
  const handles = new Set<string>()
  const boxes = hits.flatMap(({ handle_hex, insert_handle_path, bbox }) => {
    const handle = insert_handle_path?.[0] ?? handle_hex
    if (!bbox || !scene.objects.has(handle)) return []
    handles.add(handle)
    return [bbox]
  })
  if (boxes.length === 0) throw wrong('No visible text on this sheet has these words.')
  const total = Number(answer.hit_count)
  return { box: boxOfAll(boxes), handles: [...handles], ...(total > hits.length && { note: `Only the first ${hits.length} of ${total} texts are shown.` }) }
}

function byBox({ scene }: Where, given: unknown): Found {
  const corners = many(given)
  const [x1, y1, x2, y2] = corners.map((one) => (typeof one === 'number' ? one : NaN))
  const box: Box = [Math.min(x1!, x2!), Math.min(y1!, y2!), Math.max(x1!, x2!), Math.max(y1!, y2!)]
  if (corners.length !== 4 || !box.every(Number.isFinite)) throw wrong('Give the box as [x1, y1, x2, y2] in the units of the drawing.')
  const all = boxOfAll([...scene.objects.values()].map(({ bbox }) => bbox))
  // A box that is much bigger than the drawing would make the drawing too small to see.
  if (objectsIn(scene, box, 1).entities.length > 0) {
    return { box: [Math.max(box[0], all[0]), Math.max(box[1], all[1]), Math.min(box[2], all[2]), Math.min(box[3], all[3])], handles: [] }
  }
  throw wrong(`Nothing visible is in this box.${overlaps(all, box) ? '' : ` The sheet is at ${JSON.stringify(all.map(short))}.`}`)
}

const FIND: Record<Kind, (where: Where, given: unknown) => Found | Promise<Found>> = { handles: byHandles, layer: byLayer, room: byRoom, text: byText, box: byBox }

/** Finds what the AI wants to point at. It gives what the page needs to go there, and what the AI hears about it. */
export async function findShown(doc: StoredDoc, layout: string, input: Json, signal: AbortSignal): Promise<{ shown: Shown; said: Json }> {
  const [kind, ...others] = KINDS.filter((one) => input[one] !== undefined && input[one] !== null)
  if (!kind || others.length > 0) throw wrong(`Give exactly one of ${KINDS.join(', ')}.`)
  const sheet = [`--layout=${layout}`, '--no-rotate']
  const scene = await sceneOf(doc, sheet, signal)
  if (scene.objects.size === 0) throw wrong('Nothing is visible on this sheet.')
  const { box, handles, room, layer, texts, missing = [], note } = await FIND[kind]({ doc, sheet, scene, signal }, input[kind])
  const isTooMany = handles.length > MAX_SHOWN
  const notes = [note, isTooMany && `Too many to select, so the page only marks the area around them.`].filter(Boolean)
  return {
    shown: {
      docId: doc.id, layout, box, handles: isTooMany ? [] : handles,
      ...(handles.length > 0 && { count: handles.length }), ...(missing.length > 0 && { missing: missing.length }), ...(room !== undefined && { room }), ...(layer !== undefined && { layer }),
    },
    said: {
      area: box.map(short), ...(handles.length > 0 && { objects: handles.length }), ...(room !== undefined && { room, texts: texts?.slice(0, MAX_NAMES) }),
      ...(missing.length > 0 && { notFound: missing.slice(0, MAX_NAMES), notFoundCount: missing.length }), ...(notes.length > 0 && { note: notes.join(' ') }),
    },
  }
}
