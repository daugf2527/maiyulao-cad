import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { constants } from 'node:fs'
import { access, stat } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { killGroup, OWN_GROUP } from '../killGroup.ts'

const GRACE_MS = 2000

async function isProgram(file: string): Promise<boolean> {
  return Promise.all([stat(file), access(file, constants.X_OK)]).then(([found]) => found.isFile(), () => false)
}

/** Standard install locations for Antigravity CLI (`agy`). */
function installFolders(env: NodeJS.ProcessEnv, home: string): string[] {
  if (process.platform === 'win32') {
    const local = env.LOCALAPPDATA ?? path.join(home, 'AppData', 'Local')
    return [path.join(home, '.local', 'bin'), path.join(local, 'Microsoft', 'WinGet', 'Links')]
  }
  return [
    '/opt/homebrew/bin',
    '/usr/local/bin',
    path.join(home, '.local', 'bin'),
    path.join(home, '.antigravity', 'bin'),
  ]
}

/**
 * Finds the installed Antigravity CLI (`agy`), or null. `MAIYULAO_AGY_BIN` overrides discovery.
 * On Windows only `agy.exe` counts so the helper never runs a shell script.
 */
export async function findAgy(env: NodeJS.ProcessEnv = process.env, home = os.homedir()): Promise<string | null> {
  if (env.MAIYULAO_AGY_BIN) return (await isProgram(env.MAIYULAO_AGY_BIN)) ? env.MAIYULAO_AGY_BIN : null
  const name = process.platform === 'win32' ? 'agy.exe' : 'agy'
  for (const folder of [...(env.PATH ?? '').split(path.delimiter), ...installFolders(env, home)]) {
    if (path.isAbsolute(folder) && (await isProgram(path.join(folder, name)))) return path.join(folder, name)
  }
  return null
}

/** Every `agy` until it is gone. Until then it may still write into its folders. */
const running = new Map<ChildProcess, Promise<void>>()

function remember(child: ChildProcess) {
  running.set(child, new Promise((resolve) => {
    const leave = () => {
      running.delete(child)
      resolve()
    }
    child.once('exit', leave)
    // One that never started does not end either.
    child.once('error', () => child.pid === undefined && leave())
  }))
}

/** With `reap`, what the program started ends with it, also when it ends by itself. */
export function startAgyProgram(program: string, args: string[], options: { cwd: string; env: Record<string, string> }, { reap = true } = {}) {
  const child = spawn(program, args, { ...options, stdio: 'pipe', ...OWN_GROUP })
  remember(child)
  if (reap) child.once('exit', () => killGroup(child, 'SIGKILL'))
  child.stdin.on('error', () => {})
  return child
}

/** Stops an `agy` process group and waits for exit so scratch dirs can be removed cleanly. */
export async function stopAgyProgram(child: ChildProcess) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return
  const gone = once(child, 'exit')
  killGroup(child, 'SIGTERM')
  const timer = setTimeout(() => killGroup(child, 'SIGKILL'), GRACE_MS)
  await gone
  clearTimeout(timer)
}

/** Stops all running `agy` processes immediately on helper shutdown. */
export function killAgyPrograms() {
  for (const child of running.keys()) killGroup(child, 'SIGKILL')
}

/** Ends when no `agy` that was started until then, or while it waits, is there any more. */
export async function agyProgramsGone() {
  while (running.size > 0) await Promise.all(running.values())
}

export const agyProgramsLeft = () => [...running.keys()].map(({ pid }) => pid)
