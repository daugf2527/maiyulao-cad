import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { fileURLToPath } from 'node:url'

const temp = mkdtempSync(path.join(tmpdir(), 'cad-test-'))
process.env.MAIYULAO_CAD_BIN = fileURLToPath(new URL('testing/cad.mjs', import.meta.url))
process.env.STAND_IN_LOG = path.join(temp, 'log')
const { CadProgram } = await import('./cadProgram.ts')
after(() => rmSync(temp, { recursive: true, force: true }))

test('stays awake between questions, rests when nobody asks, and starts again', async () => {
  const program = new CadProgram(temp, 200)
  await program.run('1')
  const { pid } = program
  assert.ok(pid)
  for (let i = 0; i < 4; i++) {
    await new Promise((resolve) => setTimeout(resolve, 100))
    await program.run('2')
    assert.equal(program.pid, pid)
  }
  await new Promise((resolve) => setTimeout(resolve, 400))
  assert.equal(program.pid, undefined)
  assert.throws(() => process.kill(pid, 0))
  assert.equal((await program.run('3')).ok, true)
  assert.notEqual(program.pid, pid)
  program.stop()
})

test('a program that stops tells everyone who waits', async () => {
  const program = new CadProgram(temp)
  const waiting = [program.run('HANG'), program.run('HANG')]
  const all = Promise.allSettled(waiting)
  await program.start()
  await new Promise((resolve) => setTimeout(resolve, 50))
  program.stop()
  assert.deepEqual((await all).map(({ status }) => status), ['rejected', 'rejected'])
})
