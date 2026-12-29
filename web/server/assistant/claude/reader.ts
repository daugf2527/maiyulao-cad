// The way of reading follows Kinemate, packages/ai/src/claude/reader.ts and read-errors.ts. Copyright 2026 Yi Xian and
// Kinemate contributors. Licensed under the Apache License, Version 2.0. See LICENSE-APACHE in this folder.
// Changed: reads the text piece by piece, and has no price list.
import type { AiTool } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'
import { AiError } from '../adapter.ts'
import { list, object } from '../json.ts'

/** The name of our tools in Claude Code. A tool is then called `mcp__drawing__look`. */
export const SERVER = 'drawing'
const PREFIX = `mcp__${SERVER}__`
/** Claude Code's own web search. It gives short pieces of pages, and opens none of them for the AI to read. */
export const SEARCH = 'WebSearch'
export const toolName = (tool: AiTool) => PREFIX + tool

const text = (value: unknown) => (typeof value === 'string' ? value : '')

const TOO_OLD = /requires? (?:a )?newer|or newer is required|unknown option/i

/** Words of the answer, or a search that starts or ends. */
type Said = string | { search: string; words: string } | { search: string; failed: boolean } | { tool: AiTool; use: string; piece: string }

/** Turns what Claude Code prints, one message on each line, into the words of the answer. */
export class Reader {
  /** Set when Claude Code said that the answer is complete. */
  done = false
  session?: string
  /** In US dollars. Claude Code tells it with the last line, also when the answer failed. */
  cost?: number
  private readonly tools: AiTool[]
  /** The pieces of the message that is being written. The whole message comes after its pieces, and must not be shown twice. */
  private message = { id: '', pieces: '', whole: '' }
  private wroteText = false
  /** The tool that the AI writes the input of now. */
  private using?: { tool: AiTool; use: string }
  private newBlock = false
  private limit?: { resetsAt?: number }
  private problem?: string

  private readonly search: boolean

  constructor(tools: AiTool[], search = false) {
    this.tools = tools
    this.search = search
  }

  /** Throws an `AiError` when Claude Code says that it cannot answer. */
  read(line: Json): Said[] {
    // Something that another agent of Claude Code says. There are none, but it would not be the answer.
    if (line.parent_tool_use_id) return []
    if (line.type === 'system' && line.subtype === 'init') this.start(line)
    if (line.type === 'stream_event') return this.piece(object(line.event))
    if (line.type === 'assistant') return this.whole(line)
    if (line.type === 'user') return this.searched(line)
    if (line.type === 'rate_limit_event') this.readLimit(object(line.rate_limit_info))
    if (line.type === 'result') this.end(line)
    return []
  }

  /** Our tools are there, and no others. The question may already be on its way, but nothing can be used yet. */
  private start(line: Json) {
    this.session = text(line.session_id) || undefined
    const needed = this.tools.map(toolName)
    // Some services have no web search, and the answer can do without.
    const allowed = new Set([...needed, ...(this.search ? [SEARCH] : [])])
    const found = Array.isArray(line.tools) ? line.tools.map(String) : []
    if (found.some((tool) => !allowed.has(tool))) {
      throw new AiError('AI_NOT_SEALED', `Claude Code has tools that it must not have here: ${found.filter((tool) => !allowed.has(tool)).join(', ')}`)
    }
    if (!needed.every((tool) => found.includes(tool))) throw new AiError('AI_FAILED', 'Claude Code did not get the tools for the drawing.')
  }

  private show(piece: string): Said[] {
    if (!piece) return []
    // Words before and after a look at the drawing are two paragraphs.
    const gap = this.newBlock && this.wroteText ? '\n\n' : ''
    this.newBlock = false
    this.wroteText = true
    return [gap + piece]
  }

