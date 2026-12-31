import assert from 'node:assert/strict'
import { test } from 'node:test'
import { CliError, type runCli } from '../cli/run.ts'
import { runEdit } from './runEdit.ts'

const edit = { snapshot_version: 'one', operations: [{ op: 'move', handle_hex: 'A', etype: 'LINE', delta: [1, 0] }] }
const signal = new AbortController().signal
const write = (run: typeof runCli) => runEdit('in.dwg', 'out.dwg', edit, signal, run)

test('moving part of a linked outline must never opt into automatic detachment', async () => {
  const linked = new CliError('INVALID_ARGS', 'associative HATCH B requires co-transforming its boundaries')
  await assert.rejects(write(async (args, options) => {
    assert.deepEqual(args, ['annotate', 'in.dwg', '--edit', '-', '--out=out.dwg'])
    assert.equal(options?.signal, signal)
    if (JSON.parse(options!.input!).allow_lossy === false) throw linked
    return { degraded: true, degraded_reasons: ['association_detached_fallback(1)'] }
  }), (error) => error === linked)
})

const unknown = 'InvalidArgs: edit: unknown field `allow_lossy`, expected one of `snapshot_version`, `operations`, `dry_run`, `assertions`, `expected_changes`'
test('older CLIs have only strict edits and reject the extra field before editing', async () => {
  const requests: object[] = []
  await write(async (_, options) => {
    const request = JSON.parse(options!.input!)
    requests.push(request)
    if ('allow_lossy' in request) throw new CliError('INVALID_ARGS', unknown)
    return { published: true }
  })
  assert.deepEqual(requests, [{ ...edit, allow_lossy: false }, edit])
})

test('a write refusal, an unrelated field or a nested field error never retries', async () => {
  for (const error of [
    new CliError('LOSSY_WRITE_REFUSED', unknown),
    new CliError('INVALID_ARGS', unknown.replace('allow_lossy', 'other')),
    new CliError('INVALID_ARGS', 'operations[0]: ' + unknown),
  ]) {
    let attempts = 0
    await assert.rejects(write(async () => { attempts++; throw error }), (caught) => caught === error)
    assert.equal(attempts, 1)
  }
})

test('a degraded output is never made the next drawing', async () => {
  await assert.rejects(write(async () => ({ degraded: true })), { code: 'LOSSY_WRITE_REFUSED' })
})
