import assert from 'node:assert/strict'
import { test } from 'node:test'
import { byName, tableKey } from './tableName.ts'

test('a name is found in any case, as the CLI finds it', () => {
  const table = [{ name: 'Standard' }, { name: 'Plan 100' }, { name: 'ölçü' }]
  assert.equal(byName(table, 'STANDARD'), table[0])
  assert.equal(byName(table, 'standard'), table[0])
  assert.equal(byName(table, 'plan 100'), table[1])
  assert.equal(byName(table, 'ÖLÇÜ'), table[2])
  assert.equal(byName(table, 'Plan100'), undefined)
  assert.equal(byName(table, ''), undefined)
  assert.equal(byName(table, undefined), undefined)
  assert.equal(byName(table, 7), undefined)
  assert.equal(byName([], 'Standard'), undefined)
})

test('a letter outside ASCII never becomes an ASCII one, and stays one letter', () => {
  // AutoCAD keeps the layers YAZI and Yazı side by side.
  assert.notEqual(tableKey('Yazı'), tableKey('YAZI'))
  assert.equal(tableKey('ß'), 'ß')
  assert.equal(tableKey('ſ'), 'ſ')
  assert.equal(tableKey('ǆ'), 'Ǆ')
  assert.equal(tableKey('wall 标注 😀'), 'WALL 标注 😀')
})
