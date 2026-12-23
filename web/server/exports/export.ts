import { readFile, rm, writeFile } from 'node:fs/promises'
import path from 'node:path'
import type { ExportKind, NoteText } from '../../shared/types.ts'
import { runCli } from '../cli/run.ts'
import { tempFile, type StoredDoc } from '../documents/store.ts'

type Options = { layout: string; notes: NoteText[]; includeAudit: boolean }
type Output = { data: Uint8Array<ArrayBuffer>; fileName: string; type: string }

const TYPES: Record<string, string> = {
  '.pdf': 'application/pdf',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.csv': 'text/csv; charset=utf-8',
}

const KINDS: Record<Exclude<ExportKind, 'drawing'>, { ext: string; suffix: string }> = {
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
  const data = new Uint8Array(await readFile(file))
  const type = TYPES[path.extname(file)] ?? 'application/octet-stream'
  return { data, fileName, type }
}

export async function exportDoc(doc: StoredDoc, kind: ExportKind, options: Options): Promise<Output> {
  const { name } = path.parse(doc.name)
  if (kind === 'drawing') return take(doc.file, `${name}-edited${path.extname(doc.file)}`)
  const { ext, suffix } = KINDS[kind]
  const fileName = `${name}${suffix}${ext}`
  const layout = `--layout=${options.layout}`

  if (kind === 'csv-blocks' || kind === 'csv-layers') {
    const dir = tempFile(doc, '')
    try {
      await runCli(['measure', doc.file, layout, `--csv-dir=${dir}`])
      return await take(path.join(dir, kind === 'csv-blocks' ? 'blocks.csv' : 'layers.csv'), fileName)
    } finally {
      await rm(dir, { recursive: true, force: true })
    }
  }

  const out = tempFile(doc, ext)
  const notesFile = tempFile(doc, '.json')
  try {
    if (kind === 'notes-dwg' || kind === 'notes-dxf') {
      const args = ['annotate', doc.file, layout, '--no-rotate', `--out=${out}`]
      if (options.notes.length > 0) {
        await writeFile(notesFile, JSON.stringify(options.notes))
        args.push(`--notes-json=${notesFile}`)
      }
      if (options.includeAudit) args.push('--include-audit')
      await runCli(args)
    } else {
      const target = kind === 'pdf-all' ? '--layout=all' : layout
      await runCli(['render', doc.file, target, `--out=${out}`, ...(kind === 'png' ? ['--max-px=4096'] : [])])
    }
    return await take(out, fileName)
  } finally {
    await Promise.all([rm(out, { force: true }), rm(notesFile, { force: true })])
  }
}

export async function exportRedline(before: StoredDoc, after: StoredDoc, layout: string): Promise<Output> {
  const out = tempFile(after, '.pdf')
  try {
    await runCli(['diff', before.file, after.file, `--layout=${layout}`, `--pdf=${out}`])
    return await take(out, `${path.parse(after.name).name}-changes.pdf`)
  } finally {
    await rm(out, { force: true })
  }
}
