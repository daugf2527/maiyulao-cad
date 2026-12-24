import { randomUUID } from 'node:crypto'
import { rmSync } from 'node:fs'
import { copyFile, mkdir, readdir, rm, stat, writeFile } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import type { Doc } from '../../shared/types.ts'
import { CliError, runCli } from '../cli/run.ts'
import { clearJobs, share, type Jobs } from './jobs.ts'
import { openWorkDir } from './workDir.ts'

const SAMPLES_DIR = fileURLToPath(new URL('../../../tests/fixtures/public_dwgs/', import.meta.url))
/** The most that all open drawings and their versions may use on the disk together. */
export const MAX_STORED = 4 * 1024 ** 3
/** A page that crashed cannot say that it closed its drawing. After this long without a question, nobody waits for it. */
export const FORGOTTEN_MS = 12 * 60 * 60 * 1000
/** Answers about a big drawing use a lot of memory, so only the drawings used last keep theirs. */
const MAX_WARM = 4

/** One version of a drawing on disk. An edit makes a new one and never changes this one. */
export type StoredDoc = Doc & { file: string; dir: string; jobs: Jobs; family: Family }
/** All versions of one open drawing share this, so a page that still works keeps its undo steps too. */
type Family = { lastUsed: number }
/** `bytes` is about how big the file will be. A new version belongs to the family of the one it comes from. */
type Plan = { bytes: number; family?: Family }

/** The drawing used last is at the end. */
const docs = new Map<string, StoredDoc>()
let workDir: string | undefined
let stored = 0

export function cleanUp() {
  if (workDir) rmSync(workDir, { recursive: true, force: true })
  workDir = undefined
  docs.clear()
  stored = 0
}

export function drawingExtension(name: string): '.dwg' | '.dxf' | null {
  const ext = path.extname(name).toLowerCase()
  return ext === '.dwg' || ext === '.dxf' ? ext : null
}

/** Keeps room for a file before it is written. Only forgotten drawings make way, never one that a page may still need. */
async function takeRoom(bytes: number) {
  if (stored + bytes > MAX_STORED) {
    const old = Date.now() - FORGOTTEN_MS
    await Promise.all([...docs.values()].filter((doc) => doc.family.lastUsed < old).map((doc) => removeDoc(doc.id)))
  }
  if (stored + bytes > MAX_STORED) throw new CliError('STORAGE_FULL', 'There is no room for more copies of drawings.')
  stored += bytes
}

/** Adds a drawing. `write` must put the file at the path it is given. */
export async function createDoc(name: string, plan: Plan, write: (file: string) => Promise<unknown>): Promise<StoredDoc> {
  const ext = drawingExtension(name)
  if (!ext) throw new CliError('UNSUPPORTED_FILE', 'Please choose a .dwg or .dxf file.')
  await takeRoom(plan.bytes)
  const id = randomUUID()
  workDir ??= openWorkDir()
  const dir = path.join(workDir, id)
  const file = path.join(dir, `drawing${ext}`)
  try {
    await mkdir(dir)
    await write(file)
    const bytes = (await stat(file)).size
    const family = plan.family ?? { lastUsed: Date.now() }
    const doc: StoredDoc = { id, name: path.basename(name), bytes, file, dir, jobs: new Map(), family }
    docs.set(id, doc)
    stored += bytes - plan.bytes
    return doc
  } catch (error) {
    stored -= plan.bytes
    await rm(dir, { recursive: true, force: true })
    throw error
  }
}

export const summary = ({ id, name, bytes }: StoredDoc): Doc => ({ id, name, bytes })

export const addUpload = (name: string, data: Uint8Array) => createDoc(name, { bytes: data.byteLength }, (file) => writeFile(file, data))

export async function listSamples(): Promise<string[]> {
  const names = await readdir(SAMPLES_DIR).catch(() => [])
  return names.filter((name) => drawingExtension(name)).sort()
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
  docs.delete(id)
  docs.set(id, doc)
  for (const old of [...docs.values()].slice(0, -MAX_WARM)) clearJobs(old.jobs)
  return doc
}

export async function removeDoc(id: string) {
  const doc = docs.get(id)
  if (!doc) return
  docs.delete(id)
  stored -= doc.bytes
  clearJobs(doc.jobs)
  await rm(doc.dir, { recursive: true, force: true })
}

/** Asks the CLI once for each question, as long as somebody still waits for the answer. */
export const askOnce = (doc: StoredDoc, args: string[], asker: AbortSignal) =>
  share(doc.jobs, JSON.stringify(args), asker, (signal) => runCli(args, { signal }))

export const tempFile = (doc: StoredDoc, ext: string) => path.join(doc.dir, `${randomUUID()}${ext}`)
