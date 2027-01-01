import { randomUUID } from 'node:crypto'
import { writeFile } from 'node:fs/promises'
import path from 'node:path'
import { ANTIGRAVITY, type SignIn } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import { AiError, type Adapter, type Turn } from '../adapter.ts'
import { quietClock } from '../claude/quietClock.ts'
import { object } from '../json.ts'
import { AcpClient, AcpRpcError } from './acp.ts'
import { permissionReply, toolWatch } from './calls.ts'
import { cleanAgyEnv } from './env.ts'
import { isNoSession, isRefusedChoice, isTooNew, isTooOld, problemOf } from './errors.ts'
import { AGY_AGENT, AGY_MCP_SERVER, ownRepository, prepareAgySandbox, sandboxFiles, writeServer } from './isolate.ts'
import { agyModelChoice } from './models.ts'
import { noticeProblem } from './notices.ts'
import { findAgy, startAgyProgram } from './program.ts'
import { checkAgent, checkSeal } from './seal.ts'
import { signInAgy } from './signIn.ts'
import { acpArgs, agyStatus, CLIENT, rawModelsOf } from './status.ts'
import { promptBlocksOf, toolGuide } from './words.ts'

const QUIET_MS = 3 * 60 * 1000
const INIT_MS = 20_000

const missing = () => new AiError('AI_MISSING', 'Antigravity is not installed.')

async function signIn(way: SignIn, signal: AbortSignal) {
  const program = await findAgy()
  if (!program) throw missing()
  await signInAgy(program, way, signal)
}

/** A new session, or a copy of the one before, with our tools and words. `signal` also stops the wait for the tool server. */
async function openSession(client: AcpClient, { session, folder, instructions, tools }: Turn, signal: AbortSignal) {
  const mcpServers = [{ name: AGY_MCP_SERVER, type: 'http', url: tools.url, headers: [{ name: 'Authorization', value: `Bearer ${tools.key}` }] }]
  const about = { cwd: folder, mcpServers, _meta: { antigravity: { systemPrompt: { append: `${instructions}\n\n${await toolGuide(tools, signal)}` } } } }
  if (!session) return client.rpc('session/new', about, INIT_MS)
  return client.rpc('session/fork', { sessionId: session.id, ...about }, INIT_MS).catch((error: unknown) => {
    // Quota, sign-out or the network must not cost the chat its memory.
    if (!isNoSession(error)) throw error
    throw new AiError('AI_CHAT_LOST', 'Antigravity no longer has the earlier part of this chat.')
  })
}

/** `own` is the model that a new session starts with. A choice that `agy` refuses ends the answer, before anything is sent. */
async function choose(client: AcpClient, sess: Json, own: string | undefined, sessionId: string, { model, effort }: Turn) {
  const set = (configId: string, value: string) => client.rpc('session/set_config_option', { sessionId, configId, value }, INIT_MS)
  const picked = (configId: string, value: string) => set(configId, value).catch((error: unknown) => {
    if (!isRefusedChoice(error)) throw error
    throw new AiError('AI_MODEL', 'Antigravity does not take this model or thinking level.')
  })
  const { available, current } = rawModelsOf(sess)
  for (const value of agyModelChoice(model, effort, available, current, own)) await picked('model', value)
  if (effort) await picked('thought_level', effort)
  // Never `auto` or `turbo`. Only a refusal of `agy` itself is passed over: a program that is gone or does not answer ends the answer.
  await set('mode', 'default').catch((error: unknown) => {
    if (!(error instanceof AcpRpcError)) throw error
  })
}

