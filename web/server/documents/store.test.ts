import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { mkdir, truncate, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { setTimeout as sleep } from 'node:timers/promises'
import { share } from './jobs.ts'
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

/** A question about a drawing that is only answered when the test says so. */
function ask(doc: StoredDoc) {
  const state = { stopped: false, runs: 0, finish: () => {} }
  const again = () =>
    share(getDoc(doc.id).jobs, 'slow', new AbortController().signal, (signal) => {
      state.runs += 1
      return new Promise<string>((resolve, reject) => {
        state.finish = () => resolve(doc.id)
        signal.addEventListener('abort', () => {
          state.stopped = true
          reject(new Error('stopped'))
        })
      })
    })
  return { state, again, answer: again() }
}
const many = (count: number) => Promise.all(Array.from({ length: count }, () => open(undefined, 0)))

test('many drawings can load at the same time', async () => {
  cleanUp()
  const docs = await many(12)
  const asked = docs.map(ask)
  assert.deepEqual(asked.filter(({ state }) => state.stopped), [])
  for (const { state } of asked) state.finish()
  assert.deepEqual(await Promise.all(asked.map(({ answer }) => answer)), docs.map(({ id }) => id))
})

test('only the drawings used last keep their answers, also when those come late', async () => {
  cleanUp()
  const docs = await many(7)
  const [early, ...late] = docs.map(ask)
  early!.state.finish()
  for (const { state } of late) state.finish()
  await Promise.all([early!, ...late].map(({ answer }) => answer))
  await sleep(0)
  assert.deepEqual(docs.map(({ jobs }) => jobs.answers.size), [0, 0, 0, 1, 1, 1, 1])

  // An old drawing that is used again keeps its answers again, and the oldest of the others makes way.
  const [first] = docs
  const { state, answer, again } = ask(first!)
  state.finish()
  await answer
  await again()
  assert.equal(state.runs, 1)
  assert.deepEqual(docs.map(({ jobs }) => jobs.answers.size), [1, 0, 0, 0, 1, 1, 1])
})

test('a drawing that is used again while it still loads keeps that answer', { timeout: 5000 }, async () => {
  cleanUp()
  const docs = await many(6)
  const { state, answer, again } = ask(docs[0]!)
  for (const doc of docs.slice(1)) getDoc(doc.id)
  const second = again()
  state.finish()
  await Promise.all([answer, second])
  await again()
  assert.equal(state.runs, 1)
})

test('closing a drawing stops its work, and only its work', async () => {
  cleanUp()
  const docs = await many(6)
  const asked = docs.map(ask)
  const ends = Promise.allSettled(asked.map(({ answer }) => answer))
  // The first is one that no longer keeps its answers, and the last is one that does.
  for (const i of [0, 5]) await removeDoc(docs[i]!.id)
  assert.deepEqual(asked.map(({ state }) => state.stopped), [true, false, false, false, false, true])
  for (const doc of docs) await removeDoc(doc.id)
  assert.ok(asked.every(({ state }) => state.stopped))
  assert.ok((await ends).every(({ status }) => status === 'rejected'))
  assert.ok(docs.every(({ jobs }) => jobs.answers.size === 0))
})
