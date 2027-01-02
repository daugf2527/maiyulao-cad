import type { Json } from '../../cli/run.ts'
import { AiError, type ToolDoor, type Turn } from '../adapter.ts'
import { list, object } from '../json.ts'
import { AGY_MCP_SERVER, eagerName, MCP_TOOL } from './isolate.ts'

/** What goes with the question. A PDF is refused before this, and never dropped. */
export function promptBlocksOf({ question, files }: Pick<Turn, 'question' | 'files'>): Json[] {
  const blocks: Json[] = files.flatMap(({ name, type, data }): Json[] => {
    if (type === 'application/pdf') throw new AiError('AI_NO_PDF', 'Antigravity cannot read PDF files.')
    if (type === 'text/plain') return [{ type: 'text', text: `Attached file "${name}":\n${data}` }]
    return [{ type: 'text', text: `Picture "${name}":` }, { type: 'image', data, mimeType: type }]
  })
  return [...blocks, { type: 'text', text: question }]
}

/** How long the tool server on this computer may take to list its tools. */
const GUIDE_MS = 20_000

/**
 * Our agent has one tool for every tool server, so the model learns from these words what it can call and how.
 * The list comes from the tool server itself. `signal` stops the wait, and so does `limit`.
 */
export async function toolGuide({ url, key, names }: ToolDoor, signal: AbortSignal, limit = GUIDE_MS): Promise<string> {
  const answer = await fetch(url, {
    method: 'POST',
    headers: { authorization: `Bearer ${key}`, 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
    signal: AbortSignal.any([signal, AbortSignal.timeout(limit)]),
  })
  const tools = list(object(((await answer.json()) as Json).result).tools).filter(({ name }) => (names as string[]).includes(String(name)))
  return [
    'How to use your tools',
    `When a tool named ${eagerName('<name>')} is offered to you, call that. Otherwise every tool named above is called with ${MCP_TOOL}: ServerName "${AGY_MCP_SERVER}", ToolName its name, Arguments an object that fits its schema.`,
    'You have no web search, and you cannot read PDF files.',
    ...tools.map(({ name, description, inputSchema }) => JSON.stringify({ name, description, inputSchema })),
  ].join('\n')
}
