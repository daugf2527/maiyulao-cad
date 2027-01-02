import path from 'node:path'
import type { AiStatus } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import { createFolder } from '../../documents/store.ts'
import { list, object } from '../json.ts'
import { AcpClient } from './acp.ts'
import { cleanAgyEnv } from './env.ts'
import { isSignedOut, isTooNew, isTooOld, lacksFlags, said } from './errors.ts'
import { ownRepository, prepareAgySandbox } from './isolate.ts'
import { groupAgyModels, type RawAgyModel } from './models.ts'
import { findAgy, startAgyProgram } from './program.ts'

/** For all of it together. The page waits for this only when the person wants Antigravity. */
const LIMIT_MS = 8000

export const CLIENT = { protocolVersion: 1, clientCapabilities: {}, clientInfo: { name: 'maiyulao-web', version: '1' } }

export const acpArgs = (geminiDir: string) => [
  'acp', '--stdio', '--include-default-customizations=false', '--sandbox', '--gemini-dir', geminiDir,
]

export function rawModelsOf(sessionResult: Json): { available: RawAgyModel[]; current?: string } {
  const models = object(sessionResult.models)
  const available = list(models.availableModels)
    .filter(({ modelId, name }) => typeof modelId === 'string' && typeof name === 'string')
    .map(({ modelId, name }) => ({ modelId: String(modelId), name: String(name) }))
  return { available, current: typeof models.currentModelId === 'string' ? models.currentModelId : undefined }
}

/** Starts `agy` and asks it who is there, which goes to Google. It asks the model nothing. */
export async function agyStatus(limit = LIMIT_MS): Promise<AiStatus> {
  const program = await findAgy()
  if (!program) return { state: 'missing' }
  const { path: scratch, remove } = await createFolder()
  const geminiDir = path.join(scratch, 'gemini')
  await Promise.all([prepareAgySandbox(geminiDir, []), ownRepository(scratch)])
  const child = startAgyProgram(program, acpArgs(geminiDir), { cwd: scratch, env: cleanAgyEnv() })
  const client = new AcpClient(child)
  const end = Date.now() + limit
  const left = () => Math.max(1, end - Date.now())
  try {
    const hello = await client.rpc('initialize', CLIENT, left())
    const { version } = object(hello.agentInfo)
    if (isTooOld(version)) return { state: 'old' }
    if (isTooNew(version)) return { state: 'new' }
    const sess = await client.rpc('session/new', { cwd: scratch, mcpServers: [] }, left())
    await client.rpc('session/close', { sessionId: sess.sessionId }, 3000).catch(() => {})
    const { available, current } = rawModelsOf(sess)
    const { models, model } = groupAgyModels(available, current)
    return { state: 'ready', pays: 'plan', ...(models.length > 0 && { models, model }) }
  } catch (error) {
    if (isSignedOut(error)) return { state: 'signed-out' }
    if ((client.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') return { state: 'missing' }
    if (lacksFlags(client.lastStderr)) return { state: 'old' }
    console.error(`Antigravity could not be checked: ${said((error as Error).message)}`)
    return { state: 'failed' }
  } finally {
    await client.close()
    await remove().catch(() => {})
  }
}
