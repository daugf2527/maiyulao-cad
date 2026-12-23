import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { Vec } from '../../../../shared/types.ts'
import { contains } from '../../../lib/box.ts'
import type { Entity } from '../../../lib/types.ts'
import { touches } from './hitTest.ts'

test('a crossing box takes lines it touches, not lines that only surround it', () => {
  const shape = (points: Vec[], etype = 'LWPOLYLINE', closed = true): Entity => ({
    handle_hex: '1', etype, layer: '0', bbox: [0, 0, 10, 10], text: null, length: 40, area: 0, closed, points,
  })
  const square = shape([[0, 0], [10, 0], [10, 10], [0, 10]])
  assert.equal(touches([4, 4, 6, 6], square), false)
  assert.equal(touches([9, 4, 12, 6], square), true)
  assert.equal(touches([-1, 4, 1, 6], square), true, 'the closing side counts')
  assert.equal(touches([4, 5, 6, 7], shape([[0, 0], [10, 10]], 'LINE', false)), true)
  assert.equal(touches([8, 0, 10, 2], shape([[0, 0], [10, 10]], 'LINE', false)), false)
  assert.equal(touches([4, 4, 6, 6], shape([[0, 0], [10, 10]], 'MTEXT')), true, 'text is picked by its area')
  assert.equal(contains([0, 0, 5, 5], [1, 1, 5, 5]), true)
  assert.equal(contains([0, 0, 5, 5], [1, 1, 6, 5]), false)
})
