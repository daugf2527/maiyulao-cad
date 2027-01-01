import assert from 'node:assert/strict'
import { test } from 'node:test'
import { colorIn } from './firstLayer.ts'

test('a layer has its colour in any case, as the CLI finds it, and an unknown one is drawn in 7', () => {
  const layers = [{ name: '0', color: 7, hidden: false }, { name: 'Wall', color: 1, hidden: false }, { name: 'Yazı', color: 3, hidden: false }]
  assert.deepEqual(['Wall', 'wall', 'WALL'].map((name) => colorIn(layers, name)), [1, 1, 1])
  assert.equal(colorIn(layers, 'yazı'), 3)
  // AutoCAD keeps YAZI apart from Yazı.
  assert.deepEqual(['YAZI', 'Walls', ''].map((name) => colorIn(layers, name)), [7, 7, 7])
  assert.equal(colorIn([], 'Wall'), 7)
})
