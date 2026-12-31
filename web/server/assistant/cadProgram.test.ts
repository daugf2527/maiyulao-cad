import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { fileURLToPath } from 'node:url'

const temp = mkdtempSync(path.join(tmpdir(), 'cad-test-'))
process.env.MAIYULAO_CAD_BIN = fileURLToPath(new URL('testing/cad.mjs', import.meta.url))
process.env.STAND_IN_LOG = path.join(temp, 'log')
const { CadProgram, cadProgramsGone, killCadPrograms } = await import('./cadProgram.ts')
after(async () => {
  // A program works in this folder until it is gone, so the folder goes only after it.
  killCadPrograms()
  await cadProgramsGone()
  rmSync(temp, { recursive: true, force: true })
})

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

test('a script that takes too long is over only when its program is gone', async () => {
  const program = new CadProgram(temp, undefined, 1000)
  await program.start()
  const { pid } = program
  assert.ok(pid)
  await assert.rejects(program.run('HANG'), { code: 'TIMEOUT' })
  await program.stopped()
  assert.throws(() => process.kill(pid, 0))
  assert.equal((await program.run('1')).ok, true, 'the next one starts it again')
  await program.stop()
})

test('the real program ends too when a small one started it', { skip: process.platform === 'win32', timeout: 10_000 }, async () => {
  process.env.STAND_IN_WRAPPED = '1'
  const program = new CadProgram(temp)
  await program.start()
  delete process.env.STAND_IN_WRAPPED
  const { cad } = JSON.parse(readFileSync(process.env.STAND_IN_LOG!, 'utf8').trim().split('\n').at(-1)!) as { cad: number }
  assert.notEqual(cad, program.pid)
  const script = assert.rejects(program.run('HANG'))
  await program.stop()
  await script
  const isListed = () => {
    try {
      return process.kill(cad, 0)
    } catch {
      return false
    }
  }
  // The system lists a program for a moment after its end.
  for (let i = 0; i < 100 && isListed(); i++) await new Promise((resolve) => setTimeout(resolve, 20))
  assert.ok(!isListed())
})
