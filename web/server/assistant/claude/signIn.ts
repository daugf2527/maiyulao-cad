// Follows Kinemate, packages/ai/src/claude/sign-in.ts. Copyright 2026 Yi Xian and Kinemate contributors.
// Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder. Changed: ends with the request of
// the page, and also signs in to the Anthropic Console.
import os from 'node:os'
import type { SignIn } from '../../../shared/chat.ts'
import { CliError, parseJson } from '../../cli/run.ts'
import { AiError } from '../adapter.ts'
import { cleanEnvironment } from './environment.ts'
import { askProgram, startProgram, stopProgram } from './program.ts'

const LIMIT_MS = 5 * 60 * 1000
const OPTIONS: Partial<Record<SignIn, string>> = { plan: '--claudeai', console: '--console' }

/** Two at the same time would wait for the same browser, so a new one ends the one before. */
let last: { stop: AbortController; ended: Promise<unknown> } | undefined

/**
 * Starts Claude Code's own sign-in. It opens Anthropic's page in the browser, and ends by itself when the person is
 * done there. The helper never sees the sign-in. What Claude Code prints is not read either: it has a link in it that
 * needs a code typed back.
 */
export async function signInWith(program: string, way: SignIn, signal: AbortSignal, limit = LIMIT_MS) {
  const before = last
  const stop = new AbortController()
  let done = () => {}
  const mine = { stop, ended: new Promise<void>((resolve) => (done = resolve)) }
  last = mine
  try {
    before?.stop.abort()
    await before?.ended
    await run(program, way, AbortSignal.any([signal, stop.signal]), limit)
  } catch (error) {
    throw stop.signal.aborted ? new CliError('CANCELLED', 'Another sign-in took over.') : error
  } finally {
    if (last === mine) last = undefined
    done()
  }
}

async function run(program: string, way: SignIn, signal: AbortSignal, limit: number) {
  signal.throwIfAborted()
  const flag = OPTIONS[way]
  if (!flag) throw new AiError('AI_SIGN_IN_FAILED', 'Unsupported sign-in option for Claude Code.')
  const env = cleanEnvironment()
  const child = startProgram(program, ['auth', 'login', flag], { cwd: os.tmpdir(), env })
  child.stdin.end()
  child.stdout.resume()
  child.stderr.resume()
  let isLate = false
  const end = () => void stopProgram(child)
  const timer = setTimeout(() => {
    isLate = true
    end()
  }, limit)
  signal.addEventListener('abort', end, { once: true })
  const code = await new Promise<number | null>((resolve) => {
    child.once('error', () => resolve(null))
    // Not `close`: a browser that it started can keep that waiting.
    child.once('exit', (code) => {
      // A browser that it opened can hold its output open. Then it would never count as gone, and the browser would end
      // with the helper.
      child.stdout.destroy()
      child.stderr.destroy()
      resolve(code)
    })
  })
  clearTimeout(timer)
  signal.removeEventListener('abort', end)
  signal.throwIfAborted()
  if (isLate) throw new AiError('AI_SIGN_IN_LATE', 'Nobody signed in for five minutes.')
  // The person may already have been signed in another way, so only its own end counts first.
  if (code === 0 && parseJson(await askProgram(program, ['auth', 'status', '--json'], env))?.loggedIn !== false) return
  throw new AiError('AI_SIGN_IN_FAILED', 'Claude Code did not finish the sign-in.')
}
