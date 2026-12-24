import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { test } from 'node:test'
import { removeLeftovers } from './workDir.ts'

test('removes only the folders of helpers that no longer run', () => {
  const parent = mkdtempSync(path.join(tmpdir(), 'leftovers-'))
  const { pid: ended } = spawnSync(process.execPath, ['--version'])
  const kept = [`maiyulao-web-${process.pid}-abc`, 'maiyulao-web-notes', `other-${ended}-abc`]
  for (const name of [...kept, `maiyulao-web-${ended}-abc`]) {
    mkdirSync(path.join(parent, name))
    writeFileSync(path.join(parent, name, 'drawing.dwg'), 'x')
  }
  removeLeftovers(parent)
  assert.deepEqual(readdirSync(parent).sort(), kept.sort())
  rmSync(parent, { recursive: true })
})
