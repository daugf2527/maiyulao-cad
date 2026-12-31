// Adapted from Kinemate, packages/ai/src/search.ts and packages/programs/src/stop-program.ts. Copyright 2026 Yi Xian and
// Kinemate contributors. Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder.
// Changed: only Claude Code, and shorter.
import { execFile, spawn, type ChildProcess } from 'node:child_process'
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

/** Where its own installers, Homebrew, npm and others put it. */
function installFolders(env: NodeJS.ProcessEnv, home: string): string[] {
  if (process.platform === 'win32') {
    const local = env.LOCALAPPDATA ?? path.join(home, 'AppData', 'Local')
    return [path.join(home, '.local', 'bin'), path.join(local, 'Microsoft', 'WinGet', 'Links')]
  }
  return [
    path.join(home, '.local', 'bin'), path.join(home, '.claude', 'local'), '/opt/homebrew/bin', '/usr/local/bin',
    path.join(home, '.npm-global', 'bin'), path.join(home, '.bun', 'bin'),
  ]
}

/**
 * The person's own Claude Code, or null. `MAIYULAO_CLAUDE_BIN` names another one.
 * On Windows only `claude.exe` counts: a `.cmd` file needs a shell, and the helper never uses one.
 */
export async function findClaude(env: NodeJS.ProcessEnv = process.env, home = os.homedir()): Promise<string | null> {
  if (env.MAIYULAO_CLAUDE_BIN) return (await isProgram(env.MAIYULAO_CLAUDE_BIN)) ? env.MAIYULAO_CLAUDE_BIN : null
  const name = process.platform === 'win32' ? 'claude.exe' : 'claude'
  for (const folder of [...(env.PATH ?? '').split(path.delimiter), ...installFolders(env, home)]) {
    // A name without a folder would look in the folder the helper runs in.
    if (path.isAbsolute(folder) && (await isProgram(path.join(folder, name)))) return path.join(folder, name)
  }
  return null
}

/** Every program that this helper started, until it is gone. Until then it may still write into its folders. */
const running = new Map<ChildProcess, Promise<void>>()
/** Programs that only tidy up after a chat. They end by themselves, and are never stopped. */
const tidying = new Set<ChildProcess>()

function remember(child: ChildProcess, tidy = false) {
  const gone = new Promise<void>((resolve) => {
    const leave = () => {
      running.delete(child)
      tidying.delete(child)
      resolve()
    }
    // Its output is read to the end before this, so nothing that it said is lost.
    child.once('close', leave)
    // One that never started has no output to wait for.
    child.once('error', () => child.pid === undefined && leave())
  })
  running.set(child, gone)
  if (tidy) tidying.add(child)
}

/** Runs it for a short question about itself. Gives what it printed, also when it ended with an error. */
export function askProgram(program: string, args: string[], env: Record<string, string>): Promise<string> {
  return new Promise((resolve) => {
    remember(execFile(program, args, { env, timeout: 10_000, killSignal: 'SIGKILL', windowsHide: true, cwd: os.tmpdir() }, (_error, stdout) => resolve(stdout)))
  })
}

/**
 * On its own and not waited for by the helper's own end, so that it can finish after the helper stopped. Until then
 * `programsGone` knows of it, because it can still write where the chat was.
 */
export function startTidying(program: string, args: string[], options: { cwd: string; env: Record<string, string> }) {
  const child = spawn(program, args, { ...options, stdio: 'ignore', detached: true, windowsHide: true })
  child.on('error', () => {})
  child.unref()
  remember(child, true)
}

export function startProgram(program: string, args: string[], options: { cwd: string; env: Record<string, string> }) {
  const child = spawn(program, args, { ...options, stdio: 'pipe', ...OWN_GROUP })
  remember(child)
  // Without this, a program that ends before it read the question would stop the helper.
  child.stdin.on('error', () => {})
  return child
}

/** Asks the program to end, then makes it, and waits until it is gone. */
export async function stopProgram(child: ChildProcess) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return
  const gone = once(child, 'exit')
  killGroup(child, 'SIGTERM')
  const timer = setTimeout(() => killGroup(child, 'SIGKILL'), GRACE_MS)
  await gone
  clearTimeout(timer)
}

/** At once, for when the helper itself stops. Those that tidy up go on. */
export function killPrograms() {
  for (const child of running.keys()) if (!tidying.has(child)) killGroup(child, 'SIGKILL')
}

/** Ends when no program that was started until then, or while it waits, is there any more. */
export async function programsGone() {
  while (running.size > 0) await Promise.all(running.values())
}

/** The programs that are still there, for a message about what did not stop. */
export const programsLeft = () => [...running.keys()].map(({ pid }) => pid)
