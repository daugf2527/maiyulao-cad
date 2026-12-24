import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { mkdir, truncate, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import {
  addSample, cleanUp, createDoc, FORGOTTEN_MS, getDoc, listSamples, MAX_STORED, removeDoc, withTemp, type StoredDoc,
} from './store.ts'

const BIG = Math.floor(MAX_STORED / 3)
/** A file that says it is big, but uses no room on the disk. */
const open = (from?: StoredDoc, bytes = BIG) =>
  createDoc('plan.dxf', { bytes, family: from?.family }, async (file) => {
    await writeFile(file, '')
    await truncate(file, bytes)
  })
const full = { code: 'STORAGE_FULL' }

after(cleanUp)

test('stops at the limit, and only forgotten drawings make way', async () => {
  const first = await open()
  const edited = await open(first)
  const other = await open()
  await assert.rejects(open(), full)

  await removeDoc(other.id)
  const again = await open()
  await assert.rejects(open(), full)

  // A new question about any version keeps all versions of that drawing.
  first.family.lastUsed = Date.now() - FORGOTTEN_MS - 1000
  getDoc(edited.id)
  await assert.rejects(open(), full)
  assert.ok(existsSync(first.file))

  first.family.lastUsed = Date.now() - FORGOTTEN_MS - 1000
  await open()
  assert.ok(!existsSync(first.file) && !existsSync(edited.file) && existsSync(again.file))
  assert.throws(() => getDoc(first.id), { code: 'DOC_GONE' })
})

test('a drawing that could not be written gives its room back', async () => {
  cleanUp()
  const fail = () => createDoc('plan.dxf', { bytes: MAX_STORED }, () => Promise.reject(new Error('disk')))
  for (let i = 0; i < 3; i += 1) await assert.rejects(fail(), /disk/)
  await open()
})

test('drawings that come at the same time cannot pass the limit together', async () => {
  cleanUp()
  const results = await Promise.allSettled([open(), open(), open(), open(), open()])
  assert.deepEqual(results.map(({ status }) => status), ['fulfilled', 'fulfilled', 'fulfilled', 'rejected', 'rejected'])
})

/** A file for one answer that turns out to have this size. */
const temp = (doc: StoredDoc, bytes: number, read: () => Promise<unknown> = async () => {}, planned = 0) =>
  withTemp(doc, {
    ext: '.svg',
    bytes: planned,
    write: async (file) => {
      await writeFile(file, '')
      await truncate(file, bytes)
    },
    read,
  })

test('files for one answer count too, and give their room back', async () => {
  cleanUp()
  const doc = await open()
  await temp(doc, BIG, async () => {
    // One third is the drawing and one third is this file.
    await open()
    await assert.rejects(open(), full)
  })
  assert.deepEqual(readdirSync(doc.dir), ['drawing.dxf'])
  await assert.rejects(temp(doc, 0, () => Promise.reject(new Error('read'))), /read/)
  await open()
  await assert.rejects(temp(doc, 1000), full)
  assert.deepEqual(readdirSync(doc.dir), ['drawing.dxf'])
})

test('room is kept while a file is written, before anybody knows its size', async () => {
  cleanUp()
  const doc = await open()
  const results = await Promise.allSettled([1, 2, 3].map(() => temp(doc, 0, undefined, BIG)))
  assert.deepEqual(results.map(({ status }) => status), ['fulfilled', 'fulfilled', 'rejected'])
})

test('a file that is much bigger than planned does not stay', async () => {
  cleanUp()
  const doc = await open()
  const write = async (file: string) => {
    await writeFile(file, '')
    await truncate(file, MAX_STORED)
  }
  await assert.rejects(createDoc('plan.dxf', doc, write), full)
  await assert.rejects(temp(doc, MAX_STORED), full)
  assert.deepEqual(readdirSync(path.dirname(doc.dir)), [doc.id])
  await open(doc)
})

test('a folder counts with everything in it', async () => {
  cleanUp()
  const doc = await open()
  const write = async (dir: string) => {
    await mkdir(dir)
    for (const name of ['a.csv', 'b.csv']) {
      await writeFile(path.join(dir, name), '')
      await truncate(path.join(dir, name), BIG)
    }
  }
  await withTemp(doc, { ext: '', bytes: 0, write, read: () => assert.rejects(open(), full) })
  assert.deepEqual(readdirSync(doc.dir), ['drawing.dxf'])
})

test('a link is never a sample', async () => {
  const folder = mkdtempSync(path.join(tmpdir(), 'samples-'))
  writeFileSync(path.join(folder, 'real.dwg'), 'x')
  symlinkSync(path.join(folder, 'real.dwg'), path.join(folder, 'link.dwg'))
  assert.deepEqual(await listSamples(folder), ['real.dwg'])
  rmSync(folder, { recursive: true })
  for (const name of ['../canteen.dwg', 'none.dwg', '']) await assert.rejects(addSample(name), { code: 'NOT_FOUND' })
})
