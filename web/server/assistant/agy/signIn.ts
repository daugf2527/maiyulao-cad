import os from 'node:os'
import type { SignIn } from '../../../shared/chat.ts'
import { CliError } from '../../cli/run.ts'
import { AiError } from '../adapter.ts'
import { cleanAgyEnv } from './env.ts'
import { startAgyProgram, stopAgyProgram } from './program.ts'

const LIMIT_MS = 5 * 60 * 1000

let last: { stop: AbortController; ended: Promise<unknown> } | undefined

/**
 * Starts Antigravity's own interactive Google OAuth sign-in (`agy acp --login`).
 * Never reads or logs credentials; cancels cleanly when aborted or superseded.
 */
export async function signInAgy(program: string, way: SignIn, signal: AbortSignal, limit = LIMIT_MS) {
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
  // Antigravity signs in with Google only.
  if (way !== 'google') throw new AiError('AI_SIGN_IN_FAILED', 'Unsupported sign-in option for Antigravity.')
  const env = cleanAgyEnv()
  // What it starts stays when it ends: that can be the person's browser.
  const child = startAgyProgram(program, ['acp', '--login'], { cwd: os.tmpdir(), env }, { reap: false })
  child.stdin.end()
  child.stdout.resume()
  child.stderr.resume()
  let isLate = false
  const end = () => void stopAgyProgram(child)
  const timer = setTimeout(() => {
    isLate = true
    end()
  }, limit)
  signal.addEventListener('abort', end, { once: true })
  const code = await new Promise<number | null>((resolve) => {
    child.once('error', () => resolve(null))
    child.once('exit', (code) => {
      // A browser that it opened can hold its output open, and that would keep the helper from ending.
      child.stdout.destroy()
      child.stderr.destroy()
      resolve(code)
    })
  })
  clearTimeout(timer)
  signal.removeEventListener('abort', end)
  signal.throwIfAborted()
  if (isLate) throw new AiError('AI_SIGN_IN_LATE', 'Nobody signed in for five minutes.')
  if (code === 0) return
  throw new AiError('AI_SIGN_IN_FAILED', 'Antigravity did not finish the sign-in.')
}
