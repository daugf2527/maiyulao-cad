// Adapted from Kinemate, packages/ai/src/search.ts and packages/programs/src/stop-program.ts. Copyright 2026 Yi Xian and
// Kinemate contributors. Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder.
// Changed: only Claude Code, and shorter.
import { execFile, spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { constants } from 'node:fs'
import { access, stat } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'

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

const running = new Set<ChildProcess>()
function remember(child: ChildProcess) {
  running.add(child)
  child.once('close', () => running.delete(child))
}

/** Runs it for a short question about itself. Gives what it printed, also when it ended with an error. */
export function askProgram(program: string, args: string[], env: Record<string, string>): Promise<string> {
  return new Promise((resolve) => {
    remember(execFile(program, args, { env, timeout: 10_000, killSignal: 'SIGKILL', windowsHide: true, cwd: os.tmpdir() }, (_error, stdout) => resolve(stdout)))
  })
}

/** Its own group on macOS and Linux, so everything that it starts ends with it. */
export function startProgram(program: string, args: string[], options: { cwd: string; env: Record<string, string> }) {
  const child = spawn(program, args, { ...options, stdio: 'pipe', detached: process.platform !== 'win32', windowsHide: true })
  remember(child)
  // Without this, a program that ends before it read the question would stop the helper.
  child.stdin.on('error', () => {})
  return child
}

function send(child: ChildProcess, signal: NodeJS.Signals) {
  if (!child.pid) return
  try {
    process.kill(-child.pid, signal)
  } catch {
    child.kill(signal)
  }
}

/** Asks the program to end, then makes it, and waits until it is gone. */
export async function stopProgram(child: ChildProcess) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return
  const gone = once(child, 'exit')
  send(child, 'SIGTERM')
  const timer = setTimeout(() => send(child, 'SIGKILL'), GRACE_MS)
  await gone
  clearTimeout(timer)
}

/** At once, for when the helper itself stops. */
export function killPrograms() {
  for (const child of running) send(child, 'SIGKILL')
}
