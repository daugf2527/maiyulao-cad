import assert from 'node:assert/strict'
import { test } from 'node:test'
import { COMMANDS, findCommand, isOther, suggest } from './commands.ts'

test("knows AutoCAD's short names in any case", () => {
  assert.deepEqual(['m', 'CO', 'cp', 'e', 'U', 'di', 'z', 'mo'].map(findCommand), ['move', 'copy', 'copy', 'erase', 'undo', 'distance', 'zoom', 'properties'])
  assert.equal(findCommand('S'), null)
  assert.equal(findCommand(''), null)
})

test('no two commands share a name', () => {
  const names = COMMANDS.flatMap((command) => command.names)
  assert.equal(new Set(names).size, names.length)
})

test("knows which short names belong to other AutoCAD commands", () => {
  // S is STRETCH, so it must not start SCALE.
  assert.ok(isOther('s') && isOther('B') && !isOther('SC') && !isOther('SCA'))
  for (const { names } of COMMANDS) assert.deepEqual(names.filter(isOther), [])
})

test('offers the exact name first', () => {
  assert.deepEqual(suggest('u').map((s) => s.id), ['undo'])
  assert.deepEqual(suggest('CO').map((s) => s.name), ['CO'])
  assert.deepEqual(suggest('sa'), [{ id: 'save', name: 'SAVE' }])
  assert.deepEqual(suggest('X'), [])
})
