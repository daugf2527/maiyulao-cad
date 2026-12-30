import assert from 'node:assert/strict'
import { mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import { ANTHROPIC } from '../../../shared/chat.ts'
import type { Session } from '../adapter.ts'
import { openDoor } from '../toolDoor.ts'
import { claude } from './run.ts'

/** Tells the real Claude Code a word, goes back to before it, and asks for it. Three short messages of your plan, so only `npm run test:ai` runs it. */
const temp = mkdtempSync(path.join(tmpdir(), 'rewind-'))
const folder = path.join(temp, 'work')
mkdirSync(folder)
after(() => {
  claude.forget(folder)
  rmSync(temp, { recursive: true, force: true })
})

test('Claude Code forgets what came after the place that the person goes back to', { timeout: 120_000 }, async () => {
  const say = async (question: string, session?: Session) => {
    const tools = await openDoor([{ name: 'look', description: 'Says what is in the drawing.', inputSchema: { type: 'object', properties: {} }, run: async () => 'Nothing.' }])
    let answer = ''
    let next: Session | undefined
    const costs: number[] = []
    await claude.answer({
      question, session, instructions: 'You repeat words that the person tells you. Never use a tool.', model: 'haiku', files: [], service: ANTHROPIC, askedUntil: () => 0, search: false,
      folder, secretFile: path.join(temp, 'tools.json'), tools, signal: new AbortController().signal,
      onSearch: () => () => {}, onText: (text) => (answer += text), onCost: (cost) => costs.push(cost), onSession: (named) => (next = named),
    }).finally(tools.close)
    console.log(JSON.stringify({ question, answer, costs, spent: next?.spent }))
    assert.ok(next && next.id !== session?.id)
    return { answer, session: next }
  }
  const first = await say('The first word is HERON. Only say: ok')
  await say('The second word is PELICAN. Only say: ok', first.session)
  const { answer } = await say('Which words did I tell you? List all of them.', first.session)
  assert.match(answer, /HERON/i)
  assert.doesNotMatch(answer, /PELICAN/i)
})
