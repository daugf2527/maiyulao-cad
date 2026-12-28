import { randomUUID } from 'node:crypto'
import { mkdir, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import { PROGRAMS, type AiSettings, type ProgramChoice, type ProgramId, type SettingsChange } from '../../shared/chat.ts'
import { CliError, parseJson, type Json } from '../cli/run.ts'
import { isProgram } from './registry.ts'

/** In the home folder, so it is the same for every browser. `MAIYULAO_WEB_SETTINGS` names another file. */
const fileName = () => process.env.MAIYULAO_WEB_SETTINGS || path.join(os.homedir(), '.maiyulao-cad', 'web.json')

const MAX_AGREED = 20
/** Goes up when the notice on the page (`sends` in the texts) names more than before. Then everybody is asked again. */
const NOTICE = 1
const shortText = (value: unknown) => (typeof value === 'string' && value.length > 0 && value.length <= 200 ? value : undefined)

function readChoices(raw: unknown): Partial<Record<ProgramId, ProgramChoice>> | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined
  const out: Partial<Record<ProgramId, ProgramChoice>> = {}
  let any = false
  for (const id of PROGRAMS) {
    const entry = (raw as Json)[id]
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) continue
    const [model, effort] = [shortText((entry as Json).model), shortText((entry as Json).effort)]
    if (!model && !effort) continue
    out[id] = { ...(model && { model }), ...(effort && { effort }) }
    any = true
  }
  return any ? out : undefined
}

/** A person can write in the file too, so only what makes sense counts. */
function understand({ notice, program, agreed, search, model, effort, choices }: Json): AiSettings {
  const [chosen, level] = [shortText(model), shortText(effort)]
  const parsedChoices = readChoices(choices)
  return {
    ...(isProgram(program) && { program }),
    agreed: notice === NOTICE && Array.isArray(agreed) ? agreed.filter((one) => shortText(one)).slice(-MAX_AGREED) : [],
    search: search === true,
    ...(chosen && { model: chosen }),
    ...(level && { effort: level }),
    ...(parsedChoices && { choices: parsedChoices }),
  }
}

/** Null when it cannot be understood. */
async function readAll(file: string): Promise<Json | null> {
  const text = await readFile(file, 'utf8').catch((error: NodeJS.ErrnoException) => {
    if (error.code === 'ENOENT') return '{}'
    throw error
  })
  // Some editors on Windows put an invisible mark at the start.
  return parseJson(text.replace(/^\uFEFF/, ''))
}

export async function readSettings(): Promise<AiSettings> {
  return understand((await readAll(fileName()).catch(() => null)) ?? {})
}

async function save(change: SettingsChange): Promise<AiSettings> {
  // It may be a link to a folder where the person keeps such files.
  const file = await realpath(fileName()).catch(fileName)
  const mine = `${file}.${randomUUID()}`
  try {
    // What a newer version of this page wrote stays.
    const all = await readAll(file)
    // Somebody may have made a mistake in it by hand. It is put aside, not lost.
    if (!all) await rename(file, `${file}.broken`)
    const now = understand(all ?? {})
    const switched = change.program !== undefined && change.program !== now.program
    const active = change.program ?? now.program
    const prev: ProgramId = now.program ?? 'claude'
    const nextChoices: Partial<Record<ProgramId, ProgramChoice>> = { ...(now.choices ?? {}) }
    if (switched && !nextChoices[prev] && (now.model || now.effort)) {
      nextChoices[prev] = { ...(now.model && { model: now.model }), ...(now.effort && { effort: now.effort }) }
    }
    const baseChoice = switched ? nextChoices[change.program!] : undefined
    const model = change.model !== undefined ? change.model : switched ? baseChoice?.model : now.model
    const effort = change.effort === null ? undefined : change.effort !== undefined ? change.effort : switched ? baseChoice?.effort : now.effort
    if (active) {
      const updated: ProgramChoice = { ...(model && { model }), ...(effort && { effort }) }
      if (updated.model || updated.effort) nextChoices[active] = updated
      else delete nextChoices[active]
    }
    const hasChoices = Object.keys(nextChoices).length > 0
    const { agree, search = now.search } = change
    const next = understand({
      notice: NOTICE,
      program: active,
      search,
      model,
      effort,
      ...(hasChoices && { choices: nextChoices }),
      agreed: agree ? [...now.agreed.filter((one) => one !== agree), agree] : now.agreed,
    })
    await mkdir(path.dirname(file), { recursive: true })
    // Whole or not at all, also when the computer stops in the middle.
    await writeFile(
      mine,
      `${JSON.stringify({ ...all, program: undefined, model: undefined, effort: undefined, choices: undefined, ...next, notice: NOTICE }, null, 2)}\n`,
      { mode: 0o600 },
    )
    await rename(mine, file)
    return next
  } catch (error) {
    await rm(mine, { force: true }).catch(() => {})
    console.error(error)
    throw new CliError('SETTINGS_NOT_SAVED', 'The settings could not be saved.')
  }
}

let last: Promise<unknown> = Promise.resolve()

/** One after the other, so two changes at the same time both count. */
export function changeSettings(change: SettingsChange): Promise<AiSettings> {
  const next = last.then(() => save(change))
  last = next.catch(() => {})
  return next
}
