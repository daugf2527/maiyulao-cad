import { createHash, randomUUID } from 'node:crypto'
import { createReadStream, rmSync } from 'node:fs'
import { copyFile, lstat, mkdir, readdir, rm, stat, writeFile } from 'node:fs/promises'
import path from 'node:path'
import { pipeline } from 'node:stream/promises'
import { fileURLToPath } from 'node:url'
import type { Doc } from '../../shared/types.ts'
import { CliError, runCli, stopAll } from '../cli/run.ts'
import { sizeOf } from './files.ts'
import { clearJobs, newJobs, share, stopKeeping, type Jobs } from './jobs.ts'
import { openWorkDir } from './workDir.ts'

const SAMPLES_DIR = fileURLToPath(new URL('../../../tests/fixtures/public_dwgs/', import.meta.url))
/** The most that all open drawings, their versions and the files for one answer may use on the disk together. */
export const MAX_STORED = 4 * 1024 ** 3
/** A page that crashed cannot say that it closed its drawing. After this long without a question, nobody waits for it. */
export const FORGOTTEN_MS = 12 * 60 * 60 * 1000
/** Answers about a big drawing use a lot of memory, so only the drawings used last keep theirs. */
const MAX_WARM = 4

/** One version of a drawing on disk. An edit makes a new one and never changes this one. */
export type StoredDoc = Doc & { file: string; dir: string; jobs: Jobs; family: Family; room: Room; /** Every version that led to this one, and itself. */ line: string[]; /** Somebody asked for it by its id, so it may be on a page. */ isOpened?: true }
/** All versions of one open drawing share this, so a page that still works keeps its undo steps too. */
type Family = { lastUsed: number; /** It was started here, so there is no file that it came from. */ isNew: boolean }
/** What one file or folder may use on the disk. */
type Room = { bytes: number }
/** `bytes` is about how big the file will be. A new version belongs to the family of the one it comes from. */
type Plan = { bytes: number; family?: Family; line?: string[]; isNew?: boolean }

/** The drawing used last is at the end. */
const docs = new Map<string, StoredDoc>()
let workDir: string | undefined
const rooms = new Set<Room>()

export function cleanUp() {
  // A command that still writes would put its file back into the folder. It needs a moment to stop, so the folder is tried again.
  stopAll()
  if (workDir) rmSync(workDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 20 })
  workDir = undefined
  docs.clear()
  rooms.clear()
}

export function drawingExtension(name: string): '.dwg' | '.dxf' | null {
  const ext = path.extname(name).toLowerCase()
  return ext === '.dwg' || ext === '.dxf' ? ext : null
}

/** Makes sure that a file may be this big. Only forgotten drawings make way, never one that a page may still need. */
async function resize(room: Room, bytes: number) {
  const isFull = () => [...rooms].reduce((sum, other) => (other === room ? sum : sum + other.bytes), bytes) > MAX_STORED
  if (isFull()) {
    const old = Date.now() - FORGOTTEN_MS
    await Promise.all([...docs.values()].filter((doc) => doc.family.lastUsed < old).map((doc) => removeDoc(doc.id)))
  }
  if (isFull()) throw new CliError('STORAGE_FULL', 'There is no room for more copies of drawings.')
  room.bytes = bytes
  rooms.add(room)
}

/** Keeps room for about `bytes`, then writes. Nobody knows the exact size before that, so it is corrected afterwards. */
async function writeInRoom(target: string, bytes: number, write: (target: string) => Promise<unknown>): Promise<Room> {
  const room: Room = { bytes }
  await resize(room, bytes)
  try {
    await write(target)
    await resize(room, await sizeOf(target))
    return room
  } catch (error) {
    rooms.delete(room)
    throw error
  }
}

export function checkFileName(name: string) {
  const ext = drawingExtension(name)
  if (!ext) throw new CliError('UNSUPPORTED_FILE', 'Please choose a .dwg or .dxf file.')
  return ext
}

/** Adds a drawing. `write` must put the file at the path it is given. */
export async function createDoc(name: string, plan: Plan, write: (file: string) => Promise<unknown>): Promise<StoredDoc> {
  const ext = checkFileName(name)
  const id = randomUUID()
  workDir ??= openWorkDir()
  const dir = path.join(workDir, id)
  const file = path.join(dir, `drawing${ext}`)
  try {
    const room = await writeInRoom(file, plan.bytes, async () => {
      await mkdir(dir)
      await write(file)
    })
    const family = plan.family ?? { lastUsed: Date.now(), isNew: plan.isNew ?? false }
    const doc: StoredDoc = { id, name: path.basename(name), bytes: room.bytes, file, dir, jobs: newJobs(), family, room, line: [...(plan.line ?? []), id] }
    docs.set(id, doc)
    return doc
  } catch (error) {
    await rm(dir, { recursive: true, force: true })
    throw error
  }
}

type Temp<T> = {
  /** The end of the file's name. Without one it can be a folder. */
  ext: string
  /** About how big it will be. */
  bytes: number
  write: (target: string) => Promise<unknown>
  read: (target: string) => Promise<T>
}

