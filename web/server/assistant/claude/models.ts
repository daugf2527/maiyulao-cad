import os from 'node:os'
import type { AiModel } from '../../../shared/chat.ts'
import { parseJson, type Json } from '../../cli/run.ts'
import { linesOf } from '../lines.ts'
import { startProgram, stopProgram } from './program.ts'

const ANSWER_MS = 5000
const HELLO = { type: 'control_request', request_id: 'models', request: { subtype: 'initialize' } }

const object = (value: unknown): Json => (value && typeof value === 'object' ? (value as Json) : {})
const list = (value: unknown): Json[] => (Array.isArray(value) ? value.map(object) : [])

/**
 * The models of the person's account, with their effort levels. Claude Code tells them before the first question, so
 * this costs nothing. The list is empty when it does not: an older version, or one that takes too long.
 */
export async function listModels(program: string, sealed: string[], env: Record<string, string>): Promise<AiModel[]> {
  const args = ['-p', '--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', '--no-session-persistence', ...sealed]
  const child = startProgram(program, args, { cwd: os.tmpdir(), env })
  child.once('error', () => {})
  child.stderr.resume()
  const timer = setTimeout(() => void stopProgram(child), ANSWER_MS)
  // It waits for a question after this. None comes.
  child.stdin.write(`${JSON.stringify(HELLO)}\n`)
  try {
    for await (const line of linesOf(child.stdout)) {
      const message = parseJson(line)
      if (message?.type === 'control_response') return readModels(object(object(message.response).response).models)
    }
    return []
  } finally {
    clearTimeout(timer)
    child.stdout.resume()
    void stopProgram(child)
  }
}

function readModels(value: unknown): AiModel[] {
  const all = list(value).filter(({ value: id, displayName }) => typeof id === 'string' && typeof displayName === 'string')
  // "Default" is only another name for one of the others.
  const isDouble = (model: Json) => model.value === 'default' && all.some((other) => other !== model && other.resolvedModel === model.resolvedModel)
  return all.filter((model) => !isDouble(model)).map((model) => ({
    id: String(model.value),
    name: String(model.displayName),
    efforts: model.supportsEffort === true && Array.isArray(model.supportedEffortLevels) ? model.supportedEffortLevels.map(String) : [],
    isOlder: model.overflow === true,
  }))
}
