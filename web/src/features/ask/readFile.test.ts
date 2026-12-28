import assert from 'node:assert/strict'
import { test } from 'node:test'
import { MAX_FILE_BYTES, MAX_FILE_TEXT } from '../../../shared/chat.ts'
import { FileError, pastesFiles, readFile, textOf } from './readFile.ts'

const code = (name: string, content: BlobPart, type = '') =>
  readFile(new File([content], name, { type })).then(({ type: kind }) => kind, (error: unknown) => (error instanceof FileError ? error.code : error))

test('text is read in the encodings that people really have, and other bytes are not text', () => {
  assert.equal(textOf(new TextEncoder().encode('room,area\nA12,33.5')), 'room,area\nA12,33.5')
  assert.equal(textOf(Uint8Array.from([0xb7, 0xbf, 0xbc, 0xe4])), '房间')
  for (const words of ['Größe,Tür', 'Décor;Entrée']) assert.equal(textOf(Buffer.from(words, 'latin1')), words)
  assert.equal(textOf(Uint8Array.from([0xff, 0xfe, 0x3f, 0x62])), '房')
  assert.equal(textOf(Uint8Array.from([0x50, 0x4b, 3, 4, 0, 0])), null)
  assert.equal(textOf(Uint8Array.from([1, 2, 3])), null)
})

test('each file that cannot be used has its own reason', async () => {
  assert.equal(await code('rules.docx', 'PK'), 'office')
  assert.equal(await code('Plan.DWG', 'AC1032'), 'drawing')
  assert.equal(await code('plan.dgn', Uint8Array.from([8, 9, 0])), 'kind', 'the page cannot open it either')
  assert.equal(await code('large.pdf', new Uint8Array(MAX_FILE_BYTES + 1)), 'tooBig')
  assert.equal(await code('data.zip', Uint8Array.from([0x50, 0x4b, 3, 4, 0])), 'kind')
  assert.equal(await code('empty.txt', ' '), 'broken')
  assert.equal(await code('long.txt', 'a'.repeat(MAX_FILE_TEXT + 1)), 'tooLong')
  assert.equal(await code('notes.csv', 'a,b'), 'text/plain')
  assert.equal((await readFile(new File([Uint8Array.from([0xb7, 0xbf])], 'a.csv'))).size, 3, 'as it is sent')
})

test('a paste means its files when the text is nothing but their names', () => {
  const files = [{ name: 'rooms.pdf' }, { name: 'Bürohaus.csv' }]
  assert.ok(pastesFiles(files, ''))
  assert.ok(pastesFiles([files[0]!], 'rooms.pdf'))
  // A Mac can give the name with the accent apart from its letter.
  assert.ok(pastesFiles(files, 'rooms.pdf\r\n' + 'Bürohaus.csv'.normalize('NFD') + '\n'))
  // Cells or formatted words, which come with a picture of themselves.
  assert.ok(!pastesFiles([{ name: 'image.png' }], 'Room\tArea\nHall\t24'))
  assert.ok(!pastesFiles(files, 'rooms.pdf\nsee page 2'))
  assert.ok(!pastesFiles([], ''))
})
