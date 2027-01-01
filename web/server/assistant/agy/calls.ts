import type { AiTool } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import { list, object } from '../json.ts'
import { AGY_MCP_SERVER, eagerName, MCP_TOOL } from './isolate.ts'

/** Whether a tool call is one of ours, by the fields that `agy` sends: its name, and the server and tool that it calls. */
export function isOurs(call: Json, allowed: readonly AiTool[]): boolean {
  if (allowed.some((tool) => call.name === eagerName(tool))) return true
  const input = object(call.rawInput)
  return call.name === MCP_TOOL && input.ServerName === AGY_MCP_SERVER && allowed.includes(input.ToolName as AiTool)
}

/** How `agy` starts the output of a call that it did not run: refused by the hook or a permission, or not a real call. */
const NOT_RUN = ['tool call denied by pre-tool hook', 'permission check failed', 'unknown tool: ', 'invalid arguments:']

/**
 * Watches the tool calls of one answer. `agy` reports a call before the hook decides, so what counts is how it ends.
 * A call that is not ours and ran, or that may have, is told with its name.
 */
export function toolWatch(allowed: readonly AiTool[]) {
  /** Calls that are not ours and have not ended. */
  const open = new Map<string, string>()
  /** Calls that were ours when `agy` named them. A later update may send only what changed, without the name or input. */
  const ours = new Set<string>()
  return {
    /** Gives the name of the tool when it ran and must not have. */
    see(update: Json): string | undefined {
      const id = typeof update.toolCallId === 'string' ? update.toolCallId : ''
      const named = typeof update.name === 'string' && update.name !== ''
      if (isOurs(update, allowed)) {
        if (id) ours.add(id)
        return undefined
      }
      // Only an update that names no tool goes by its id: one that names another tool is told as that tool.
      if (id && !named && ours.has(id)) return undefined
      const name = named ? (update.name as string) : open.get(id)
      if (name === undefined) return update.status === 'completed' ? 'unknown' : undefined
      const { status, rawOutput } = update
      if (status === 'completed') return name
      if (status !== 'failed') {
        open.set(id, name)
        return undefined
      }
      open.delete(id)
      return typeof rawOutput === 'string' && NOT_RUN.some((start) => rawOutput.startsWith(start)) ? undefined : name
    },
    /** At the end of the answer, a call that never ended may still run. */
    unfinished: (): string | undefined => open.values().next().value,
  }
}

/** Only our own tools are allowed when `agy` asks, and only for this one time. */
export function permissionReply(params: Json, allowed: readonly AiTool[]) {
  const wanted = isOurs(object(params.toolCall), allowed) ? 'allow_once' : 'reject_once'
  const option = list(params.options).find(({ kind }) => kind === wanted)
  return { outcome: option ? { outcome: 'selected', optionId: option.optionId } : { outcome: 'cancelled' } }
}