async function answer(turn: Turn) {
  const { signal, tools } = turn
  const program = await findAgy()
  if (!program) throw missing()
  if (turn.service !== ANTIGRAVITY) throw new AiError('AI_OTHER_SERVICE', 'Antigravity service does not match the agreed service.')
  const prompt = promptBlocksOf(turn)
  // One folder for the whole chat, beside the secret file, so a later answer finds the earlier sessions.
  const sandbox = path.join(path.dirname(turn.secretFile), 'agy')
  const word = `maiyulao-check ${randomUUID()}`
  await Promise.all([prepareAgySandbox(sandbox, tools.names, word), ownRepository(turn.folder)])
  await writeServer(sandbox, tools)
  signal.throwIfAborted()

  let sessionId: string | undefined
  /** Why the answer was stopped, when we did it. */
  let stopped: AiError | undefined
  /** Why `agy` says, in the words of the answer, that it failed. */
  let failed: AiError | undefined
  /** Stops what the answer waits for besides the program, such as the tool server, when we stop it. */
  const halt = new AbortController()
  const watch = toolWatch(tools.names)
  const notSealed = (name: string) => new AiError('AI_NOT_SEALED', `Antigravity ran a tool that it must not have here (${name}).`)
  const stop = (why: AiError) => {
    stopped ??= why
    halt.abort(why)
    void client.close()
  }
  const args = [...acpArgs(sandbox), '--agent', AGY_AGENT, '--log-file', sandboxFiles(sandbox).log]
  const client = new AcpClient(startAgyProgram(program, args, { cwd: turn.folder, env: cleanAgyEnv() }), {
    onHeard: () => clock.heard(),
    onNotification: (method, params) => {
      if (method !== 'session/update' || signal.aborted) return
      const update = object(params.update)
      if (update.sessionUpdate === 'tool_call' || update.sessionUpdate === 'tool_call_update') {
        const ran = watch.see(update)
        if (ran !== undefined) stop(notSealed(ran))
      }
      // The check has a session of its own, whose words are not for the person.
      const content = object(update.content)
      if (params.sessionId === sessionId && update.sessionUpdate === 'agent_message_chunk' && typeof content.text === 'string' && content.text) {
        const notice = noticeProblem(content.text)
        if (notice) failed = notice
        else turn.onText(content.text)
      }
    },
    onRequest: async (method, params) => {
      if (method !== 'session/request_permission') throw new Error(`Unsupported method: ${method}`)
      return permissionReply(params, tools.names)
    },
  })
  const clock = quietClock(QUIET_MS, turn.askedUntil, () => stop(new AiError('AI_QUIET', 'Antigravity did not say anything for three minutes.')))
  const onAbort = () => {
    if (sessionId) client.notify('session/cancel', { sessionId })
    void client.close()
  }
  signal.addEventListener('abort', onAbort, { once: true })

  try {
    const hello = await client.rpc('initialize', CLIENT, INIT_MS)
    const { version } = object(hello.agentInfo)
    if (isTooOld(version)) throw new AiError('AI_TOO_OLD', 'This Antigravity is too old.')
    if (isTooNew(version)) throw new AiError('AI_TOO_NEW', 'This version of Antigravity has not been checked yet.')
    const own = rawModelsOf(await checkSeal(client, sandbox, turn.folder, word)).current
    const sess = await openSession(client, turn, AbortSignal.any([signal, halt.signal]))
    await checkAgent(sandbox)
    sessionId = typeof sess.sessionId === 'string' ? sess.sessionId : undefined
    if (!sessionId) throw new AiError('AI_FAILED', 'Antigravity did not return a session ID.')
    turn.onSession({ id: sessionId })
    await choose(client, sess, own, sessionId, turn)
    // From here on the model may be asked, and only about this session.
    await writeFile(sandboxFiles(sandbox).open, sessionId, { mode: 0o600 })
    await client.rpc('session/prompt', { sessionId, prompt })
    const open = watch.unfinished()
    if (stopped || open !== undefined) throw stopped ?? notSealed(open!)
    if (failed) throw failed
  } catch (error) {
    if (stopped) throw stopped
    signal.throwIfAborted()
    if ((client.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') throw missing()
    // What `agy` already told in the answer, such as a quota or an account to verify, says more than its error does.
    throw failed ?? problemOf(error, client.lastStderr)
  } finally {
    clock.stop()
    signal.removeEventListener('abort', onAbort)
    await client.close()
  }
}

/** The sessions are in the chat's own folder, and go with it. */
const forget = () => {}

export const agy: Adapter = { status: () => agyStatus(), installed: async () => (await findAgy()) !== null, signIn, answer, forget }
