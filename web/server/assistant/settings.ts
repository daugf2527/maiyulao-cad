import { randomUUID } from 'node:crypto'
import { mkdir, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises'
import os from 'node:os'
import path from 'node:path'
import type { AiSettings, SettingsChange } from '../../shared/chat.ts'
import { CliError, parseJson, type Json } from '../cli/run.ts'

/** In the home folder, so it is the same for every browser. `MAIYULAO_WEB_SETTINGS` names another file. */
const fileName = () => process.env.MAIYULAO_WEB_SETTINGS || path.join(os.homedir(), '.maiyulao-cad', 'web.json')

const MAX_AGREED = 20
/** Goes up when the notice on the page (`sends` in the texts) names more than before. Then everybody is asked again. */
const NOTICE = 1
const shortText = (value: unknown) => (typeof value === 'string' && value.length > 0 && value.length <= 200 ? value : undefined)

/** A person can write in the file too, so only what makes sense counts. */
function understand({ notice, agreed, search, model, effort }: Json): AiSettings {
  const [chosen, level] = [shortText(model), shortText(effort)]
  return {
    agreed: notice === NOTICE && Array.isArray(agreed) ? agreed.filter((one) => shortText(one)).slice(-MAX_AGREED) : [],
    search: search === true,
    ...(chosen && { model: chosen }),
    ...(level && { effort: level }),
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
    const { agree, search = now.search, model = now.model, effort = now.effort } = change
    const next = understand({
      notice: NOTICE,
      search, model, effort,
      agreed: agree ? [...now.agreed.filter((one) => one !== agree), agree] : now.agreed,
    })
    await mkdir(path.dirname(file), { recursive: true })
    // Whole or not at all, also when the computer stops in the middle.
    await writeFile(mine, `${JSON.stringify({ ...all, model: undefined, effort: undefined, ...next, notice: NOTICE }, null, 2)}\n`, { mode: 0o600 })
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
