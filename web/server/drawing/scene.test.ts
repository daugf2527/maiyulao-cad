import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Box } from '../../shared/types.ts'
import { groupObjects, objectsIn, type CliEntity, type CliInsert } from './scene.ts'

const piece = (handle_hex: string, bbox: Box, path?: string[]): CliEntity => ({
  handle_hex, etype: 'LINE', layer: 'Walls', bbox, points: [[bbox[0], bbox[1]], [bbox[2], bbox[3]]], closed: false,
  text: null, length: 5, area: 0, insert_handle_path: path,
})
const insert = (handle_hex: string, path: string[]): CliInsert => ({
  handle_hex, layer: 'Doors', raw_block_name: '*U4', insert_handle_path: path, bbox: null,
})

test('everything inside a block becomes one object with the name and layer of the block', () => {
  const objects = groupObjects(
    [piece('1', [0, 0, 1, 1]), piece('8', [5, 5, 6, 6], ['A']), piece('9', [7, 7, 9, 9], ['A', 'B'])],
    [insert('A', ['A']), insert('B', ['A', 'B'])],
  )
  assert.deepEqual([...objects.keys()], ['1', 'A'])
  const block = objects.get('A')!
  assert.deepEqual([block.etype, block.block, block.layer, block.parts.length], ['INSERT', '*U4', 'Doors', 2])
  assert.deepEqual(block.bbox, [5, 5, 9, 9])
})

test('an object the CLI sends in several pieces stays one object', () => {
  const objects = groupObjects([piece('1', [0, 0, 1, 1]), piece('1', [2, 0, 3, 1])], [])
  assert.equal(objects.size, 1)
  assert.deepEqual([objects.get('1')!.length, objects.get('1')!.bbox], [10, [0, 0, 3, 1]])
})

test('finds objects by their pieces, not by the empty space between them', () => {
  const objects = groupObjects([piece('8', [0, 0, 1, 1], ['A']), piece('9', [9, 9, 10, 10], ['A'])], [insert('A', ['A'])])
  const scene = { units: null, objects, owners: new Map(), snap: { layers: [], objects: [], edges: [], ends: [] } }
  assert.equal(objectsIn(scene, [4, 4, 5, 5], 9).entities.length, 0)
  assert.equal(objectsIn(scene, [9, 9, 9, 9], 9).entities.length, 1)
  assert.equal(objectsIn(scene, [0, 0, 10, 10], 0).truncated, true)
})
