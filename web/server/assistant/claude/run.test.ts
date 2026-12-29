import assert from 'node:assert/strict'
import fs, { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { syncBuiltinESMExports } from 'node:module'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, mock, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Turn } from '../adapter.ts'
import { openDoor } from '../toolDoor.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'run-test-'))
const LOG = path.join(temp, 'log')
Object.assign(process.env, { STAND_IN_LOG: LOG, MAIYULAO_CLAUDE_BIN: fileURLToPath(new URL('../testing/claude.mjs', import.meta.url)), CLAUDE_CONFIG_DIR: temp })
const { claude } = await import('./run.ts')
const { programsGone } = await import('./program.ts')
// What tidies up after a chat writes into the log until it is gone, so the folder goes only after it.
after(async () => {
  await programsGone()
  rmSync(temp, { recursive: true, force: true })
})

test('a chat can be forgotten also when its folder is deleted at the same time', async () => {
  const tools = await openDoor([])
  const nothing = () => {}
  const turn: Turn = {
    question: 'Hello', files: [], service: 'Anthropic', askedUntil: () => 0, instructions: '', search: false, folder: temp, secretFile: path.join(temp, 'secret'), tools,
    signal: new AbortController().signal, onText: nothing, onCost: nothing, onSearch: () => nothing, onSession: nothing,
  }
  await claude.answer(turn).finally(tools.close)
  mock.method(fs, 'realpathSync', () => {
    throw Object.assign(new Error('ENOENT: no such file or directory'), { code: 'ENOENT' })
  })
  syncBuiltinESMExports()
  assert.doesNotThrow(() => claude.forget(temp))
  mock.restoreAll()
  syncBuiltinESMExports()

  claude.forget(temp)
  const purged = () => existsSync(LOG) && readFileSync(LOG, 'utf8').includes('"purge"')
  for (let i = 0; i < 100 && !purged(); i++) await new Promise((resolve) => setTimeout(resolve, 20))
  assert.ok(purged())
})
