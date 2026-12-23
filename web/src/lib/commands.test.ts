import assert from 'node:assert/strict'
import { test } from 'node:test'
import { COMMANDS, findCommand, suggest } from './commands.ts'

test("knows AutoCAD's short names in any case", () => {
  assert.deepEqual(['m', 'CO', 'cp', 'e', 'U', 'di', 'z'].map(findCommand), ['move', 'copy', 'copy', 'erase', 'undo', 'distance', 'zoom'])
  assert.equal(findCommand('MO'), null)
  assert.equal(findCommand(''), null)
})

test('no two commands share a name', () => {
  const names = COMMANDS.flatMap((command) => command.names)
  assert.equal(new Set(names).size, names.length)
})

test('offers the exact name first', () => {
  assert.deepEqual(suggest('u').map((s) => s.id), ['undo'])
  assert.deepEqual(suggest('CO').map((s) => s.name), ['CO'])
  assert.deepEqual(suggest('sa'), [{ id: 'save', name: 'SAVE' }])
  assert.deepEqual(suggest('X'), [])
})
