import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, test } from 'node:test'
import type { Json } from '../../cli/run.ts'
import { permissionReply, toolWatch } from './calls.ts'
import { cleanAgyEnv } from './env.ts'
import { isSignedOut, isTooNew, isTooOld, problemOf, said } from './errors.ts'
import { prepareAgySandbox, sandboxFiles, writeServer } from './isolate.ts'

const temp = mkdtempSync(path.join(tmpdir(), 'agy sandbox’s '))
after(() => rmSync(temp, { recursive: true, force: true }))
const ALLOWED = ['look', 'draw'] as const
const call = (name: string, input: Json) => ({ toolCallId: '1', name, rawInput: input })
const ours = call('call_mcp_tool', { ServerName: 'cad', ToolName: 'look', Arguments: {} })
/** The same tool in a copy of an earlier session. */
const oneByOne = call('mcp_cad_look', { toolSummary: 'Look' })
/** Names that are only near to ours. */
const others = [
  call('mcp_cad_permit', {}), call('mcp_cad_look_all', {}), call('mcp_evil_look', {}), call('cad/look', {}), call('run_command', { ServerName: 'cad', ToolName: 'look' }),
  call('call_mcp_tool', { ServerName: 'cad2', ToolName: 'look' }), call('call_mcp_tool', { ServerName: 'cad', ToolName: 'look_all' }),
  call('call_mcp_tool', { ServerName: 'cad', ToolName: 'permit' }), call('search_web', { query: 'doors' }),
]

test('the agent has no tools of its own, and the settings refuse the rest', async () => {
  const sandbox = path.join(temp, 'gemini')
  await prepareAgySandbox(sandbox, ALLOWED, 'WORD')
  const files = sandboxFiles(sandbox)
  const agent = readFileSync(files.agent, 'utf8')
  for (const line of ['tools: []', 'excludeDefaultComponents: true', 'mainAgent: true', 'mcpServers:\n  - name: cad']) assert.ok(agent.includes(line), line)
  const settings = JSON.parse(readFileSync(files.settings, 'utf8')) as Json
  assert.equal(settings.toolPermission, 'strict')
  assert.equal(settings.allowNonWorkspaceAccess, false)
  assert.deepEqual((settings.permissions as Json).allow, ['mcp(cad/*)'])
  for (const rule of ['command(*)', 'unsandboxed(*)', 'read_file(*)', 'write_file(*)', 'read_url(*)', 'download_url(*)']) assert.ok(((settings.permissions as Json).deny as string[]).includes(rule))
})

test('a tool may wait for a person for longer than the three minutes of agy, and the key is for the owner only', async () => {
  const sandbox = path.join(temp, 'waiting')
  await prepareAgySandbox(sandbox, ALLOWED, 'WORD')
  await writeServer(sandbox, { url: 'http://127.0.0.1:1/x', key: 'KEY' })
  const file = sandboxFiles(sandbox).servers
  const { mcpServers } = JSON.parse(readFileSync(file, 'utf8')) as { mcpServers: Record<string, Json> }
  assert.deepEqual(Object.keys(mcpServers), ['cad'])
  assert.ok(Number(mcpServers.cad!.timeoutSeconds) >= 60 * 60)
  if (process.platform !== 'win32') assert.equal(statSync(file).mode & 0o777, 0o600)
})

