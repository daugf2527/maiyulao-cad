import { writeFile } from 'node:fs/promises'
import path from 'node:path'
import type { ExportKind, NoteText } from '../../shared/types.ts'
import { runCli } from '../cli/run.ts'
import { readOutput } from '../documents/files.ts'
import { withTemp, type StoredDoc } from '../documents/store.ts'

type Options = { layout: string; notes: NoteText[]; includeAudit: boolean }
type Output = { data: Uint8Array<ArrayBuffer>; fileName: string; type: string }

/** A download is in memory once, so this is only for a file that went wrong. */
const MAX_EXPORT = 1024 ** 3

const TYPES: Record<string, string> = {
  '.pdf': 'application/pdf',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.csv': 'text/csv; charset=utf-8',
}

const KINDS: Record<Exclude<ExportKind, 'drawing'>, { ext: string; suffix: string }> = {
  dxf: { ext: '.dxf', suffix: '' },
  pdf: { ext: '.pdf', suffix: '' },
  'pdf-all': { ext: '.pdf', suffix: '-all-sheets' },
  svg: { ext: '.svg', suffix: '' },
  png: { ext: '.png', suffix: '' },
  'csv-blocks': { ext: '.csv', suffix: '-blocks' },
  'csv-layers': { ext: '.csv', suffix: '-layers' },
  'notes-dwg': { ext: '.dwg', suffix: '-reviewed' },
  'notes-dxf': { ext: '.dxf', suffix: '-reviewed' },
}

async function take(file: string, fileName: string): Promise<Output> {
  const data = new Uint8Array(await readOutput(file, MAX_EXPORT))
  const type = TYPES[path.extname(file)] ?? 'application/octet-stream'
  return { data, fileName, type }
}

export async function exportDoc(doc: StoredDoc, kind: ExportKind, options: Options, signal: AbortSignal): Promise<Output> {
  const { name } = path.parse(doc.name)
  if (kind === 'drawing') return take(doc.file, `${name}${doc.family.isNew ? '' : '-edited'}${path.extname(doc.file)}`)
  const { ext, suffix } = KINDS[kind]
  const fileName = `${name}${suffix}${ext}`
  const layout = `--layout=${options.layout}`
  const { bytes } = doc

  if (kind === 'csv-blocks' || kind === 'csv-layers') {
    return withTemp(doc, {
      ext: '',
      bytes,
      write: (dir) => runCli(['measure', doc.file, layout, `--csv-dir=${dir}`], { signal }),
      read: (dir) => take(path.join(dir, kind === 'csv-blocks' ? 'blocks.csv' : 'layers.csv'), fileName),
    })
  }

  const make = (args: string[]) =>
    withTemp(doc, { ext, bytes, write: (out) => runCli([...args, `--out=${out}`], { signal }), read: (out) => take(out, fileName) })

  // On layer 0, because the CLI would make a layer for notes that nobody wrote.
  if (kind === 'dxf') return make(['annotate', doc.file, '--no-rotate', '--layer=0'])
  if (kind === 'notes-dwg' || kind === 'notes-dxf') {
    const args = ['annotate', doc.file, layout, '--no-rotate', ...(options.includeAudit ? ['--include-audit'] : [])]
    if (options.notes.length === 0) return make(args)
    const notes = JSON.stringify(options.notes)
    return withTemp(doc, {
      ext: '.json',
      bytes: Buffer.byteLength(notes),
      write: (file) => writeFile(file, notes),
      read: (file) => make([...args, `--notes-json=${file}`]),
    })
  }
  return make(['render', doc.file, kind === 'pdf-all' ? '--layout=all' : layout, ...(kind === 'png' ? ['--max-px=4096'] : [])])
}

export const exportRedline = (before: StoredDoc, after: StoredDoc, layout: string, signal: AbortSignal): Promise<Output> =>
  withTemp(after, {
    ext: '.pdf',
    bytes: after.bytes,
    write: (out) => runCli(['diff', before.file, after.file, `--layout=${layout}`, `--pdf=${out}`], { signal }),
    read: (out) => take(out, `${path.parse(after.name).name}-changes.pdf`),
  })
