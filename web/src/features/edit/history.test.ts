import assert from 'node:assert/strict'
import { test } from 'node:test'
import { canRedo, canUndo, changedSince, currentOf, isInRow, isUnsaved, markSaved, pushVersion, setSteps, startHistory, step } from './history.ts'

const doc = (id: string, bytes = 1) => ({ id, name: 'plan.dwg', bytes })
const open = (...ids: string[]) => ids.slice(1).reduce((h, id) => pushVersion(h, doc(id)).history, startHistory(doc(ids[0]!)))

test('undo and redo step between versions and stop at the ends', () => {
  const history = open('a', 'b', 'c')
  assert.equal(currentOf(step(history, -1)).id, 'b')
  assert.equal(currentOf(step(step(history, -1), 1)).id, 'c')
  assert.equal(canRedo(history), false)
  const first = step(step(step(history, -1), -1), -1)
  assert.deepEqual([currentOf(first).id, canUndo(first), canRedo(first)], ['a', false, true])
})

test('a new edit after an undo drops what was undone', () => {
  const { history, dropped } = pushVersion(step(open('a', 'b', 'c'), -1), doc('d'))
  assert.deepEqual(history.versions.map((v) => v.id), ['a', 'b', 'd'])
  assert.deepEqual(dropped.map((v) => v.id), ['c'])
})

test('old versions go when they use too much disk, but one undo always stays', () => {
  const big = 0.8 * 1024 ** 3
  const { history, dropped } = pushVersion(pushVersion(startHistory(doc('a', big)), doc('b', big)).history, doc('c', big))
  assert.deepEqual([history.versions.map((v) => v.id), dropped.map((v) => v.id)], [['b', 'c'], ['a']])
  assert.equal(history.root, 'a')
  // What is on screen still came from the one that went, but not from one that was undone.
  assert.deepEqual(['a', 'b', 'c', 'd'].map((id) => isInRow(history, id)), [true, true, true, false])
  assert.equal(isInRow(pushVersion(step(open('a', 'b'), -1), doc('c')).history, 'b'), false)
})

test('knows whether the version on screen was saved', () => {
  const history = open('a', 'b')
  assert.equal(isUnsaved(history), true)
  assert.equal(isUnsaved(step(history, -1)), false)
  const saved = markSaved(history, 'b')
  assert.deepEqual([isUnsaved(saved), isUnsaved(step(saved, -1))], [false, true])
})

test('knows what was drawn and what changed since a version', () => {
  const add = (id: string) => ({ ...doc(id), added: [{ op: 'add' as const, layer: id, shapes: [] }] })
  const drawn = ['b', 'c'].reduce((h, id) => pushVersion(h, add(id)).history, startHistory(doc('a')))
  const moved = pushVersion(drawn, { ...doc('d'), gone: ['1F'] }).history
  assert.deepEqual(changedSince(moved, 'a')?.added.map(({ layer }) => layer), ['b', 'c'])
  assert.deepEqual(changedSince(moved, 'a')?.gone, ['1F'])
  assert.deepEqual(changedSince(moved, 'c'), { added: [], gone: ['1F'] })
  // After an undo, a later version says nothing about the one on screen.
  assert.equal(changedSince(step(drawn, -1), 'c'), null)
})

test('an undo also takes back what was set', () => {
  const set = (color: number) => ({ handles: ['1F'], settings: { color } })
  const first = pushVersion(startHistory(doc('a')), { ...doc('b'), set: set(1) }).history
  const second = pushVersion(first, { ...doc('c'), set: set(2) }).history
  assert.deepEqual(setSteps(second), [set(1), set(2)])
  assert.deepEqual(setSteps(step(second, -1)), [set(1)])
})
