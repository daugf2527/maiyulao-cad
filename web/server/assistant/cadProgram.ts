import { spawn, type ChildProcess } from 'node:child_process'
import type { Readable } from 'node:stream'
import { CLI, CliError, parseJson, type Json } from '../cli/run.ts'
import { killGroup, OWN_GROUP } from './killGroup.ts'
import { linesOf } from './lines.ts'

/** A program that nobody asks anything uses memory for nothing. */
const REST_AFTER_MS = 5 * 60 * 1000
const ANSWER_MS = 30_000

type Running = { child: ChildProcess; ready: Promise<void>; gone: Promise<void>; waiting: Map<number, (answer: Json | CliError) => void> }

/** Every CAD program until it is gone, with the moment that it is. */
const all = new Map<ChildProcess, Promise<void>>()
/** At once, for when the helper itself stops. */
export function killCadPrograms() {
  for (const child of all.keys()) killGroup(child, 'SIGKILL')
}

/** Ends when no CAD program that was started until then, or while it waits, is there any more. */
export async function cadProgramsGone() {
  while (all.size > 0) await Promise.all(all.values())
}

/** The CAD programs that are still there, for a message about what did not stop. */
export const cadProgramsLeft = () => [...all.keys()].map(({ pid }) => pid)

const tooOld = () => new CliError('CLI_TOO_OLD', 'This version of the CAD program cannot answer the AI. Please install a newer one.')

async function readAnswers(output: Readable, waiting: Running['waiting']) {
  for await (const line of linesOf(output)) {
    const message = parseJson(line)
    const answer = waiting.get(Number(message?.id))
    if (!message || !answer) continue
    waiting.delete(Number(message.id))
    answer(message)
  }
}

/**
 * `maiyulao-cad mcp`, which keeps the drawing in memory, so the second question is answered at once.
 * It can only reach the files in `folder`. It starts by itself when it is needed.
 */
export class CadProgram {
  private readonly folder: string
  private readonly restAfter: number
  private readonly answerIn: number
  private running?: Running
  private count = 0
  private timer?: NodeJS.Timeout
  /** Ends when the last program that was stopped is gone. */
  private ending = Promise.resolve()

  constructor(folder: string, restAfter = REST_AFTER_MS, answerIn = ANSWER_MS) {
    this.folder = folder
    this.restAfter = restAfter
    this.answerIn = answerIn
  }

  get pid() {
    return this.running?.child.pid
  }

  /** Starts it, if needed, and checks that it can do what we need. One that hangs is stopped when nobody waits any more. */
  async start(signal?: AbortSignal): Promise<void> {
    signal?.throwIfAborted()
    const { ready } = (this.running ??= this.open())
    this.stayAwake()
    const stop = () => void this.stop()
    signal?.addEventListener('abort', stop, { once: true })
    try {
      await ready
    } finally {
      signal?.removeEventListener('abort', stop)
      signal?.throwIfAborted()
    }
  }

  /** Runs a script and gives what `cad_eval` prints about it. */
  async run(code: string): Promise<Json> {
    await this.start()
    const result = await this.request('tools/call', { name: 'cad_eval', arguments: { code } })
    const [first] = (result.content ?? []) as { text?: unknown }[]
    const answer = typeof first?.text === 'string' ? parseJson(first.text) : null
    if (!answer) throw new CliError('CLI_FAILED', 'The CAD program gave no answer.')
    return answer
  }

  /** Ends when the program is gone. Until then, it could still write into its folder. */
  stop(): Promise<void> {
    clearTimeout(this.timer)
    const { running } = this
    this.running = undefined
    if (running) {
      // Installed with npm, it is a small program that starts the real one.
      killGroup(running.child, 'SIGKILL')
      this.ending = Promise.all([this.ending, running.gone]).then(() => {})
    }
    return this.ending
  }

  /** Ends when no program that was stopped earlier can write into the folder any more. */
  stopped() {
    return this.ending
  }

  private stayAwake() {
    clearTimeout(this.timer)
    this.timer = setTimeout(() => (this.running?.waiting.size ? this.stayAwake() : void this.stop()), this.restAfter)
    this.timer.unref()
  }

  private open(): Running {
    const child = spawn(CLI, ['mcp', '--workspace', this.folder], { cwd: this.folder, stdio: ['pipe', 'pipe', 'ignore'], ...OWN_GROUP })
    const waiting: Running['waiting'] = new Map()
    let leave = () => {}
    const gone = (error: CliError) => {
      leave()
      all.delete(child)
      if (this.running?.child === child) this.running = undefined
      for (const answer of waiting.values()) answer(error)
      waiting.clear()
    }
    child.stdin.on('error', () => {})
    child.once('error', (error: NodeJS.ErrnoException) =>
      gone(error.code === 'ENOENT' ? new CliError('CLI_MISSING', 'The maiyulao-cad program is not installed.', 503) : new CliError('CLI_FAILED', 'The CAD program did not start.')),
    )
    // Before its first answer this means that it does not know `mcp`.
    child.once('close', () => gone(new CliError('CLI_FAILED', 'The CAD program stopped.')))
    void readAnswers(child.stdout, waiting)
    const running: Running = { child, waiting, ready: Promise.resolve(), gone: new Promise((resolve) => (leave = resolve)) }
    all.set(child, running.gone)
    running.ready = this.greet(running)
    // Who asked hears of it. Nobody may be waiting yet.
    running.ready.catch(() => {})
    return running
  }

  private async greet(running: Running) {
    const hello = { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'maiyulao-web', version: '1' } }
    try {
      await this.request('initialize', hello, running)
      running.child.stdin?.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
      const { tools } = await this.request('tools/list', {}, running)
      if (!Array.isArray(tools) || !tools.some((tool: Json) => tool.name === 'cad_eval')) throw tooOld()
    } catch (error) {
      if (this.running === running) void this.stop()
      throw error instanceof CliError && error.code === 'CLI_FAILED' ? tooOld() : error
    }
  }

  private request(method: string, params: Json, running = this.running): Promise<Json> {
    if (!running) return Promise.reject(new CliError('CLI_FAILED', 'The CAD program stopped.'))
    const id = ++this.count
    this.stayAwake()
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        running.waiting.delete(id)
        // It would go on with the old question before it reads the next one.
        if (this.running === running) void this.stop()
        reject(new CliError('TIMEOUT', 'This took too long, so it was stopped. Ask for less at once.', 504))
      }, this.answerIn)
      running.waiting.set(id, (answer) => {
        clearTimeout(timer)
        if (answer instanceof CliError) reject(answer)
        else if (answer.error) reject(new CliError('CLI_FAILED', 'The CAD program could not do this.'))
        else resolve((answer.result ?? {}) as Json)
      })
      running.child.stdin?.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`)
    })
  }
}
