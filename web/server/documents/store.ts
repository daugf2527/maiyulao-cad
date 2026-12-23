import { randomUUID } from 'node:crypto'
import { mkdtempSync, rmSync } from 'node:fs'
import { copyFile, mkdir, readdir, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { CliError, runCli } from '../cli/run.ts'

const SAMPLES_DIR = fileURLToPath(new URL('../../../tests/fixtures/public_dwgs/', import.meta.url))
const WORK_DIR = mkdtempSync(path.join(tmpdir(), 'maiyulao-web-'))
const MAX_CACHED = 24

export type Doc = { id: string; name: string; file: string; dir: string; cache: Map<string, Promise<unknown>> }

const docs = new Map<string, Doc>()

export function cleanUp() {
  rmSync(WORK_DIR, { recursive: true, force: true })
}

export function drawingExtension(name: string): '.dwg' | '.dxf' | null {
  const ext = path.extname(name).toLowerCase()
  return ext === '.dwg' || ext === '.dxf' ? ext : null
}

async function createDoc(name: string, write: (file: string) => Promise<void>): Promise<Doc> {
  const ext = drawingExtension(name)
  if (!ext) throw new CliError('UNSUPPORTED_FILE', 'Please choose a .dwg or .dxf file.')
  const id = randomUUID()
  const dir = path.join(WORK_DIR, id)
  await mkdir(dir)
  const file = path.join(dir, `drawing${ext}`)
  await write(file)
  const doc: Doc = { id, name: path.basename(name), file, dir, cache: new Map() }
  docs.set(id, doc)
  return doc
}

export const addUpload = (name: string, data: Uint8Array) => createDoc(name, (file) => writeFile(file, data))

export async function listSamples(): Promise<string[]> {
  const names = await readdir(SAMPLES_DIR).catch(() => [])
  return names.filter((name) => drawingExtension(name)).sort()
}

export async function addSample(name: string): Promise<Doc> {
  if (!(await listSamples()).includes(name)) throw new CliError('NOT_FOUND', 'That sample does not exist.')
  return createDoc(name, (file) => copyFile(path.join(SAMPLES_DIR, name), file))
}

export function getDoc(id: string): Doc {
  const doc = docs.get(id)
  if (!doc) throw new CliError('DOC_GONE', 'This drawing is no longer open. Please open it again.')
  return doc
}

/** Keeps an answer about a drawing, so the slow work behind it runs only once. */
export function remember<T>(doc: Doc, key: string, make: () => Promise<T>): Promise<T> {
  const hit = doc.cache.get(key)
  if (hit) return hit as Promise<T>
  const oldest = doc.cache.keys().next()
  if (doc.cache.size >= MAX_CACHED && !oldest.done) doc.cache.delete(oldest.value)
  const result = make()
  doc.cache.set(key, result)
  result.catch(() => doc.cache.delete(key))
  return result
}

export const askOnce = (doc: Doc, args: string[]) => remember(doc, JSON.stringify(args), () => runCli(args))

export const tempFile = (doc: Doc, ext: string) => path.join(doc.dir, `${randomUUID()}${ext}`)
