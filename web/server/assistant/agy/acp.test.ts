import assert from 'node:assert/strict'
import { once } from 'node:events'
import { tmpdir } from 'node:os'
import { test } from 'node:test'
import { AcpClient } from './acp.ts'
import { startAgyProgram } from './program.ts'

const start = (code: string) => startAgyProgram(process.execPath, ['-e', code], { cwd: tmpdir(), env: { PATH: process.env.PATH ?? '' } })
/** Settled within this, or `pending`. */
const within = (promise: Promise<unknown>, ms = 1000) =>
  Promise.race([promise.then(() => 'resolved', (error: Error) => error.message), new Promise((resolve) => setTimeout(resolve, ms, 'pending'))])

test('a request after the program exited fails at once, also without a timeout', async () => {
  const child = start('process.stderr.write("gone for good"); process.exit(3)')
  const client = new AcpClient(child)
  await once(child, 'exit')
  // Its last words, unless the exit is heard before them.
  const gone = /gone for good|exited \(3\)|closed stdout/
  assert.match(String(await within(client.rpc('session/prompt', {}))), gone)
  assert.match(String(await within(client.rpc('session/set_config_option', {}, 20_000))), gone)
  await client.close()
})

test('a request that waits when the program exits fails', async () => {
  const child = start('process.stdin.once("data", () => process.exit(4)); setInterval(() => {}, 1000)')
  const client = new AcpClient(child)
  // Its end is told by whichever comes first: the exit or the end of its output.
  assert.match(String(await within(client.rpc('session/prompt', {}), 5000)), /exited \(4\)|closed stdout/)
  await client.close()
})

test('closing fails a request that still waits, also for a program that never answers', async () => {
  const child = start('setInterval(() => {}, 1000)')
  const client = new AcpClient(child)
  const waiting = within(client.rpc('session/prompt', {}), 5000)
  await client.close()
  assert.notEqual(await waiting, 'pending')
  assert.equal(await within(client.rpc('session/prompt', {})), 'ACP client is closed')
})