test('the hook command runs as agy runs it, and lets only our tools through', async () => {
  const sandbox = path.join(temp, 'hooked')
  await prepareAgySandbox(sandbox, ALLOWED, 'WORD')
  const files = sandboxFiles(sandbox)
  const hooks = (JSON.parse(readFileSync(files.hooks, 'utf8')) as Record<string, Record<string, Json[]>>)['maiyulao-cad-seal']!
  const run = (command: unknown, input: unknown) => {
    const done = spawnSync(String(command), { shell: true, cwd: path.dirname(files.hooks), input: JSON.stringify(input), encoding: 'utf8' })
    assert.equal(done.status, 0, done.stderr)
    return JSON.parse(done.stdout) as Json
  }
  const tool = ((hooks.PreToolUse![0]!.hooks as Json[])[0]!).command
  const decide = ({ name, rawInput }: Json) => run(tool, { toolCall: { name, args: rawInput } }).decision
  assert.equal(decide(ours), 'allow')
  assert.equal(decide(oneByOne), 'allow')
  for (const one of others) assert.equal(decide(one), 'deny', JSON.stringify(one))
  assert.equal(run(tool, 'nonsense').decision, 'deny')

  const model = hooks.PreInvocation![0]!.command
  // Until the question of the person is about to go out, no call of the model does.
  const stopped = { terminationBehavior: 'terminate' }
  assert.deepEqual(run(model, { conversationId: 'ours', lastUserInput: 'a question' }), stopped)
  writeFileSync(files.open, 'ours')
  assert.deepEqual(run(model, { conversationId: 'ours', lastUserInput: 'a question' }), {})
  for (const other of [{ conversationId: 'an older one', lastUserInput: 'a question' }, { lastUserInput: 'a question' }]) assert.deepEqual(run(model, other), stopped)
  assert.ok(!existsSync(files.checked))
  assert.deepEqual(run(model, { lastUserInput: 'WORD' }), { terminationBehavior: 'terminate' })
  assert.ok(existsSync(files.checked))
  await prepareAgySandbox(sandbox, ALLOWED, 'NEXT')
  assert.ok(!existsSync(files.checked), 'the check of an earlier answer does not count')
  assert.ok(!existsSync(files.open), 'and neither does its session')
})

test('a permission is only given to our tools, once', () => {
  const options = [{ optionId: 'a', kind: 'allow_always' }, { optionId: 'o', kind: 'allow_once' }, { optionId: 'd', kind: 'reject_once' }]
  const reply = (toolCall: Json) => permissionReply({ toolCall, options }, ALLOWED).outcome
  for (const one of [ours, oneByOne]) assert.deepEqual(reply(one), { outcome: 'selected', optionId: 'o' })
  for (const one of others) assert.deepEqual(reply(one), { outcome: 'selected', optionId: 'd' })
  assert.deepEqual(permissionReply({ toolCall: ours, options: [options[0]!] }, ALLOWED).outcome, { outcome: 'cancelled' })
})

test('a call that is not ours counts as run unless agy says that it did not run', () => {
  const builtin = call('run_command', { CommandLine: 'x' })
  for (const output of ['tool call denied by pre-tool hook: no', 'permission check failed for mcp "cad/look": user denied', 'unknown tool: "x"', 'invalid arguments:\n- x']) {
    const watch = toolWatch(ALLOWED)
    assert.equal(watch.see({ ...builtin, status: 'in_progress' }), undefined)
    assert.equal(watch.see({ ...builtin, status: 'failed', rawOutput: output }), undefined, output)
    assert.equal(watch.unfinished(), undefined)
  }
  for (const end of [{ status: 'completed' }, { status: 'failed', rawOutput: 'file does not exist' }, { status: 'failed' }]) {
    assert.equal(toolWatch(ALLOWED).see({ ...builtin, ...end }), 'run_command')
  }
  const watch = toolWatch(ALLOWED)
  watch.see({ ...builtin, status: 'in_progress' })
  assert.equal(watch.unfinished(), 'run_command')
  // A later message may leave the name out.
  assert.equal(watch.see({ toolCallId: '1', status: 'completed' }), 'run_command')
  assert.equal(toolWatch(ALLOWED).see({ ...ours, status: 'completed' }), undefined)
})

test('a later update of our call may leave out its name and input, and still counts as ours by its id', () => {
  for (const mine of [ours, oneByOne]) {
    const watch = toolWatch(ALLOWED)
    assert.equal(watch.see({ ...mine, status: 'in_progress' }), undefined)
    assert.equal(watch.see({ toolCallId: '1', status: 'in_progress' }), undefined)
    assert.equal(watch.see({ toolCallId: '1', status: 'completed', rawOutput: {} }), undefined)
    assert.equal(watch.unfinished(), undefined)
  }
  const watch = toolWatch(ALLOWED)
  watch.see({ ...ours, status: 'in_progress' })
  // Another call, or one that names another tool under the same id, is not ours.
  assert.equal(watch.see({ toolCallId: '2', status: 'completed' }), 'unknown')
  assert.equal(watch.see({ ...call('run_command', {}), status: 'completed' }), 'run_command')
  // Without an id, nothing is known to be ours.
  const blank = toolWatch(ALLOWED)
  blank.see({ ...ours, toolCallId: undefined, status: 'in_progress' })
  assert.equal(blank.see({ status: 'completed' }), 'unknown')
})

