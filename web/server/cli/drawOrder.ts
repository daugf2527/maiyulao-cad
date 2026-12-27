import { newJobs, share } from '../documents/jobs.ts'
import { runCli } from './run.ts'

const program = newJobs()

/** The first release with draw_order in annotate --edit. */
export function supportsOrder(version: unknown): boolean {
  const parts = typeof version === 'string' && /^(\d+)\.(\d+)\.\d+(?:-|$)/.exec(version)
  return !!parts && (Number(parts[1]) > 12 || (Number(parts[1]) === 12 && Number(parts[2]) >= 5))
}

/** One installed program for all drawings served by this helper. */
export const canOrder = (asker: AbortSignal) =>
  share(program, 'draw order', asker, async (signal) => supportsOrder((await runCli(['--version'], { signal })).version))
