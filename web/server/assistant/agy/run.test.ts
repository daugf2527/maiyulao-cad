import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { test } from 'node:test'
import { ANTIGRAVITY, type DraftResult } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import { agyTest, problemOf, textOf } from './testing.ts'

const { logs, chatAbout, post, request, usedChats, eventsOf } = await agyTest()

const starts = () => logs().filter((entry) => entry.agyStart)
const prompts = () => logs().filter((entry) => entry.agyPrompt).map((entry) => (entry.agyPrompt as { text: string }).text)
const isRunning = (pid: number) => {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

test('runs look, show and draw through the tool call that the real program sends', async () => {
  const { doc, chat, ask } = await chatAbout()
  const line = { type: 'line', layer: 'Wall', from: [0, 0], to: [5, 0] }
  const events = await ask(`USE look \`{}\` USE show \`{"handles":["A1"]}\` USE draw \`${JSON.stringify({ title: 'Wall', code: `d.raw(${JSON.stringify(line)})` })}\``, { draws: true })
  assert.equal(problemOf(events), undefined)
  assert.ok(events.some((e) => e.type === 'step' && e.step.tool === 'look'))
  assert.ok(events.some((e) => e.type === 'step-end' && e.shown?.handles.includes('A1')))
  const draft = events.find((e) => e.type === 'draft')
  assert.ok(draft?.type === 'draft' && draft.steps === 1)
  const kept = (await (await post(`/chats/${chat}/drafts/${draft.draft}`, { doc, last: 1 })).json()) as DraftResult
  assert.deepEqual(kept.steps, [1])
  // The model learns how to call our tools.
  const append = String(logs().findLast((entry) => entry.append)?.append)
  for (const name of ['call_mcp_tool', 'ServerName', '"look"', '"draw"']) assert.ok(append.includes(name), name)
})

test('a follow-up question still has the tools, which agy then offers one by one', async () => {
  const { ask } = await chatAbout()
  assert.match(textOf(await ask('USE look')), /^look:/)
  for (const verb of ['USE', 'ASK_CAD']) {
    const events = await ask(`${verb} look`)
    assert.equal(problemOf(events), undefined)
    assert.match(textOf(events), /^look:/)
  }
  assert.match(textOf(await ask('OTHER_SERVER look')), /^denied:look/)
  const append = String(logs().findLast((entry) => entry.append)?.append)
  assert.ok(append.includes('mcp_cad_'), 'the model is told of both ways')
})

test('a permission request for a tool of ours is allowed, and every other one refused', async () => {
  const { ask } = await chatAbout()
  assert.match(textOf(await ask('ASK_CAD look')), /^look:/)
  for (const name of ['run_command', 'read_file', 'search_web', 'mcp_cad_permit']) {
    const events = await ask(`ASK_BUILTIN ${name}`)
    assert.deepEqual([textOf(events), problemOf(events)], [`builtin:${name}:deny`, undefined])
  }
})

test('a refused try of a built-in tool does not end the answer', async () => {
  const { ask } = await chatAbout()
  const events = await ask('TRY_BUILTIN run_command TRY_BUILTIN invoke_subagent TRY_BUILTIN schedule UNKNOWN nosuch_tool OTHER_SERVER look USE look')
  assert.equal(problemOf(events), undefined)
  assert.match(textOf(events), /builtin:run_command:tried[\s\S]*denied:look\nlook:/)
})

test('a tool that really ran ends the answer', async () => {
  for (const script of ['FORCE_UNSEALED run_command', 'FORCE_UNSEALED cad', 'RAN_AND_FAILED read_file', 'UNFINISHED schedule']) {
    const { ask } = await chatAbout()
    assert.equal(problemOf(await ask(script))?.code, 'AI_NOT_SEALED', script)
  }
})

test('nothing is sent when the hook does not run', async () => {
  process.env.STAND_IN_AGY_NO_HOOKS = '1'
  const { ask } = await chatAbout()
  const events = await ask('SECRET-QUESTION')
  assert.equal(problemOf(events)?.code, 'AI_CHECK_FAILED')
  assert.ok(!prompts().some((text) => text.includes('SECRET-QUESTION')))
})

test('nothing is sent when the program does not take our agent, which has no tools of its own', async () => {
  process.env.STAND_IN_AGY_NO_AGENT = '1'
  const { ask } = await chatAbout()
  const count = prompts().length
  assert.equal(problemOf(await ask('SECRET-QUESTION'))?.code, 'AI_CHECK_FAILED')
  assert.equal(prompts().length, count)
})

test('web search is refused also when the request turns it on, and nobody is asked', async () => {
  const { ask } = await chatAbout()
  const events = await ask('SEARCH door width', { search: true })
  assert.equal(problemOf(events), undefined)
  assert.ok(!events.some((e) => e.type === 'request' || (e.type === 'step' && e.step.tool === 'search')))
  assert.ok(!prompts().at(-1)!.includes('Web search'), 'no word of a switch that Antigravity does not have')
})

test('a PDF is refused before the program starts', async () => {
  const { ask } = await chatAbout()
  const count = starts().length
  const files = [{ name: 'a.pdf', type: 'application/pdf', data: Buffer.from('%PDF-1.4').toString('base64') }]
  assert.equal(problemOf(await ask('What is in this?', { files }))?.code, 'AI_NO_PDF')
  assert.equal(starts().length, count)
})

test('what the program prints on stderr stays in the terminal', async (t) => {
  t.mock.method(console, 'error', () => {})
  const { ask } = await chatAbout()
  const problem = problemOf(await ask('STDERR_SECRET'))
  assert.equal(problem?.code, 'AI_FAILED')
  assert.ok(!problem.message.includes('secret-stderr') && !problem.message.includes('/Users/'))
})

test('what the program started ends with it, also when it ends by itself', { skip: process.platform === 'win32' }, async (t) => {
  t.mock.method(console, 'error', () => {})
  const { ask } = await chatAbout()
  await ask('LEAVE_CHILD')
  const child = logs().findLast((entry) => entry.agyChild)!.agyChild as number
  await new Promise((resolve) => setTimeout(resolve, 200))
  const left = isRunning(child)
  if (left) process.kill(child)
  assert.equal(left, false)
})

test('the program gets only the variables that it needs', async () => {
  Object.assign(process.env, { MY_PRIVATE_TOKEN: 'x', GOOGLE_APPLICATION_CREDENTIALS: '/x', AWS_SECRET_ACCESS_KEY: 'x', GEMINI_API_KEY: 'x', GOOGLE_GEMINI_BASE_URL: 'http://x' })
  try {
    const { ask } = await chatAbout()
    await ask('Hello')
    const names = starts().at(-1)!.env as string[]
    for (const name of ['MY_PRIVATE_TOKEN', 'GOOGLE_APPLICATION_CREDENTIALS', 'AWS_SECRET_ACCESS_KEY', 'GEMINI_API_KEY', 'GOOGLE_GEMINI_BASE_URL']) {
      assert.ok(!names.includes(name), name)
      delete process.env[name]
    }
    assert.ok(names.includes('PATH') && names.includes('HOME'))
  } finally {
    for (const name of ['MY_PRIVATE_TOKEN', 'GOOGLE_APPLICATION_CREDENTIALS', 'AWS_SECRET_ACCESS_KEY', 'GEMINI_API_KEY', 'GOOGLE_GEMINI_BASE_URL']) delete process.env[name]
  }
})

test('a stopped answer ends the program', async () => {
  const { doc } = await chatAbout()
  const stop = new AbortController()
  const count = prompts().length
  const chat = randomUUID()
  usedChats.push(chat)
  const response = await request(`/docs/${doc}/ask`, {
    method: 'POST',
    signal: stop.signal,
    body: JSON.stringify({ chat, turn: randomUUID(), after: [], program: 'agy', service: ANTIGRAVITY, layout: 'Model', selected: [], question: 'HANG' }),
  })
  const text = response.text().catch(() => '')
  while (prompts().length === count) await new Promise((resolve) => setTimeout(resolve, 20))
  const { pid } = starts().at(-1)! as { pid: number }
  stop.abort()
  await text
  while (isRunning(pid)) await new Promise((resolve) => setTimeout(resolve, 20))
})

test('what agy goes on with by itself after a stopped answer never reaches the model', async () => {
  const { doc } = await chatAbout()
  const chat = randomUUID()
  usedChats.push(chat)
  const after: string[] = []
  const send = (question: string, signal?: AbortSignal) => {
    const turn = randomUUID()
    const body = JSON.stringify({ chat, turn, after: [...after], program: 'agy', service: ANTIGRAVITY, layout: 'Model', selected: [], question })
    after.push(turn)
    return request(`/docs/${doc}/ask`, { method: 'POST', body, ...(signal && { signal }) })
  }
  const stop = new AbortController()
  const count = prompts().length
  const text = (await send('HANG', stop.signal)).text().catch(() => '')
  while (prompts().length === count) await new Promise((resolve) => setTimeout(resolve, 20))
  const { pid } = starts().at(-1)! as { pid: number }
  stop.abort()
  await text
  while (isRunning(pid)) await new Promise((resolve) => setTimeout(resolve, 20))

  const events = eventsOf(await (await send('And now?')).text())
  assert.equal(problemOf(events), undefined)
  assert.match(textOf(events), /^agy-reply:/, 'the question itself is answered')
  assert.equal(logs().filter((entry) => entry.agyResumed).length, 0)
})

const sessions = () => logs().filter((entry) => entry.agySession && entry.mcpCount)
const sent = (question: string) => prompts().some((text) => text.includes(question))

test('a copy that fails for another reason than a lost session keeps the memory of the chat', async (t) => {
  t.mock.method(console, 'error', () => {})
  for (const [why, code] of [['quota', 'AI_LIMIT'], ['offline', 'AI_FAILED']] as const) {
    const { ask } = await chatAbout()
    await ask('First')
    const first = sessions().at(-1)!.sessionId
    process.env.STAND_IN_AGY_FORK = why
    assert.equal(problemOf(await ask('Second'))?.code, code)
    delete process.env.STAND_IN_AGY_FORK
    assert.equal(problemOf(await ask('Third')), undefined)
    assert.deepEqual([sessions().at(-1)!.agySession, sessions().at(-1)!.forkedFrom], ['session/fork', first], why)
  }
})

test('a session that agy no longer has is told as lost, and the next question starts again', async () => {
  const { ask } = await chatAbout()
  await ask('First')
  process.env.STAND_IN_AGY_FORK = 'gone'
  assert.equal(problemOf(await ask('Second'))?.code, 'AI_CHAT_LOST')
  delete process.env.STAND_IN_AGY_FORK
  assert.equal(problemOf(await ask('Third')), undefined)
  assert.equal(sessions().at(-1)!.agySession, 'session/new')
})

test('on Auto, the variant that agy has for the model stays', async () => {
  const { ask } = await chatAbout()
  const count = logs().filter((entry) => entry.agyConfig).length
  assert.equal(problemOf(await ask('Hello', { model: 'gemini-4-neon' })), undefined)
  const set = logs().filter((entry) => entry.agyConfig).slice(count).map((entry) => entry.agyConfig as Json)
  assert.deepEqual(set.filter(({ configId }) => configId !== 'mode'), [])
})

test('a model or level that agy refuses ends the answer, and nothing is sent', async () => {
  for (const [refused, more] of [['model', { model: 'claude-sonnet-5-5' }], ['thought_level', { model: 'gemini-4-neon', effort: 'low' }]] as const) {
    process.env.STAND_IN_AGY_REFUSE = refused
    const { ask } = await chatAbout()
    assert.equal(problemOf(await ask(`REFUSED-${refused}`, more))?.code, 'AI_MODEL', refused)
    assert.ok(!sent(`REFUSED-${refused}`))
  }
})

test('a program that crashes while it sets up the session ends the answer, and nothing is sent', async (t) => {
  t.mock.method(console, 'error', () => {})
  process.env.STAND_IN_AGY_CRASH_ON = 'mode'
  const { ask } = await chatAbout()
  assert.equal(problemOf(await ask('CRASHED-QUESTION'))?.code, 'AI_FAILED')
  assert.ok(!sent('CRASHED-QUESTION'))
})

test('only the words for our agent or folder count as not used', async (t) => {
  t.mock.method(console, 'error', () => {})
  process.env.STAND_IN_AGY_LOG_LINE = 'project: resuming conversation has no project ID, falling back to default project'
  assert.equal(problemOf(await (await chatAbout()).ask('Hello')), undefined)
  for (const line of ['Resumed agent "maiyulao-cad" not found, falling back to default', 'Failed to resolve GeminiDir "/x": no, falling back to default']) {
    process.env.STAND_IN_AGY_LOG_LINE = line
    assert.equal(problemOf(await (await chatAbout()).ask('Hello'))?.code, 'AI_CHECK_FAILED', line)
  }
})

test('the working folder is a repository of its own, so agy reads nothing from the folders above', async () => {
  const { ask } = await chatAbout()
  await ask('Hello')
  assert.equal(starts().at(-1)!.isRepo, true)
})

test('a newer version of agy than the checked line gets nothing', async () => {
  process.env.STAND_IN_AGY_VERSION = '1.6.0'
  const { ask } = await chatAbout()
  assert.equal(problemOf(await ask('NEWER-QUESTION'))?.code, 'AI_TOO_NEW')
  assert.ok(!sent('NEWER-QUESTION'))
})

/** A question that makes the stand-in add this as a piece of its own after its reply. */
const thenSay = (piece: string) => `THEN_SAY ${JSON.stringify(piece)}`

test('a failure that agy puts into the answer is shown as a problem, and the words before it stay', async (t) => {
  t.mock.method(console, 'error', () => {})
  for (const [line, code] of [
    ['Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 2h30m0s.', 'AI_LIMIT'],
    ['Verification Required', 'AI_VERIFY'],
    ['There was a network issue connecting to the server, please try again.', 'AI_FAILED'],
    ['agent executor error: generating and executing: Error 400, Message: API key not valid., Status: INVALID_ARGUMENT, Details: [map[]]', 'AI_BAD_KEY'],
    ['UNAVAILABLE (code 503): overloaded', 'AI_FAILED'],
  ] as const) {
    const { ask } = await chatAbout()
    const events = await ask(thenSay(`\n⚠ ${line}\n`))
    assert.equal(problemOf(events)?.code, code, line)
    assert.match(textOf(events), /^agy-reply:/, line)
    assert.doesNotMatch(textOf(events), /⚠/, line)
  }
})

test('a failure that agy put into the answer is shown also when the turn then ends with an error', async () => {
  for (const [line, code] of [
    ['Verification Required', 'AI_VERIFY'],
    ['Individual quota reached. Please upgrade your subscription to increase your limits. Resets in 1h0m0s.', 'AI_LIMIT'],
  ] as const) {
    const { ask } = await chatAbout()
    const events = await ask(`${thenSay(`\n⚠ ${line}\n`)} THEN_FAIL`)
    assert.equal(problemOf(events)?.code, code, line)
  }
})

test('a warning that the model writes stays in the answer', async () => {
  const { ask } = await chatAbout()
  const events = await ask(thenSay('\n⚠ Check the door widths.\n'))
  assert.equal(problemOf(events), undefined)
  assert.match(textOf(events), /⚠ Check the door widths/)
})
