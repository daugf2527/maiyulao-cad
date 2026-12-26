import { CliError, type Json } from '../cli/run.ts'
import type { Folder } from '../documents/store.ts'
import type { CadProgram } from './cadProgram.ts'

/**
 * Runs the scripts of one answer. A script can write files, also over the copy. So they run one after the other, and each
 * starts with the copy as it was at first. The drawing itself, which `look` and the page read, is in a folder that no
 * script can reach.
 */
export function scriptsOf(program: CadProgram, folder: Folder, name: string, layout: string) {
  const start = `const doc = cad.open(${JSON.stringify(name)}, ${JSON.stringify({ layout, auto_rotate: false })}); { `
  let isOver = false
  let isRunning = false
  let last: Promise<unknown> = Promise.resolve()
  const goOn = () => {
    if (isOver) throw new CliError('STOPPED', 'The answer was stopped.')
  }
  const clean = async () => {
    // One that took too long may not be gone yet.
    await program.stopped()
    await folder.restore()
  }
  const runNext = async (code: string) => {
    goOn()
    isRunning = true
    try {
      await clean()
      goOn()
      return await program.run(`${start}${code}\n}`)
    } finally {
      isRunning = false
    }
  }
  return {
    run: (code: string): Promise<Json> => {
      const script = last.then(() => runNext(code))
      last = script.catch(() => {})
      return script
    },
    /** Ends when no script runs any more, and what they wrote is gone. */
    end: async () => {
      isOver = true
      // It would hold up the next question.
      if (isRunning) void program.stop()
      await last
      // The next script does this too, so an error now is no harm.
      await clean().catch(() => {})
    },
  }
}
