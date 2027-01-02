import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import type { Json } from '../cli/run.ts'

/** Stands in for the CLI: a wall, a door block with two pieces in two places, a line without a layer of its own, and three rooms. */
const temp = mkdtempSync(path.join(tmpdir(), 'show-test-'))
const cli = path.join(temp, 'cad.mjs')
writeFileSync(cli, `#!/usr/bin/env node
const args = process.argv.slice(2)
const piece = (handle_hex, layer, [min_x, min_y, max_x, max_y], more = {}) => ({ handle_hex, etype: 'LINE', layer, bbox: [min_x, min_y, max_x, max_y], points: [[min_x, min_y], [max_x, max_y]], closed: false, text: null, length: 5, area: 0, ...more })
const say = (answer) => console.log(JSON.stringify({ ok: true, ...answer }))
if (args[0] === 'measure') {
  say({ rooms: [
    { id: 1, labels: ['Kitchen', '12.5'], area_m2: 12.5, bbox: [0, 0, 4, 4] },
    { id: 2, labels: ['Bath 1'], area_m2: 5, bbox: [5, 0, 8, 4] },
    { id: 3, labels: ['Bath 2'], area_m2: 6, bbox: [9, 0, 12, 4] },
    { id: 4, labels: ['中心厨房', '114', '47.67'], area_m2: 47.67, bbox: [10, 0, 14, 4] },
    { id: 5, labels: ['Hall'], area_m2: 1, bbox: [0, 5, 1, 6] },
    { id: 6, labels: ['Hall West', 'WC-1 (men)/[x]'], area_m2: 1, bbox: [2, 5, 3, 6] },
  ] })
} else if (args.includes('--type=INSERT')) {
  say({ instances: ['D1', 'D2'].map((handle_hex) => ({ handle_hex, layer: 'door', raw_block_name: 'DOOR', insert_handle_path: [handle_hex], bbox: null })) })
} else if (args.some((arg) => arg.startsWith('--text='))) {
  const text = args.find((arg) => arg.startsWith('--text=')).slice(7)
  const hit = { handle_hex: 'C1', insert_handle_path: ['D2'], bbox: [20.5, 0.5, 20.6, 0.6] }
  say(text === 'EXIT' ? { hit_count: 900, hits: [hit, { handle_hex: 'FF', bbox: [90, 90, 91, 91] }] } : { hit_count: 0, hits: [] })
} else {
  const many = process.env.MANY === '1' ? Array.from({ length: 4097 }, (_, i) => piece((4096 + i).toString(16).toUpperCase(), 'many', [i, 50, i + 1, 51])) : []
  say({ entities: [
    piece('A1', 'Wall', [0, 0, 10, 0]), piece('A2', 'Wall', [0, 8, 10, 8]),
    ...['D1', 'D2'].flatMap((top, i) => [piece('C1', 'door', [i * 20, 0, i * 20 + 1, 1], { insert_handle_path: [top] }), piece('C2', 'glass', [i * 20, 1, i * 20 + 1, 3], { insert_handle_path: [top, 'B1'] })]),
    ...many,
  ] })
}
`, { mode: 0o755 })
process.env.MAIYULAO_CAD_BIN = cli
const { addUpload, cleanUp, getDoc } = await import('../documents/store.ts')
const { findShown } = await import('./show.ts')
after(() => {
  cleanUp()
  rmSync(temp, { recursive: true, force: true })
})

const open = async () => getDoc((await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())).id)
const doc = await open()
const find = (input: Json, on = doc) => findShown(on, 'Model', input, new AbortController().signal)
const place = async (input: Json) => {
  const { docId, layout, ...shown } = (await find(input)).shown
  assert.deepEqual([docId, layout], [doc.id, 'Model'])
  return shown
}

test('handles are found, and the answer says which are not there', async () => {
  assert.deepEqual(await place({ handles: ['a1', 'A2', 'A2'] }), { box: [0, 0, 10, 8], handles: ['A1', 'A2'], count: 2 })
  const { shown, said } = await find({ handles: ['A1', 'EE'] })
  assert.deepEqual([shown.handles, shown.missing, said.notFound], [['A1'], 1, ['EE']])
  await assert.rejects(find({ handles: ['EE'] }), /None of these/)
  for (const handles of [[], 'A1', 291]) await assert.rejects(find({ handles }), /as a list of texts/)
  assert.deepEqual((await find({ handles: ['A1', 5] })).said.notFound, ['5'])
  await assert.rejects(find({ handles: Array.from({ length: 1001 }, (_, i) => String(i)) }), /At most/)
})

test('a piece of a block selects the block, everywhere it is', async () => {
  for (const piece of ['C1', 'C2', 'B1']) {
    const { shown, said } = await find({ handles: [piece] })
    assert.deepEqual([shown.handles, shown.box], [['D1', 'D2'], [0, 0, 21, 3]], piece)
    assert.match(String(said.note), /whole block/)
  }
})

