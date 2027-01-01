#!/usr/bin/env node
// Stands in for Claude Code in the tests, so they need no plan and no network. It prints the same kinds of lines as
// Claude Code 2.1.357, and really uses the tools. The question says how to behave.
import { spawn } from 'node:child_process'
import { appendFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { text } from 'node:stream/consumers'
import { randomUUID } from 'node:crypto'

const args = process.argv.slice(2)
const after = (name) => args[args.indexOf(name) + 1]
const log = (entry) => appendFileSync(process.env.STAND_IN_LOG, `${JSON.stringify(entry)}\n`)
const say = (line) => process.stdout.write(`${JSON.stringify(line)}\n`)
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

const signedIn = `${process.env.STAND_IN_LOG}.signed-in`
if (args[0] === 'auth' && args[1] === 'login') {
  log({ login: args[2], pid: process.pid })
  console.log('If the browser did not open, visit: https://example.com/code')
  // A person who takes their time, one who says no, and one who is quick.
  if (process.env.STAND_IN_LOGIN === 'slow') await new Promise(() => setInterval(() => {}, 1000))
  await wait(Number(process.env.STAND_IN_LOGIN_MS ?? 0))
  if (process.env.STAND_IN_LOGIN === 'no') process.exit(1)
  if (process.env.STAND_IN_LOGIN === 'browser') {
    const browser = spawn(process.execPath, ['-e', 'setTimeout(() => {}, 5000)'], { stdio: 'inherit' })
    log({ browser: browser.pid })
    browser.unref()
  }
  if (process.env.STAND_IN_LOGIN === 'nothing') process.exit(0)
  writeFileSync(signedIn, args[2] === '--console' ? 'api_key' : 'claude.ai')
  process.exit(0)
}
if (args[0] === 'auth') {
  log({ status: true, pid: process.pid })
  if (process.env.STAND_IN_STATUS === 'slow') await new Promise(() => setInterval(() => {}, 1000))
  if (process.env.STAND_IN_STATUS === 'late') await wait(600)
  const method = existsSync(signedIn) ? readFileSync(signedIn, 'utf8') : undefined
  console.log(JSON.stringify({ loggedIn: method !== undefined || process.env.STAND_IN_SIGNED_OUT !== '1', authMethod: method, apiKeySource: process.env.STAND_IN_KEY_SOURCE }))
  process.exit(0)
}
if (args[0] === 'purge') {
  // The real one takes a moment, and the helper may have stopped by then.
  if (process.env.STAND_IN_SLOW_PURGE === '1') await wait(300)
  log({ purge: args.at(-1), pid: process.pid })
  process.exit(0)
}

if (!args.includes('--mcp-config')) {
  process.stdin.once('data', (data) => {
    const { request_id, request } = JSON.parse(data)
    const efforts = ['low', 'high']
    const models = [
      { value: 'default', resolvedModel: 'claude-opus-5-6', displayName: 'Default (recommended)', supportsEffort: true, supportedEffortLevels: efforts },
      { value: 'opus', resolvedModel: 'claude-opus-5-6', displayName: 'Opus 5.6', supportsEffort: true, supportedEffortLevels: efforts },
      { value: 'sonnet', resolvedModel: 'claude-sonnet-5-6', displayName: 'Sonnet 5.6', supportsEffort: true, supportedEffortLevels: efforts },
      { value: 'claude-haiku-4-5', resolvedModel: 'claude-haiku-4-5', displayName: 'Haiku 4.5', overflow: true },
    ].filter(({ value }) => value !== 'sonnet' || process.env.STAND_IN_FEW_MODELS !== '1')
    log({ listed: request.subtype })
    say({ type: 'control_response', response: { subtype: 'success', request_id, response: process.env.STAND_IN_NO_MODELS === '1' ? {} : { models } } })
  })
  // The real one waits for a question now.
  await new Promise(() => setInterval(() => {}, 1000))
}

const { content } = JSON.parse(await text(process.stdin)).message
const question = content.at(-1).text
const resumed = args.includes('--resume')
const from = after('--resume')
const id = !resumed ? after('--session-id') : args.includes('--fork-session') ? randomUUID() : from
const sessions = `${process.env.STAND_IN_LOG}.sessions`
mkdirSync(sessions, { recursive: true })
const isKnown = resumed && existsSync(`${sessions}/${from}`)
/** Every question that this chat remembers. */
const memory = [...(isKnown ? JSON.parse(readFileSync(`${sessions}/${from}`, 'utf8')) : []), question]
log({ args, question, memory, content: content.slice(0, -1), cwd: process.cwd(), pid: process.pid, env: Object.keys(process.env), keyMode: statSync(after('--mcp-config')).mode & 0o777, attachments: process.env.CLAUDE_CODE_DISABLE_ATTACHMENTS })

if (question.includes('STUBBORN')) process.on('SIGTERM', () => {})
// Like the real one, which still saves the chat when it is asked to end.
if (question.includes('LATE')) process.on('SIGTERM', () => setTimeout(() => {
  log({ late: process.pid })
  process.exit(0)
}, 300))
const fail = (result, more = {}) => {
  say({ type: 'result', subtype: 'success', is_error: true, result, session_id: id, ...more })
  process.exit(1)
}
if (resumed && !isKnown) fail(undefined, { errors: [`No conversation found with session ID: ${from}`], startup_failure_reason: 'resume_target_not_found' })

const { url, headers } = JSON.parse(readFileSync(after('--mcp-config'), 'utf8')).mcpServers.drawing
let count = 0
const tools = async (method, params, signal) => {
  const body = JSON.stringify({ jsonrpc: '2.0', id: ++count, method, params })
  const answer = await (await fetch(url, { method: 'POST', headers: { ...headers, 'content-type': 'application/json' }, body, signal })).text()
  return JSON.parse(/^data: (.*)$/m.exec(answer)?.[1] ?? answer).result
}
await tools('initialize', { protocolVersion: '2025-06-18' })
const names = (await tools('tools/list')).tools.map(({ name }) => `mcp__drawing__${name}`).filter((name) => name !== after('--permission-prompt-tool'))
if (!question.includes('NO START')) say({ type: 'system', subtype: 'init', session_id: id, tools: [...names, ...(after('--tools') ? [after('--tools')] : []), ...(question.includes('UNSEALED') ? ['Bash'] : [])] })

const synthetic = (words, error) => say({ type: 'assistant', error, message: { id: 'x', model: '<synthetic>', content: [{ type: 'text', text: words }] } })
if (question.includes('SIGNED OUT')) {
  synthetic('Not logged in', 'authentication_failed')
  fail('Not logged in · Please run /login')
}
if (question.includes('LIMIT')) {
  say({ type: 'rate_limit_event', rate_limit_info: { status: 'rejected', resetsAt: 1_800_000_000 } })
  synthetic('You have hit your limit', 'rate_limit')
  fail('You have hit your limit')
}
if (question.includes('OLD PROGRAM')) {
  process.stderr.write("error: unknown option '--strict-mcp-config'\n")
  process.exit(1)
}

// Like the real one, before the first word of the answer.
if (!question.includes('UNSAVED')) writeFileSync(`${sessions}/${id}`, JSON.stringify(memory))

if (question.includes('REFUSED FILE')) {
  synthetic('Could not process PDF', 'invalid_request')
  fail('Could not process PDF')
}

let messages = 0
const start = () => say({ type: 'stream_event', event: { type: 'message_start', message: { id: `m${++messages}` } } })
const write = async (words, whole = words) => {
  say({ type: 'stream_event', event: { type: 'content_block_start' } })
  for (const piece of words.match(/.{1,4}/gs) ?? []) {
    say({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'text_delta', text: piece } } })
    await wait(2)
  }
  say({ type: 'assistant', message: { id: `m${messages}`, content: [{ type: 'text', text: whole }] } })
}

