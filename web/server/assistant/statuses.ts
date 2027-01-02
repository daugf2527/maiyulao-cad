import type { AiStatus, ProgramId, ProgramStatus } from '../../shared/chat.ts'
import { HARNESSES, type Harness } from './registry.ts'
import { readSettings } from './settings.ts'

/** Who is asked right now, so two windows that ask at the same time get the same answer. */
const asking = new Map<ProgramId, Promise<ProgramStatus>>()
/** What the programs told last. */
const known = new Map<ProgramId, ProgramStatus>()

export const statusOf = (id: ProgramId) => known.get(id)

/** After a sign-in, what is known and what is still on its way may be from before. */
export function forgetStatuses() {
  asking.clear()
  known.clear()
}

const about = ({ id, name, service }: Harness, { state, pays, runsOn, models, model }: AiStatus): ProgramStatus => ({
  id, name, service, state,
  ...(pays && { pays }),
  ...(runsOn && { runsOn }),
  ...(models && { models }),
  ...(model && { model }),
})

function ask(harness: Harness): Promise<ProgramStatus> {
  const running = asking.get(harness.id)
  if (running) return running
  const answer: Promise<ProgramStatus> = harness.adapter.status()
    .then((status) => {
      const program = about(harness, status)
      if (asking.get(harness.id) === answer) known.set(harness.id, program)
      return program
    })
    .finally(() => {
      if (asking.get(harness.id) === answer) asking.delete(harness.id)
    })
  asking.set(harness.id, answer)
  return answer
}

/** Without asking its service: what it told before, as long as it is still there. */
async function peek(harness: Harness): Promise<ProgramStatus> {
  if (!(await harness.adapter.installed!())) return about(harness, { state: 'missing' })
  const last = known.get(harness.id)
  return last && last.state !== 'missing' ? last : about(harness, { state: 'unchecked' })
}

/** A program that goes to its service for its status is only asked when it is `wanted`, so the page load waits for none. */
export const programStatus = (harness: Harness, wanted?: ProgramId) =>
  (harness.adapter.installed && harness.id !== wanted ? peek(harness) : ask(harness))

export async function readStatus(preferred?: ProgramId): Promise<AiStatus> {
  const [programs, settings] = await Promise.all([
    Promise.all(HARNESSES.map((harness) => programStatus(harness, preferred))),
    preferred ? undefined : readSettings(),
  ])
  const chosen = preferred ?? settings?.program
  const active = programs.find(({ id }) => id === chosen) ?? programs.find(({ state }) => state === 'ready') ?? programs[0]!
  const { id, name: _name, service: _service, ...status } = active
  return { ...status, program: id, programs }
}
