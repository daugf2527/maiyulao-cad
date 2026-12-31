import assert from 'node:assert/strict'
import { test } from 'node:test'
import { isSameName, named, tableKey } from './names.ts'

test('names in a table are the same in any case', () => {
  assert.ok(isSameName('Standard', 'STANDARD') && isSameName('standard', 'Standard') && isSameName('ölçü', 'ÖLÇÜ'))
  assert.deepEqual(named([{ name: 'Plan' }, { name: 'Standard' }], 'STANDARD'), { name: 'Standard' })
})

test('names that only look alike in upper case stay apart, as in AutoCAD', () => {
  // AutoCAD keeps the layers YAZI and Yazı side by side, and ß has no one letter in upper case.
  assert.ok(!isSameName('YAZI', 'Yazı') && !isSameName('STRASSE', 'Straße') && !isSameName('Standard', 'Standard 2'))
  assert.equal(tableKey('Yazı'), 'YAZı')
  assert.equal(tableKey('Straße'), 'STRAßE')
  assert.equal(named([{ name: 'Plan' }], 'Plan '), undefined)
  for (const other of [undefined, null, 7, ['Plan']]) assert.ok(!isSameName('Plan', other), String(other))
})
