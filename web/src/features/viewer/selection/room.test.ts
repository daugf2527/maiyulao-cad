import assert from 'node:assert/strict'
import test from 'node:test'
import { roomOf } from './focus.ts'
import { roomPath } from './roomPath.ts'
import type { Room } from '../../../lib/types.ts'

test('room highlight includes the holes and every separated part of the net area', () => {
  const room: Room = {
    id: 1, area_m2: null, area_cad: 12, name: null, bbox: [0, 0, 9, 4],
    vertices: [[0, 0], [4, 0], [4, 4], [0, 4]],
    holes: [[[1, 1], [2, 1], [2, 2]]],
  }
  const selected = () => roomPath(roomOf({ kind: 'room', room })!, (p) => p)
  assert.equal(selected(), 'M0,0 4,0 4,4 0,4Z M1,1 2,1 2,2Z')
  room.net_polygons = [
    { points: [[0, 0], [3, 0], [3, 4], [0, 4]], holes: room.holes! },
    { points: [[8, 0], [9, 0], [9, 1]], holes: [] },
  ]
  assert.equal(selected(), 'M0,0 3,0 3,4 0,4Z M1,1 2,1 2,2Z M8,0 9,0 9,1Z')
  assert.equal(roomOf(null), null)
})
