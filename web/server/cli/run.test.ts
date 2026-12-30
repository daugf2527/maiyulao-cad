import assert from 'node:assert/strict'
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'

const temp = mkdtempSync(path.join(tmpdir(), 'cli-run-'))
after(() => rmSync(temp, { recursive: true, force: true }))
/** Answers without reading its input, or waits and never reads it. */
const program = path.join(temp, 'cad.mjs')
writeFileSync(program, `#!${process.execPath}
if (process.argv[2] === 'wait') setInterval(() => {}, 1000)
else {
  process.stdout.write(JSON.stringify(process.argv[2] === 'refuse' ? { ok: false, error_code: 'INVALID_ARGS', message: 'No.' } : { ok: true }))
  process.exitCode = process.argv[2] === 'refuse' ? 2 : 0
}
`)
chmodSync(program, 0o755)
process.env.MAIYULAO_CAD_BIN = program
const { runCli } = await import('./run.ts')

/** Far more than a pipe holds, so a part of it is still on its way when the program ends. */
const input = 'x'.repeat(8 * 1024 * 1024)

test('a program that ends before it has read its input says why, and the helper goes on', async () => {
  await assert.rejects(runCli(['refuse'], { input }), { code: 'INVALID_ARGS', message: 'No.' })
  assert.equal((await runCli(['answer'], { input })).ok, true)
})

test('an edit can be stopped while its input is still on its way', async () => {
  const stop = new AbortController()
  const running = runCli(['wait'], { input, signal: stop.signal })
  setTimeout(() => stop.abort(), 100)
  await assert.rejects(running, { code: 'CANCELLED' })
})