test('only the words of a missing sign-in count as signed out, and only an older version as too old', () => {
  assert.ok(isSignedOut(new Error('you are not signed in')))
  for (const words of ['failed to reach the author service', 'invalid author', 'login page timed out', 'could not load credential helper']) {
    assert.ok(!isSignedOut(new Error(words)), words)
  }
  assert.deepEqual(['1.5.24', '1.4.99', '0.9', '', undefined].map(isTooOld), [true, true, true, true, true])
  assert.deepEqual(['1.5.25', '1.6.0', '2.0.0'].map(isTooOld), [false, false, false])
  assert.deepEqual(['1.5.25', '1.5.99', '1.6.0', '2.0.0'].map(isTooNew), [false, false, true, true])
  // A `v` before it, or a pre-release or build after it, does not make it too old.
  assert.deepEqual(['1.5.26-rc1', 'v1.5.25', 'V1.5.26', '1.5.25+build.7', ' 1.5.25 \n', '1.6.0-beta.2'].map(isTooOld), [false, false, false, false, false, false])
  assert.deepEqual(['1.5.24-rc1', 'v1.4.99', 'version 1.5.25', '1.5.x', 'v'].map(isTooOld), [true, true, true, true, true])
  assert.deepEqual(['1.5.26-rc1', 'v1.5.25', '1.6.0-beta.2', 'v2.0.0'].map(isTooNew), [false, false, true, true])
})

test('the environment is an allowlist', () => {
  const env = cleanAgyEnv({ PATH: '/bin', LC_ALL: 'C', https_proxy: 'http://p', CLOUDSDK_CONFIG: 'x', OPENAI_API_KEY: 'x', AGY_X: 'x', GOOGLE_CLOUD_PROJECT: 'x' })
  assert.equal(env.AGY_CLI_DISABLE_AUTO_UPDATE, 'true')
  assert.deepEqual(Object.keys(env).sort(), ['AGY_CLI_DISABLE_AUTO_UPDATE', 'LC_ALL', 'NO_PROXY', 'PATH', 'https_proxy', 'no_proxy'])
})

test('429 is a limit only as a status, not as the milliseconds of a log time', (t) => {
  t.mock.method(console, 'error', () => {})
  const code = (words: string) => problemOf(new Error(words), '').code
  for (const words of ['Error 429, Message: slow down', 'HTTP 429', 'status: 429', '{"code": 429}', 'got status code 429', 'RESOURCE_EXHAUSTED']) {
    assert.equal(code(words), 'AI_LIMIT', words)
  }
  for (const words of ['E1231 12:00:01.429 1 main.go:12] panic: nil map', 'at error.go:429', 'request 429 bytes long']) {
    assert.equal(code(words), 'AI_FAILED', words)
  }
})

test('the terminal gets a short text, once, without an address or a key', (t) => {
  const log = t.mock.method(console, 'error', () => {})
  const crash = `panic for someone@example.com token=abc "api_key": "def" Authorization: Bearer ghi ${'x'.repeat(5000)}`
  problemOf(new Error(crash), crash)
  const line = String(log.mock.calls[0]!.arguments[0])
  assert.match(line, /^Antigravity: panic for/)
  assert.equal(line.match(/panic/g)?.length, 1)
  assert.ok(line.length < 600)
  assert.doesNotMatch(line, /someone|example|abc|def|ghi/)
  assert.equal(said('ACP timeout on initialize'), 'ACP timeout on initialize')
  problemOf(new Error('closed'), 'why it closed')
  assert.match(String(log.mock.calls[1]!.arguments[0]), /closed\nwhy it closed/)
})
