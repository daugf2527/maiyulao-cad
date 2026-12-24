import { mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'

/** The number is the program that made the folder. */
const NAME = /^maiyulao-web-(\d+)-/

function isRunning(pid: number): boolean {
  try {
    // Signal 0 only asks whether the program is there.
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code !== 'ESRCH'
  }
}

/** A helper that was killed could not delete its drawings, so the next one does. */
export function removeLeftovers(parent: string) {
  for (const name of readdirSync(parent)) {
    const pid = Number(NAME.exec(name)?.[1])
    if (!pid || isRunning(pid)) continue
    try {
      rmSync(path.join(parent, name), { recursive: true, force: true })
    } catch {
      // Another person's folder on a shared computer. It is not ours to delete.
    }
  }
}

/** The folder for this run's copies of drawings. */
export function openWorkDir(): string {
  removeLeftovers(tmpdir())
  return mkdtempSync(path.join(tmpdir(), `maiyulao-web-${process.pid}-`))
}
