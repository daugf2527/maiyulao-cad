import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { test } from 'node:test'
import { CliError } from '../cli/run.ts'
import { withoutPaths } from './withoutPaths.ts'

test('a folder is hidden in every form, also with the backslashes of Windows', { skip: process.platform === 'win32' }, async () => {
  const temp = mkdtempSync(path.join(tmpdir(), 'paths-'))
  const folder = path.join(temp, 'C\\Users\\someone')
  const inner = path.join(folder, 'chat')
  mkdirSync(inner, { recursive: true })
  const said = (text: string) => withoutPaths({ name: 'ask', description: '', inputSchema: {}, run: async () => text }, inner, folder).run({}, new AbortController().signal)
  const once = JSON.stringify({ file: `${inner}/a.dwg`, other: `${folder}/b.dwg` })
  assert.deepEqual(JSON.parse(await said(once)), { file: './a.dwg', other: './b.dwg' })
  assert.ok(!(await said(JSON.stringify({ inside: once }))).includes('someone'))
  const wrong = withoutPaths({ name: 'ask', description: '', inputSchema: {}, run: async () => { throw new CliError('X', `No ${folder}/c`) } }, inner, folder)
  await assert.rejects(wrong.run({}, new AbortController().signal), { code: 'X', message: 'No ./c' })
  rmSync(temp, { recursive: true })
})