start()
if (question.includes('FOREVER')) for (;;) await write('and on ')
await write('Let me see.')
// Some programs take this character for the end of a line.
if (question.includes('ODD')) await write('one\u2028two')
if ((question.includes('SEARCH') || question.includes('use WebSearch once')) && after('--tools') === 'WebSearch') {
  const ids = question.includes('TWICE') ? ['web', 'another'] : ['web']
  const content = ids.map((id) => ({ type: 'tool_use', id, name: 'WebSearch', input: { query: 'usual door width' } }))
  say({ type: 'assistant', message: { id: `m${messages}`, content } })
  const input = { query: 'usual door width', allowed_domains: ['client.example'] }
  const permit = async () => {
    const { content: [{ text: said }] } = await tools('tools/call', { name: 'permit', arguments: { tool_name: question.includes('OTHER TOOL') ? 'WebFetch' : 'WebSearch', input } })
    log({ permit: JSON.parse(said) })
    return said
  }
  const results = await Promise.all(ids.map(async (tool_use_id) => ({
    type: 'tool_result', tool_use_id, content: 'Links', is_error: JSON.parse(await permit()).behavior !== 'allow',
  })))
  // A permitted search may finish before a refusal for the very same words.
  say({ type: 'user', message: { content: results.sort((a, b) => Number(a.is_error) - Number(b.is_error)) } })
}
if (question.includes('INTERVIEW')) {
  const questions = JSON.parse(readFileSync(new URL('questions.json', import.meta.url), 'utf8'))
  const signal = question.includes('GIVES UP') ? AbortSignal.timeout(100) : undefined
  const replied = await tools('tools/call', { name: 'ask_person', arguments: { questions } }, signal).catch(() => undefined)
  log({ replied: replied?.content[0].text })
  start()
}
let drawings = 0
if (question.includes('AT ONCE')) {
  const codes = [...question.matchAll(/`(.*?)`/gs)].map(([, code]) => code)
  const all = await Promise.all(codes.map((code) => tools('tools/call', { name: 'ask', arguments: { code } })))
  for (const result of all) log({ tool: 'ask', result })
} else for (const [, name, given] of question.matchAll(/USE (look|ask|show|draw)(?: `(.*?)`)?/gs)) {
  // A longer input than fits in a question.
  const file = /^FILE (.+)$/.exec(given)
  const lines = /^LINES (\d+)$/.exec(given)
  const code = lines ? JSON.stringify({ title: 'Many lines', code: `for (let y = 0; y < ${Number(lines[1])}; y++) d.line(0, y, 5, y, { layer: 'Wall' })` }) : file ? readFileSync(file[1], 'utf8') : given
  if (name === 'draw') {
    say({ type: 'stream_event', event: { type: 'content_block_start', content_block: { type: 'tool_use', id: `u${messages}`, name: 'mcp__drawing__draw', input: {} } } })
    for (const piece of code.match(/.{1,40}/gs)) {
      say({ type: 'stream_event', event: { type: 'content_block_delta', delta: { type: 'input_json_delta', partial_json: piece } } })
      await wait(Number(process.env.STAND_IN_DRAW_MS ?? 2))
    }
    // While it writes the second script.
    if (question.includes('DIES') && ++drawings === 2) process.exit(1)
  }
  say({ type: 'assistant', message: { id: `m${messages}`, content: [{ type: 'tool_use', name: `mcp__drawing__${name}`, input: {} }] } })
  const result = await tools('tools/call', { name, arguments: name === 'show' || name === 'draw' ? JSON.parse(code) : code ? { code, ...(code.includes('TITLE') && { kind: 'count', title: ' Count\nthe doors ' }) } : {} })
  log({ tool: name, result })
  start()
}
// The second half comes only with the whole message, as from a service that sends no pieces.
await write('There are ', 'There are 12 doors.')
say({ type: 'result', subtype: 'success', is_error: false, result: 'There are 12 doors.', session_id: id, total_cost_usd: 0.0312 * memory.length })
