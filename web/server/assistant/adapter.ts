import type { AiStatus, AiTool, ChatFile, SignIn } from '../../shared/chat.ts'
import { CliError } from '../cli/run.ts'

/** A problem with the AI that the page can explain. */
export class AiError extends CliError {
  readonly resetsAt?: number

  constructor(code: string, message: string, resetsAt?: number) {
    super(code, message, 503)
    this.resetsAt = resetsAt
  }
}

/** Where the AI finds its tools: an MCP server on this computer that is there for one answer only. */
export type ToolDoor = { url: string; key: string; /** Those that the AI itself may use. */ names: AiTool[] }

/** The AI's own memory of a chat, by its own name for it. Without one, the chat is new. `spent` is what it cost until its end, in US dollars. */
export type Session = { id: string; spent?: number }

export type Turn = {
  question: string
  files: ChatFile[]
  /** Where the person agreed to send it. The adapter must not send it anywhere else. */
  service: string
  instructions: string
  model?: string
  effort?: string
  /** Allows web search, and nothing else of the web. Without it, the program must not have any. Each search has to ask the person first. */
  search: boolean
  /** Asks the person before a web search runs. Absent when web search is off. */
  allowSearch?: (words: string, gone: AbortSignal) => Promise<boolean>
  /** What the earlier answers left behind. It must stay as it is, because the person can go back to it: the answer goes into a copy. */
  session?: Session
  /** An empty folder that belongs to this chat. The AI program starts there. */
  folder: string
  /** A file that only this person can read, for the way to the tools. It must not be in `folder`. */
  secretFile: string
  tools: ToolDoor
  /** Until when the person had something to reply to, which can take as long as they like. That is now while it still waits. */
  askedUntil: () => number
  /** Stops the answer. The program is gone when `answer` ends. */
  signal: AbortSignal
  /** The next words of the answer. The tools tell by themselves when they are used. */
  onText: (text: string) => void
  /** The AI writes the input of one of our tools, piece by piece. `use` is the same for all pieces of one input. */
  onInput?: (tool: AiTool, use: string, piece: string) => void
  /** The AI searches the web. Gives what to call when the search ends. */
  onSearch: (words: string) => (failed: boolean) => void
  /** Called as soon as the program names the copy, so a chat can also go on after an answer that was stopped. And again when it knows the cost. */
  onSession: (session: Session) => void
  /** What this answer cost in US dollars, as the program estimates it. */
  onCost: (cost: number) => void
}

/**
 * One way to an AI. The rest of the helper only knows this shape, so another program needs one more folder like
 * `claude/` and nothing else. An adapter must start its program without any tools but the ones in `Turn.tools`, and web search when `Turn.search` says so.
 */
export type Adapter = {
  /** Asks the AI nothing, so it costs nothing. */
  status: () => Promise<AiStatus>
  /** For a program whose `status` goes to its service: whether it is there, without starting it. */
  installed?: () => Promise<boolean>
  /** Starts the program's own sign-in, and ends when the person is signed in. Throws an `AiError` when that did not work. */
  signIn: (way: SignIn, signal: AbortSignal) => Promise<void>
  /** Ends when the answer is complete. Throws an `AiError` for a problem the page can explain. */
  answer: (turn: Turn) => Promise<void>
  /** Deletes what the program kept of the chats in this folder. It may still run when the helper stops. */
  forget: (folder: string) => void
}
