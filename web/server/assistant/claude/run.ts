// The options follow Kinemate, packages/ai/src/claude/run.ts. Copyright 2026 Yi Xian and Kinemate contributors.
// Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder. Changed: talks to the program
// directly instead of through the Agent SDK.
import { realpathSync } from 'node:fs'
import { rm, writeFile } from 'node:fs/promises'
import { randomUUID } from 'node:crypto'
import os from 'node:os'
import { ANTHROPIC, type AiStatus, type ChatFile, type SignIn } from '../../../shared/chat.ts'
import { parseJson, type Json } from '../../cli/run.ts'
import { AiError, type Adapter, type Turn } from '../adapter.ts'
import { linesOf } from '../lines.ts'
import { cleanEnvironment, serviceHost } from './environment.ts'
import { listModels } from './models.ts'
import { askProgram, findClaude, startProgram, startTidying, stopProgram } from './program.ts'
import { quietClock } from './quietClock.ts'
import { signInWith } from './signIn.ts'
import { problemOf, Reader, SEARCH, SERVER, toolName } from './reader.ts'

/** When the person has not chosen: quick, good with numbers, and light on their plan. */
const MODEL = 'sonnet'
/** Long thinking still prints something now and then. After this long without a word, it hangs. */
const QUIET_MS = 3 * 60 * 1000

/** A person may think, or be at lunch, before they reply to a question of the AI. */
const REPLY_MS = 24 * 60 * 60 * 1000

/** Sign-ins that belong to a plan. Every other one is paid for each use. */
const PLANS = new Set(['claude.ai', 'oauth_token'])

const missing = () => new AiError('AI_MISSING', 'Claude Code is not installed.')

/**
 * Sealed: none of the person's settings, hooks, plugins, skills or MCP servers, and none of Claude Code's own tools, except
 * web search when the person turned it on.
 * `CLAUDE_CODE_DISABLE_ATTACHMENTS` in `environment.ts` belongs to this too. The reader checks the list of tools again.
 */
const sealed = (search = false) => [
  '--setting-sources', '', '--tools', search ? SEARCH : '', '--strict-mcp-config', '--disable-slash-commands', '--no-chrome',
  // With the search, it asks the page before each one. It has no other tool that would need to ask.
  ...(search ? ['--permission-mode', 'default', '--permission-prompt-tool', toolName('permit')] : ['--permission-mode', 'dontAsk']),
]

async function status(): Promise<AiStatus> {
  const program = await findClaude()
  if (!program) return { state: 'missing' }
  const env = cleanEnvironment()
  const runsOn = serviceHost(env)
  const [models, account] = await Promise.all([listModels(program, sealed(), env), runsOn ? null : askProgram(program, ['auth', 'status', '--json'], env)])
  const choice = models.length > 0 ? { models, model: (models.find(({ id }) => id === MODEL) ?? models[0])?.id } : {}
  // Another service has its own key, which `auth status` does not know about.
  if (runsOn) return { state: 'ready', runsOn, ...choice }
  // An older version may not know this question. The answer itself then says what is wrong.
  const { loggedIn, authMethod, apiKeySource } = parseJson(account ?? '') ?? {}
  if (loggedIn === false) return { state: 'signed-out' }
  return { state: 'ready', ...(typeof authMethod === 'string' && { pays: PLANS.has(authMethod) && !apiKeySource ? 'plan' : 'use' }), ...choice }
}

async function signIn(way: SignIn, signal: AbortSignal) {
  const program = await findClaude()
  if (!program) throw missing()
  await signInWith(program, way, signal)
}

/** The key is in a file, because other people on the computer can read the arguments of a program. */
const writeSecret = async ({ secretFile, tools }: Turn) => {
  await rm(secretFile, { force: true })
  const server = { type: 'http', url: tools.url, headers: { Authorization: `Bearer ${tools.key}` }, alwaysLoad: true, timeout: REPLY_MS }
  await writeFile(secretFile, JSON.stringify({ mcpServers: { [SERVER]: server } }), { mode: 0o600 })
}

/** The files come first, each with its name, and then the question. */
function messageOf({ question, files }: Turn): string {
  const blocks = files.flatMap(({ name, type, data }: ChatFile): Json[] => {
    if (type === 'text/plain') return [{ type: 'document', title: name, source: { type: 'text', media_type: type, data } }]
    const source = { type: 'base64', media_type: type, data }
    return type === 'application/pdf' ? [{ type: 'document', title: name, source }] : [{ type: 'text', text: `Picture "${name}":` }, { type: 'image', source }]
  })
  return `${JSON.stringify({ type: 'user', message: { role: 'user', content: [...blocks, { type: 'text', text: question }] } })}\n`
}