  private piece(event: Json): Said[] {
    if (event.type === 'message_start') this.message = { id: text(object(event.message).id), pieces: '', whole: '' }
    if (event.type === 'content_block_start') {
      this.newBlock = true
      const { type, name, id } = object(event.content_block)
      const tool = type === 'tool_use' ? this.tools.find((one) => toolName(one) === name) : undefined
      this.using = tool && { tool, use: text(id) }
    }
    if (event.type !== 'content_block_delta') return []
    const delta = object(event.delta)
    if (delta.type === 'input_json_delta') return this.using && delta.partial_json ? [{ ...this.using, piece: text(delta.partial_json) }] : []
    if (delta.type !== 'text_delta') return []
    this.message.pieces += text(delta.text)
    return this.show(text(delta.text))
  }

  private whole(line: Json): Said[] {
    const message = object(line.message)
    if (line.error) {
      // Claude Code writes its own errors as if the AI said them.
      this.problem = text(line.error)
      return []
    }
    if (text(message.id) !== this.message.id) this.message = { id: text(message.id), pieces: '', whole: '' }
    return list(message.content).flatMap((block): Said[] => {
      if (block.type === 'tool_use' && block.name === SEARCH) return [{ search: text(block.id), words: text(object(block.input).query) }]
      if (block.type !== 'text') return []
      const before = this.message.whole.length
      this.message.whole += text(block.text)
      // Only what did not come in pieces, such as from a service that cannot send them.
      const missing = this.message.whole.slice(Math.max(before, this.message.pieces.length))
      this.message.pieces += missing
      if (missing.length === text(block.text).length) this.newBlock = true
      return this.show(missing)
    })
  }

  /** The answers of the tools come as if the person said them. Ours tell about themselves. */
  private searched(line: Json): Said[] {
    return list(object(line.message).content)
      .filter(({ type }) => type === 'tool_result')
      .map((block) => ({ search: text(block.tool_use_id), failed: block.is_error === true }))
  }

  private readLimit(info: Json) {
    if (info.status === 'rejected') this.limit = { resetsAt: typeof info.resetsAt === 'number' ? info.resetsAt * 1000 : undefined }
  }

  private end(line: Json) {
    if (typeof line.total_cost_usd === 'number' && line.total_cost_usd > 0) this.cost = line.total_cost_usd
    if (!line.is_error) {
      this.done = true
      return
    }
    const said = text(line.result) || (Array.isArray(line.errors) ? line.errors.map(String).join(' ') : '')
    if (line.startup_failure_reason === 'resume_target_not_found' || /No conversation found/i.test(said)) {
      throw new AiError('AI_CHAT_LOST', 'Claude Code no longer has this chat.')
    }
    throw this.limit || this.problem === 'rate_limit' ? new AiError('AI_LIMIT', 'The limit of the plan is reached.', this.limit?.resetsAt) : problemOf(said, this.problem)
  }
}

export function problemOf(said: string, problem?: string): AiError {
  if (problem === 'authentication_failed' || /not logged in|\/login/i.test(said)) return new AiError('AI_SIGNED_OUT', 'Claude Code is not signed in.')
  if (problem === 'billing_error') return new AiError('AI_BILLING', 'There is a problem with the payment for the AI.')
  if (/issue with the selected model/i.test(said)) return new AiError('AI_MODEL', 'This model cannot be used.')
  if (/prompt is too long|request too large|maximum of \d+ (?:PDF )?pages|could not process (?:image|pdf)|PDF specified|(?:PDF|image)(?: was)? too large/i.test(said)) return new AiError('AI_TOO_MUCH', 'The AI could not take these files.')
  if (TOO_OLD.test(said)) return new AiError('AI_TOO_OLD', 'Claude Code is too old for this.')
  // The page has only general words for this, so the reason goes to the terminal.
  console.error(`Claude Code: ${said.trim().slice(0, 500).replace(/\S+@\S+/g, '…') || 'no answer'}`)
  return new AiError('AI_FAILED', 'Claude Code stopped without an answer.')
}
