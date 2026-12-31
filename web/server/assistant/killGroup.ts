// From Kinemate, packages/programs/src/stop-program.ts. Copyright 2026 Yi Xian and Kinemate contributors. Licensed under the
// Apache License, Version 2.0. See claude/LICENSE-APACHE.
import type { ChildProcess } from 'node:child_process'

/** A program with its own group on macOS and Linux, so everything that it starts can end with it. */
export const OWN_GROUP = { detached: process.platform !== 'win32', windowsHide: true }

/** Sends this to the program and everything that it started. On Windows only to the program itself. */
export function killGroup(child: ChildProcess, signal: NodeJS.Signals) {
  if (!child.pid) return
  try {
    process.kill(-child.pid, signal)
  } catch {
    child.kill(signal)
  }
}
