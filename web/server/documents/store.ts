import { randomUUID } from 'node:crypto'
import { mkdtempSync, rmSync } from 'node:fs'
import { copyFile, mkdir, readdir, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import type { Doc } from '../../shared/types.ts'
import { CliError, runCli } from '../cli/run.ts'
import { clearJobs, share, type Jobs } from './jobs.ts'

const SAMPLES_DIR = fileURLToPath(new URL('../../../tests/fixtures/public_dwgs/', import.meta.url))
const WORK_DIR = mkdtempSync(path.join(tmpdir(), 'maiyulao-web-'))
/** Answers about a big drawing use a lot of memory, so only the drawings used last keep theirs. */
const MAX_WARM = 4

/** One version of a drawing on disk. An edit makes a new one and never changes this one. */
export type StoredDoc = Doc & { file: string; dir: string; jobs: Jobs }

/** The drawing used last is at the end. */
const docs = new Map<string, StoredDoc>()

export function cleanUp() {
  rmSync(WORK_DIR, { recursive: true, force: true })
}

export function drawingExtension(name: string): '.dwg' | '.dxf' | null {
  const ext = path.extname(name).toLowerCase()
  return ext === '.dwg' || ext === '.dxf' ? ext : null
}

/** Adds a drawing. `write` must put the file at the path it is given. */
export async function createDoc(name: string, write: (file: string) => Promise<unknown>): Promise<StoredDoc> {
  const ext = drawingExtension(name)
  if (!ext) throw new CliError('UNSUPPORTED_FILE', 'Please choose a .dwg or .dxf file.')
  const id = randomUUID()
  const dir = path.join(WORK_DIR, id)
  await mkdir(dir)
  const file = path.join(dir, `drawing${ext}`)
  try {
    await write(file)
    const doc: StoredDoc = { id, name: path.basename(name), bytes: (await stat(file)).size, file, dir, jobs: new Map() }
    docs.set(id, doc)
    return doc
  } catch (error) {
    await rm(dir, { recursive: true, force: true })
    throw error
  }
}

export const summary = ({ id, name, bytes }: StoredDoc): Doc => ({ id, name, bytes })

export const addUpload = (name: string, data: Uint8Array) => createDoc(name, (file) => writeFile(file, data))

export async function listSamples(): Promise<string[]> {
  const names = await readdir(SAMPLES_DIR).catch(() => [])
  return names.filter((name) => drawingExtension(name)).sort()
}

export async function addSample(name: string): Promise<StoredDoc> {
  if (!(await listSamples()).includes(name)) throw new CliError('NOT_FOUND', 'That sample does not exist.')
  return createDoc(name, (file) => copyFile(path.join(SAMPLES_DIR, name), file))
}

export function getDoc(id: string): StoredDoc {
  const doc = docs.get(id)
  if (!doc) throw new CliError('DOC_GONE', 'This drawing is no longer open. Please open it again.')
  docs.delete(id)
  docs.set(id, doc)
  for (const old of [...docs.values()].slice(0, -MAX_WARM)) clearJobs(old.jobs)
  return doc
}

export async function removeDoc(id: string) {
  const doc = docs.get(id)
  if (!doc) return
  docs.delete(id)
  clearJobs(doc.jobs)
  await rm(doc.dir, { recursive: true, force: true })
}

/** Asks the CLI once for each question, as long as somebody still waits for the answer. */
export const askOnce = (doc: StoredDoc, args: string[], asker: AbortSignal) =>
  share(doc.jobs, JSON.stringify(args), asker, (signal) => runCli(args, { signal }))

export const tempFile = (doc: StoredDoc, ext: string) => path.join(doc.dir, `${randomUUID()}${ext}`)