test('a layer is everything on it, and the view goes only to what is on it', async () => {
  assert.deepEqual(await place({ layer: 'Wall' }), { box: [0, 0, 10, 8], handles: ['A1', 'A2'], count: 2, layer: 'Wall' })
  // Inside a block that is on another layer.
  assert.deepEqual(await place({ layer: 'glass' }), { box: [0, 1, 21, 3], handles: ['D1', 'D2'], count: 2, layer: 'glass' })
  await assert.rejects(find({ layer: 'nothing' }), /"Wall"/)
})

test('a layer is found in any case, as the CLI finds it, and the page hears its own name', async () => {
  for (const layer of ['wall', 'WALL', 'wAlL']) assert.deepEqual(await place({ layer }), { box: [0, 0, 10, 8], handles: ['A1', 'A2'], count: 2, layer: 'Wall' }, layer)
  assert.deepEqual(await place({ layer: 'GLASS' }), { box: [0, 1, 21, 3], handles: ['D1', 'D2'], count: 2, layer: 'glass' }, 'inside a block')
  for (const layer of ['Wall ', 'Walls', 7]) await assert.rejects(find({ layer }), /Nothing visible on that layer/, String(layer))
})

test('a room is found by its number or by a text in it, and never guessed', async () => {
  const kitchen = { box: [0, 0, 4, 4], handles: [], room: 1 }
  assert.deepEqual(await place({ room: 1 }), kitchen)
  assert.deepEqual(await place({ room: ' KITCHEN ' }), kitchen)
  assert.deepEqual(await place({ room: '厨房' }), { box: [10, 0, 14, 4], handles: [], room: 4 }, 'Chinese has no spaces')
  assert.deepEqual((await find({ room: '114' })).said, { area: [10, 0, 14, 4], room: 4, texts: ['中心厨房', '114', '47.67'] })
  for (const room of ['WC-1', 'wc-1 (men)/[x]', 'men', '(men)']) assert.equal((await place({ room })).room, 6, room)
  // The number in the drawing is not the one in the list, and a part of a word or of a number is something else.
  for (const room of ['1', '4', '47', '14', '.', 'kitch']) await assert.rejects(find({ room }), /no such room/, room)
  await assert.rejects(find({ room: 'Bath' }), /More than one.*Bath 1.*Bath 2/)
  assert.equal((await place({ room: 'Hall' })).room, 5, 'the whole name wins')
  assert.equal((await place({ room: 114 })).room, 4, 'what is written in it, when no room has this number')
  await assert.rejects(find({ room: 9 }), /no such room.*Kitchen/)
  await assert.rejects(find({ room: '' }), /no such room/)
})

test('a text takes only what can be seen, and says when there is more', async () => {
  const { shown, said } = await find({ text: 'EXIT\n' })
  assert.deepEqual([shown.handles, shown.box], [['D2'], [20.5, 0.5, 20.6, 0.6]])
  assert.match(String(said.note), /2 of 900/)
  await assert.rejects(find({ text: 'none' }), /No visible text/)
  await assert.rejects(find({ text: ' ' }), /Give the text/)
  // Half of an emoji cannot reach the CLI, also when the limit cuts one in two.
  assert.deepEqual((await find({ text: 'EXIT\ud83d' })).shown.handles, ['D2'])
  await assert.rejects(find({ text: '\ude00' }), /Give the text/)
  await assert.rejects(find({ text: `${'x'.repeat(254)}😀` }), /No visible text/)
})

test('an area needs something in it', async () => {
  assert.deepEqual(await place({ box: [10, 9, 0, -1] }), { box: [0, 0, 10, 8], handles: [] })
  assert.deepEqual((await place({ box: [-1e308, -1e308, 1e308, 1e308] })).box, [0, 0, 21, 8], 'never bigger than the drawing')
  await assert.rejects(find({ box: [4, 4, 5, 5] }), /Nothing visible is in this box\.$/)
  await assert.rejects(find({ box: [400, 400, 500, 500] }), /The sheet is at \[0,0,21,8\]/)
  for (const box of [[1, 2, 3], [1, 2, 3, 'x'], [1, 2, 3, null, 5], 'all', {}]) await assert.rejects(find({ box }), /Give the box/)
})

test('exactly one thing at a time', async () => {
  for (const input of [{}, { title: 'x' }, { layer: 'Wall', room: 1 }]) await assert.rejects(find(input), /exactly one/)
})

test('more than the page can select is shown as one area', async () => {
  process.env.MANY = '1'
  const { shown, said } = await find({ layer: 'many' }, await open())
  delete process.env.MANY
  assert.deepEqual([shown.handles, shown.count, shown.box], [[], 4097, [0, 50, 4097, 51]])
  assert.match(String(said.note), /Too many/)
})
