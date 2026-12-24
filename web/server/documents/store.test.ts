import assert from 'node:assert/strict'
import { truncate, writeFile } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { after, test } from 'node:test'
import { cleanUp, createDoc, FORGOTTEN_MS, getDoc, MAX_STORED, removeDoc, type StoredDoc } from './store.ts'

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