async function answer(turn: Turn) {
  const { session, signal, tools } = turn
  const program = await findClaude()
  if (!program) throw missing()
  const env = cleanEnvironment()
  // The person's settings can name another service at any time, also after they agreed to this one.
  if ((serviceHost(env) ?? ANTHROPIC) !== turn.service) throw new AiError('AI_OTHER_SERVICE', 'Claude Code now uses another service.')
  used = program
  await writeSecret(turn)
  signal.throwIfAborted()

  const args = [
    '-p', '--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', '--include-partial-messages', ...sealed(turn.search),
    '--mcp-config', turn.secretFile, '--allowedTools', tools.names.map(toolName).join(','),
    '--system-prompt', turn.instructions, '--model', turn.model ?? MODEL, ...(turn.effort ? ['--effort', turn.effort] : []),
    ...(session ? ['--resume', session.id, '--fork-session'] : ['--session-id', randomUUID()]),
  ]
  const child = startProgram(program, args, { cwd: turn.folder, env })
  const reader = new Reader(tools.names, turn.search)
  const searches = new Map<string, (failed: boolean) => void>()
  let stderr = ''
  child.stderr.on('data', (piece: Buffer) => (stderr = (stderr + piece.toString()).slice(-4000)))
  let failed: Error | undefined
  child.once('error', (error) => (failed = error))
  let quiet = false
  const clock = quietClock(QUIET_MS, turn.askedUntil, () => {
    quiet = true
    void stopProgram(child)
  })
  const stop = () => void stopProgram(child)
  signal.addEventListener('abort', stop, { once: true })
  child.stdin.end(messageOf(turn))

  try {
    for await (const line of linesOf(child.stdout)) {
      clock.heard()
      if (signal.aborted) break
      const message = parseJson(line)
      if (!message) continue
      const words = reader.read(message)
      // It tells its tools first. Without that, nobody knows what it could do.
      if ((words.length > 0 || reader.done) && !reader.session) throw new AiError('AI_NOT_SEALED', 'Claude Code did not say which tools it has.')
      if (message.subtype === 'init' && reader.session) turn.onSession({ id: reader.session, spent: session?.spent })
      for (const said of words) {
        if (typeof said === 'string') turn.onText(said)
        else if ('piece' in said) turn.onInput?.(said.tool, said.use, said.piece)
        else if ('words' in said) searches.set(said.search, turn.onSearch(said.words))
        else searches.get(said.search)?.(said.failed)
      }
      if (reader.done) return
    }
  } finally {
    clock.stop()
    signal.removeEventListener('abort', stop)
    if (reader.cost) {
      // Claude Code counts the whole chat, also what the copy brought along.
      turn.onCost(Math.max(0, reader.cost - (session?.spent ?? 0)))
      if (reader.session) turn.onSession({ id: reader.session, spent: reader.cost })
    }
    // Without a reader, it could wait for one forever.
    child.stdout.resume()
    // After its answer it still saves the chat, and ends by itself. Everything else is stopped.
    if (reader.done) await Promise.race([new Promise((resolve) => child.once('close', resolve)), new Promise((resolve) => setTimeout(resolve, 3000))])
    await stopProgram(child)
    await rm(turn.secretFile, { force: true })
  }
  signal.throwIfAborted()
  if (quiet) throw new AiError('AI_QUIET', 'Claude Code did not say anything for three minutes.')
  if ((failed as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') throw missing()
  throw problemOf(failed?.message ?? stderr)
}

/** The program that answered. Without one, there is nothing to forget. */
let used: string | undefined

/** Claude Code has a command for this. An older version does not, and then keeps the chat like any other. */
function forget(folder: string) {
  if (!used) return
  let place: string
  try {
    place = realpathSync(folder)
  } catch {
    // The folder is gone, and with it the name that Claude Code knows the chat by.
    return
  }
  // On its own and started at once, because the helper may be stopping now. The folder may be gone before it reads the name.
  startTidying(used, ['purge', '--yes', place], { env: cleanEnvironment(), cwd: os.homedir() })
}

export const claude: Adapter = { status, signIn, answer, forget }
