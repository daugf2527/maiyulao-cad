import { access, readFile } from 'node:fs/promises'
import { AiError } from '../adapter.ts'
import type { AcpClient } from './acp.ts'
import { AGY_AGENT, sandboxFiles } from './isolate.ts'

const CHECK_MS = 30_000

function refuse(why: string): never {
  console.error(`Antigravity was not used: ${why}. The hook runs with Node.js at ${process.execPath}.`)
  throw new AiError('AI_CHECK_FAILED', 'Antigravity could not be limited to the tools for the drawing, so nothing was sent.')
}

/** `agy` only says in its log that it could not take our agent, and goes on with its own. */
export async function checkAgent(geminiDir: string) {
  const log = await readFile(sandboxFiles(geminiDir).log, 'utf8').catch(() => '')
  if (!log.includes('ACP Request received: session/')) refuse('its log could not be read')
  // These two only: it also "falls back to default" for things that have nothing to do with us, such as a project.
  if (log.toLowerCase().includes(`agent "${AGY_AGENT}" not found`)) refuse('it did not take our agent')
  if (log.includes('Failed to resolve GeminiDir ')) refuse('it did not take our folder')
}

/**
 * Before anything of the person goes out: in a session of its own, `agy` gets only `word`. Our hook must run then,
 * which ends the turn before the model answers it, and `agy` must have taken our agent. Gives the new session.
 */
export async function checkSeal(client: AcpClient, geminiDir: string, cwd: string, word: string) {
  const session = await client.rpc('session/new', { cwd, mcpServers: [] }, CHECK_MS)
  const { sessionId } = session
  await checkAgent(geminiDir)
  await client.rpc('session/prompt', { sessionId, prompt: [{ type: 'text', text: word }] }, CHECK_MS)
  await access(sandboxFiles(geminiDir).checked).catch(() => refuse('it did not run our hook'))
  await client.rpc('session/close', { sessionId }, 3000).catch(() => {})
  return session
}