/** A file that only one answer needs. It counts towards the limit like a drawing, and is gone when the answer is there. */
export async function withTemp<T>(doc: StoredDoc, { ext, bytes, write, read }: Temp<T>): Promise<T> {
  const target = path.join(doc.dir, `${randomUUID()}${ext}`)
  let room: Room | undefined
  try {
    room = await writeInRoom(target, bytes, write)
    return await read(target)
  } finally {
    await rm(target, { recursive: true, force: true })
    if (room) rooms.delete(room)
  }
}

/** A folder that lives longer than one answer, such as that of a chat. What is in it counts towards the limit too. */
export type Folder = {
  path: string
  /** Makes a copy of this drawing the only file in the folder, and gives its name. */
  keepCopy: (doc: StoredDoc) => Promise<string>
  /** Makes the folder hold that copy and nothing else, as it was at first. Nothing may write into it meanwhile. */
  restore: () => Promise<void>
  remove: () => Promise<void>
}

async function digestOf(file: string) {
  const hash = createHash('sha256')
  await pipeline(createReadStream(file, { highWaterMark: 1024 ** 2 }), hash)
  return hash.digest('hex')
}

/** A link is no copy, even when it leads to the right content. */
const isCopy = async (file: string, digest: string) =>
  lstat(file).then(async (info) => info.isFile() && (await digestOf(file)) === digest).catch(() => false)

export async function createFolder(): Promise<Folder> {
  workDir ??= openWorkDir()
  const folder = path.join(workDir, randomUUID())
  await mkdir(folder)
  let room: Room | undefined
  let copy: { of: string; file: string; digest: string } | undefined
  const drop = () => room && rooms.delete(room)
  return {
    path: folder,
    // A new name for each, because programs remember a file by it.
    keepCopy: async (doc) => {
      const name = `${randomUUID()}${path.extname(doc.file)}`
      const target = path.join(folder, name)
      const next = await writeInRoom(target, doc.bytes, () => copyFile(doc.file, target))
      drop()
      room = next
      copy = { of: doc.file, file: target, digest: await digestOf(doc.file) }
      await keepOnly(folder, name)
      return name
    },
    restore: async () => {
      if (!copy) return
      const { of, file, digest } = copy
      await keepOnly(folder, path.basename(file))
      // The program keeps a file in memory for as long as it does not change, so a good copy stays.
      if (await isCopy(file, digest)) return
      await rm(file, { recursive: true, force: true })
      await copyFile(of, file)
    },
    remove: async () => {
      drop()
      // Windows keeps the folder of a program for a moment after its end.
      await rm(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 20 })
    },
  }
}

/** Deletes every other file in the folder. */
async function keepOnly(folder: string, name: string) {
  const others = (await readdir(folder)).filter((other) => other !== name)
  await Promise.all(others.map((other) => rm(path.join(folder, other), { recursive: true, force: true })))
}

export const summary = ({ id, name, bytes, family }: StoredDoc): Doc => ({ id, name, bytes, ...(family.isNew && { isNew: true }) })

export const addUpload = (name: string, bytes: number, data: AsyncIterable<Uint8Array>) => createDoc(name, { bytes }, (file) => writeFile(file, data))

/** Only real files. A link could point to any file on this computer. */
export async function listSamples(folder = SAMPLES_DIR): Promise<string[]> {
  const files = await readdir(folder, { withFileTypes: true }).catch(() => [])
  return files.filter((file) => file.isFile() && drawingExtension(file.name)).map((file) => file.name).sort()
}

export async function addSample(name: string): Promise<StoredDoc> {
  if (!(await listSamples()).includes(name)) throw new CliError('NOT_FOUND', 'That sample does not exist.')
  const sample = path.join(SAMPLES_DIR, name)
  return createDoc(name, { bytes: (await stat(sample)).size }, (file) => copyFile(sample, file))
}

export function getDoc(id: string): StoredDoc {
  const doc = docs.get(id)
  if (!doc) throw new CliError('DOC_GONE', 'This drawing is no longer open. Please open it again.')
  doc.family.lastUsed = Date.now()
  doc.isOpened = true
  docs.delete(id)
  docs.set(id, doc)
  doc.jobs.keeps = true
  for (const old of [...docs.values()].slice(0, -MAX_WARM)) stopKeeping(old.jobs)
  return doc
}

export const hasDoc = (id: string) => docs.has(id)

export async function removeDoc(id: string) {
  const doc = docs.get(id)
  if (!doc) return
  docs.delete(id)
  rooms.delete(doc.room)
  clearJobs(doc.jobs)
  await rm(doc.dir, { recursive: true, force: true })
}

/** Asks the CLI once for each question, as long as somebody still waits for the answer. */
export const askOnce = (doc: StoredDoc, args: string[], asker: AbortSignal) =>
  share(doc.jobs, JSON.stringify(args), asker, (signal) => runCli(args, { signal }))
