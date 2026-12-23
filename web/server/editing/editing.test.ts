import assert from 'node:assert/strict'
import { test } from 'node:test'
import { CliError } from '../cli/run.ts'
import { toOperations } from './edit.ts'
import { blamed, explain } from './refusal.ts'

const codeFor = (message: string, code = 'INVALID_ARGS') => explain(new CliError(code, message)).code

test('finds the object the CLI complains about', () => {
  const handles = ['1F38', 'A4CEE', '4DCF0', '43']
  assert.deepEqual([...blamed('InvalidArgs: operations[1]: protected reactor 210D (DIMASSOC) on A4CEE', handles)], ['A4CEE'])
  assert.deepEqual([...blamed('LOSSY_WRITE_REFUSED: draw order reference from 0x2DF to 0xA4CEE would be invalidated', handles)], ['A4CEE'])
  const hatch = 'InvalidArgs: associative HATCH 4DCC2 requires co-transforming all 43 boundary handles [4DCC4, 4DCF0]; missing 4DCC4'
  assert.deepEqual([...blamed(hatch, handles)], ['4DCF0'])
  assert.equal(blamed('InvalidArgs: edits of drawings with external references are unsupported', handles).size, 0)
})

test('turns each refusal into a code the page can explain', () => {
  assert.equal(codeFor('InvalidArgs: edits of drawings with external references are unsupported'), 'EDIT_XREF')
  assert.equal(codeFor('draw order reference from 0x6C3A to 0x357F would be invalidated', 'LOSSY_WRITE_REFUSED'), 'EDIT_ORDER')
  assert.equal(codeFor('objects(14), xdata(2)', 'LOSSY_WRITE_REFUSED'), 'EDIT_FILE')
  assert.equal(codeFor('operations[0]: locked layer Walls'), 'EDIT_LOCKED')
  assert.equal(codeFor('something new'), 'INVALID_ARGS')
})

test('writes one operation for each object, with the block name only for blocks', () => {
  const targets = [{ handle_hex: 'A', etype: 'LINE' }, { handle_hex: 'B', etype: 'INSERT', block: '*U4' }]
  assert.deepEqual(toOperations({ op: 'copy', delta: [1, 2] }, targets), [
    { op: 'copy', delta: [1, 2], handle_hex: 'A', etype: 'LINE', id: 'copy0' },
    { op: 'copy', delta: [1, 2], handle_hex: 'B', etype: 'INSERT', block: '*U4', id: 'copy1' },
  ])
  assert.deepEqual(toOperations({ op: 'delete' }, targets.slice(0, 1)), [{ op: 'delete', handle_hex: 'A', etype: 'LINE' }])
})
