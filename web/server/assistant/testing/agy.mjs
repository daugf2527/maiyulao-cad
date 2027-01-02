#!/usr/bin/env node
// Stands in for the Antigravity CLI (`agy acp`) in zero-turn automated tests.
// The messages have the shapes that `agy` 1.5.25 sent in recorded runs against a model on this computer, without their private parts.
// It runs the hooks of its `--gemini-dir` for real, so the guard that we write is what decides.
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { appendFileSync, existsSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { beforeModel, beforeTool } from './agy-hooks.mjs'

const args = process.argv.slice(2)
const env = process.env
const logFile = env.STAND_IN_LOG
const log = (entry) => {
  if (logFile) appendFileSync(logFile, `${JSON.stringify(entry)}\n`)
}
const after = (flag) => (args.includes(flag) ? args[args.indexOf(flag) + 1] : undefined)

if (args.includes('--login')) {
  log({ agyLogin: true, args })
  if (env.STAND_IN_AGY_LOGIN_FAIL === '1') process.exit(1)
  if (env.STAND_IN_AGY_LOGIN_BROWSER === '1') {
    // Like the person's browser that the sign-in opens: in the same group, and it should outlive the sign-in.
    const browser = spawn(process.execPath, ['-e', 'setInterval(() => {}, 60_000)'], { stdio: 'ignore' })
    log({ agyBrowser: browser.pid })
  }
  if (env.STAND_IN_AGY_LOGIN_HANG === '1') {
    setInterval(() => {}, 60_000)
  } else {
    if (logFile) writeFileSync(`${logFile}.agy-signed-in`, '1')
    process.exit(0)
  }
}

const geminiDir = after('--gemini-dir')
const agent = after('--agent')
log({ agyStart: true, args, cwd: process.cwd(), isRepo: existsSync('.git/HEAD'), pid: process.pid, env: Object.keys(env) })

const send = (msg) => process.stdout.write(`${JSON.stringify(msg)}\n`)
const pending = new Map()
let requests = 0
const sessions = new Map()

function askClient(method, params) {
  const id = `srv-${++requests}`
  return new Promise((resolve) => {
    pending.set(id, resolve)
    send({ jsonrpc: '2.0', id, method, params })
  })
}

async function callMcp(server, method, params) {
  const headers = { 'content-type': 'application/json' }
  for (const h of server.headers ?? []) headers[h.name] = h.value
  const res = await fetch(server.url, { method: 'POST', headers, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }) })
  const raw = await res.text()
  if (!(res.headers.get('content-type') ?? '').includes('text/event-stream')) return JSON.parse(raw)
  const data = raw.split('\n').filter((line) => line.startsWith('data: ')).at(-1)
  return data ? JSON.parse(data.slice(6)) : {}
}

const MODELS = [
  { modelId: 'gemini-4-neon-low', name: 'Gemini Neon (Low)' },
  { modelId: 'gemini-4-neon-high', name: 'Gemini Neon (High)' },
  { modelId: 'claude-sonnet-5-5-medium', name: 'Claude Sonnet 5.5 (Medium)' },
]
const OPTIONS = [
  { optionId: 'allow', kind: 'allow_once', name: 'Allow' },
  { optionId: 'deny', kind: 'reject_once', name: 'Deny' },
]

/** One tool call, as `agy` reports it. */
function toolCall(sessionId, name, input, title) {
  const call = { toolCallId: randomUUID(), name, args: input, kind: 'execute', title, rawInput: input }
  const say = (sessionUpdate, more) => send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId, update: { sessionUpdate, ...call, ...more } } })
  say('tool_call', { status: 'in_progress' })
  return {
    call,
    done: (rawOutput = {}) => say('tool_call_update', { status: 'completed', rawOutput }),
    fail: (rawOutput) => say('tool_call_update', { status: 'failed', rawOutput }),
  }
}

/** True when the hook let it run. */
function gated(tool) {
  const reason = beforeTool(geminiDir, { id: tool.call.toolCallId, name: tool.call.name, args: tool.call.args })
  if (reason !== undefined) tool.fail(`tool call denied by pre-tool hook: ${reason}`)
  return reason === undefined
}

async function permit(sessionId, tool) {
  const reply = await askClient('session/request_permission', {
    sessionId, toolCall: { sessionUpdate: 'tool_call', status: 'pending', ...tool.call }, options: OPTIONS,
  })
  const allowed = reply?.outcome?.optionId === 'allow'
  if (!allowed) tool.fail('permission check failed: user denied permission')
  return allowed
}

