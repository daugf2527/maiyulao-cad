import { ANTHROPIC, ANTIGRAVITY, PROGRAMS, type ProgramId } from '../../shared/chat.ts'
import type { Adapter } from './adapter.ts'
import { agyProgramsGone, agyProgramsLeft, killAgyPrograms } from './agy/program.ts'
import { agy } from './agy/run.ts'
import { killPrograms as killClaudePrograms, programsGone, programsLeft } from './claude/program.ts'
import { claude } from './claude/run.ts'

export type Harness = {
  id: ProgramId
  name: string
  service: string
  adapter: Adapter
  kill: () => void
  /** Ends when none of its programs is there any more. */
  gone: () => Promise<void>
  /** Its programs that are still there. */
  left: () => (number | undefined)[]
}

/** Registered AI harnesses in display order. Adding another harness needs one folder plus one entry here. */
export const HARNESSES: readonly Harness[] = [
  { id: 'claude', name: 'Claude Code', service: ANTHROPIC, adapter: claude, kill: killClaudePrograms, gone: programsGone, left: programsLeft },
  { id: 'agy', name: 'Antigravity', service: ANTIGRAVITY, adapter: agy, kill: killAgyPrograms, gone: agyProgramsGone, left: agyProgramsLeft },
]

export const isProgram = (value: unknown): value is ProgramId =>
  typeof value === 'string' && (PROGRAMS as readonly string[]).includes(value)

export const harnessOf = (id: ProgramId = 'claude'): Harness =>
  HARNESSES.find((one) => one.id === id) ?? HARNESSES[0]!

export function killAllPrograms() {
  for (const harness of HARNESSES) harness.kill()
}

export const allProgramsGone = () => Promise.all(HARNESSES.map(({ gone }) => gone()))

export const allProgramsLeft = () => HARNESSES.flatMap(({ left }) => left())

export function forgetAll(folder: string) {
  for (const harness of HARNESSES) harness.adapter.forget(folder)
}