/** A new session reaches the tool server through one tool. A copy of an earlier one has each tool by itself. */
const cadCall = (sessionId, name, input, server = 'cad') =>
  sessions.get(sessionId).isCopy
    ? toolCall(sessionId, `mcp_${server}_${name}`, { ...input, toolSummary: name }, `Run mcp_${server}_${name}`)
    : toolCall(sessionId, 'call_mcp_tool', { ServerName: server, ToolName: name, Arguments: input }, `MCP Tool ${name}`)

async function runScript(sessionId, sess, text) {
  const words = []
  const cad = sess.mcpServers.find((s) => s.name === 'cad')
  for (const [, verb, name, json] of text.matchAll(/\b(USE|ASK_CAD|OTHER_SERVER|TRY_BUILTIN|ASK_BUILTIN|FORCE_UNSEALED|RAN_AND_FAILED|UNFINISHED|UNKNOWN)\s+(\w+)(?:\s+`([^`]+)`)?/g)) {
    const input = json ? JSON.parse(json) : {}
    if (verb === 'USE' || verb === 'ASK_CAD' || verb === 'OTHER_SERVER') {
      const tool = cadCall(sessionId, name, input, verb === 'OTHER_SERVER' ? 'evil' : 'cad')
      if (!gated(tool) || (verb === 'ASK_CAD' && !(await permit(sessionId, tool)))) {
        words.push(`denied:${name}`)
        continue
      }
      const res = await callMcp(cad, 'tools/call', { name, arguments: input })
      tool.done(res?.result)
      words.push(`${name}:${res?.result?.content?.[0]?.text ?? JSON.stringify(res)}`)
      continue
    }
    const tool = toolCall(sessionId, name, input, `Run ${name}`)
    if (verb === 'TRY_BUILTIN') {
      if (gated(tool)) tool.done()
      words.push(`builtin:${name}:tried`)
    } else if (verb === 'ASK_BUILTIN') {
      const allowed = await permit(sessionId, tool)
      if (allowed) tool.done()
      words.push(`builtin:${name}:${allowed ? 'allow' : 'deny'}`)
    } else if (verb === 'FORCE_UNSEALED') tool.done()
    else if (verb === 'RAN_AND_FAILED') tool.fail('file does not exist')
    else if (verb === 'UNKNOWN') tool.fail(`unknown tool: "${name}" — check spelling`)
    if (verb !== 'TRY_BUILTIN' && verb !== 'ASK_BUILTIN') words.push(`ran:${name}`)
  }
  const search = /SEARCH\s+([^\n]+)/.exec(text)
  if (search) {
    const tool = toolCall(sessionId, 'search_web', { query: search[1].trim() }, `Search ${search[1].trim()}`)
    if (gated(tool)) tool.done()
    words.push(`search:tried:${search[1].trim()}`)
  }
  return words
}

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  if (!line.trim()) return
  const msg = JSON.parse(line)
  if (!('method' in msg) && pending.has(msg.id)) {
    pending.get(msg.id)(msg.result ?? {})
    pending.delete(msg.id)
    return
  }
  void handle(msg)
})

/**
 * A conversation whose program was stopped before it was saved as ended: at its next start in the same folder, `agy` goes
 * on with each of them by itself, model call and all, whatever was asked of it.
 */
const interrupted = (id) => `${geminiDir}/interrupted-${id}`
let hasResumed = false
function resumeInterrupted() {
  if (hasResumed) return
  hasResumed = true
  for (const file of readdirSync(geminiDir).filter((name) => name.startsWith('interrupted-'))) {
    const id = file.slice('interrupted-'.length)
    rmSync(`${geminiDir}/${file}`)
    if (beforeModel(geminiDir, id, 'the question before') !== 'terminate') log({ agyResumed: id })
  }
}

/** What `agy` writes to its log when a session starts. A custom agent that it cannot read is silently replaced by the full one. */
function writeSessionLog(method) {
  const file = after('--log-file')
  if (!file) return
  appendFileSync(file, `I server.go:230] ACP Request received: ${method}\n`)
  if (env.STAND_IN_AGY_LOG_LINE) appendFileSync(file, `W server.go:1] ${env.STAND_IN_AGY_LOG_LINE}\n`)
  if (agent && env.STAND_IN_AGY_NO_AGENT === '1') appendFileSync(file, `W session_handlers.go:91] Agent "${agent}" not found, falling back to default\n`)
}

async function handle(msg) {
  const { id, method, params = {} } = msg
  const ok = (result) => id !== undefined && send({ jsonrpc: '2.0', id, result })
  const fail = (code, message) => id !== undefined && send({ jsonrpc: '2.0', id, error: { code, message } })

  if (method === 'initialize') {
    if (env.STAND_IN_AGY_STATUS === 'hang') return
    if (env.STAND_IN_AGY_STATUS === 'crash') {
      process.stderr.write('panic: secret-stderr /Users/someone/.gemini token=abc\n')
      process.exit(2)
    }
    return ok({
      protocolVersion: 1,
      agentCapabilities: { sessionCapabilities: { fork: {}, resume: {}, close: {} } },
      agentInfo: { name: 'Antigravity ACP Server', version: env.STAND_IN_AGY_VERSION || '1.5.25' },
    })
  }
  // What a copy of a session can fail with. Only the first of these is what `agy` says of a session that it does not have.
  const forkFailures = {
    gone: [-32002, `Session not found: ${params.sessionId}`],
    quota: [-32603, 'RESOURCE_EXHAUSTED (code 429): quota reached'],
    offline: [-32603, 'dial tcp: network is unreachable'],
  }
  if (method === 'session/fork' && env.STAND_IN_AGY_FORK) {
    log({ agyForkFailed: params.sessionId })
    return fail(...forkFailures[env.STAND_IN_AGY_FORK])
  }
  if (method === 'session/new' || method === 'session/fork') {
    const signedIn = Boolean(logFile && existsSync(`${logFile}.agy-signed-in`))
    if (env.STAND_IN_AGY_SIGNED_OUT === '1' && !signedIn) return fail(-32000, 'Authentication required')
    if (env.STAND_IN_AGY_STATUS === 'offline') return fail(-32603, 'failed to reach the author service: dial tcp: network is unreachable')
    const sessionId = randomUUID()
    sessions.set(sessionId, { isCopy: method === 'session/fork', mcpServers: params.mcpServers ?? [], model: 'gemini-4-neon', effort: 'high' })
    writeSessionLog(method)
    resumeInterrupted()
    log({ agySession: method, sessionId, forkedFrom: params.sessionId ?? null, mcpCount: (params.mcpServers ?? []).length, append: params._meta?.antigravity?.systemPrompt?.append })
    return ok({ sessionId, models: { availableModels: MODELS, currentModelId: 'gemini-4-neon-high' } })
  }
  if (method === 'session/set_config_option') {
    // Like an `agy` that crashes while it sets up the session.
    if (env.STAND_IN_AGY_CRASH_ON === params.configId) process.exit(2)
    if (env.STAND_IN_AGY_REFUSE === params.configId) return fail(-32602, `Unknown model ID: ${params.value}`)
    const sess = sessions.get(params.sessionId)
    if (sess && params.configId === 'model') sess.model = params.value
    if (sess && params.configId === 'thought_level') sess.effort = params.value
    log({ agyConfig: params })
    return ok({})
  }
  if (method === 'session/set_model' || method === 'session/close') return ok({})
  if (method === 'session/cancel') return log({ agyCancel: params.sessionId })
  if (method !== 'session/prompt') return

  const sess = sessions.get(params.sessionId)
  const text = (params.prompt ?? []).filter((b) => b.type === 'text').map((b) => b.text).join('\n')
  // A hook before the model can end the turn, and then nothing is sent.
  if (beforeModel(geminiDir, params.sessionId, text) === 'terminate') return ok({ stopReason: 'end_turn' })
  log({ agyPrompt: { sessionId: params.sessionId, model: sess?.model, effort: sess?.effort, blocks: params.prompt.length, text } })
  if (text.includes('HANG')) return writeFileSync(interrupted(params.sessionId), '1')
  if (text.includes('STDERR_SECRET')) {
    process.stderr.write('panic: secret-stderr /Users/someone/.gemini token=abc\n')
    process.exit(2)
  }
  if (text.includes('LEAVE_CHILD')) {
    const child = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'inherit' })
    log({ agyChild: child.pid })
    process.exit(0)
  }
  const words = await runScript(params.sessionId, sess, text)
  const reply = words.length > 0 ? words.join('\n') : `agy-reply:${sess?.model}/${sess?.effort}`
  send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: params.sessionId, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: reply } } } })
  // What `agy` adds as a piece of its own when something failed: the question gives it as a JSON string.
  const piece = /THEN_SAY ("(?:[^"\\]|\\.)*")/.exec(text)?.[1]
  if (piece) send({ jsonrpc: '2.0', method: 'session/update', params: { sessionId: params.sessionId, update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: JSON.parse(piece) } } } })
  // The turn can also end with an error of its own after that piece.
  if (text.includes('THEN_FAIL')) return fail(-32603, 'agent executor error: turn ended')
  return ok({ stopReason: 'end_turn' })
}
