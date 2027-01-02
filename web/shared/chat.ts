/** What the page and the helper tell each other about the chat with an AI. */
import type { Box, DimStyle, Doc, Shape } from './types.ts'

export const MAX_QUESTION = 8000
/** As many as the page can select at once. */
export const MAX_SELECTED = 100_000

/** The files on one question. */
export const MAX_FILES = 10
/** All of them together. The AI takes 32 MB for a whole chat, and in a request the files are a third larger. */
export const MAX_FILE_BYTES = 15 * 1024 * 1024
/** In characters. A longer text would fill the memory of the AI. */
export const MAX_FILE_TEXT = 300_000
export const IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'] as const

/** A file that the person put on a question. `data` is the text itself, or base64 for the others. */
export type ChatFile = { name: string; type: (typeof IMAGE_TYPES)[number] | 'application/pdf' | 'text/plain'; data: string }

/** The tools of the AI. It has no others. `permit` is only for the AI program, which asks there before it searches the web. */
export type AiTool = 'look' | 'ask' | 'show' | 'draw' | 'ask_person' | 'permit'

/** What a script is for, which is only for the icon in the chat. */
export const STEP_KINDS = ['count', 'measure', 'read', 'check'] as const

/** One use of a tool, or one search on the web. `title` is in the words of the AI, so it is only ever shown as text. */
export type Step = { id: number; tool: 'look' | 'ask' | 'show' | 'draw' | 'search'; kind?: (typeof STEP_KINDS)[number]; title?: string }

/** A place that the AI points at. The helper found it in this version of the drawing, on this sheet. */
export type Shown = {
  docId: string
  layout: string
  box: Box
  /** The objects to select. None for a room or an area, or when they are too many. */
  handles: string[]
  /** How many objects it is about, also when they are too many to select. */
  count?: number
  /** How many of the objects that the AI named are not there. */
  missing?: number
  /** Its number in the list of rooms. */
  room?: number
  /** The layer that it is about. */
  layer?: string
}

/** A new object that the AI draws. `n` is its number in the draft. */
export type DraftStep = { n: number; layer: string; shape: Shape; /** The style of this dimension, when the drawing does not have it yet. */ newStyle?: DimStyle }

/** What one use of `draw` added to the draft, and what it could not. Only the first few of those have a name. */
export type Drawn = { steps: number; refused: number; names?: { type: string; layer?: string }[] }
/**
 * The new version when the draft was kept, with the numbers of the steps that are in it. Undo gives nothing, except when
 * it came after a Keep whose version somebody opened: that version stays, and the answer is the same as for the Keep.
 */
export type DraftResult = { doc?: Doc; steps?: number[] }

export type Choice = { name: string; detail?: string; recommended?: boolean }
/** Something that the AI wants to know. Without choices, it is a question for yes or no. */
export type PersonQuestion = { question: string; choices: Choice[]; several: boolean }
/** The answer waits until the person replies. The words are those of the AI, so they are only ever shown as text. */
export type Request = { id: string } & ({ kind: 'questions'; questions: PersonQuestion[] } | { kind: 'search'; words: string } | { kind: 'more'; /** So many objects are in the draft, and the AI wants to draw more. */ drawn: number })
export const PERMISSIONS = ['no', 'once', 'always'] as const
/** For each question what the person chose or wrote, or null when they skipped it. */
export type Reply = { answers: (string[] | null)[] } | { permission: (typeof PERMISSIONS)[number] }

export type AiModel = {
  id: string
  name: string
  /** How hard it can think, from little to much. Empty when it has no such choice. */
  efforts: string[]
  /** A newer one of the same kind is in the list too. */
  isOlder: boolean
}

export const PROGRAMS = ['claude', 'agy'] as const
export type ProgramId = (typeof PROGRAMS)[number]
export const isProgram = (value: unknown): value is ProgramId =>
  typeof value === 'string' && (PROGRAMS as readonly string[]).includes(value)

export const ANTHROPIC = 'Anthropic'
export const ANTIGRAVITY = 'Google Antigravity'
/** What each program is called: `short` for the AI in a sentence, `long` for the program. Names are the same in every language. */
export const AI_NAMES: Record<ProgramId, { short: string; long: string }> = {
  claude: { short: 'Claude', long: 'Claude Code' },
  agy: { short: 'Antigravity', long: 'Antigravity' },
}

/** What a program can do in this chat. Antigravity cannot ask before a web search, and `agy` drops PDF files without a word. */
export const CAN: Record<ProgramId, { search: boolean; pdf: boolean }> = {
  claude: { search: true, pdf: true },
  agy: { search: false, pdf: false },
}

/**
 * `unchecked` is installed, but not asked yet, because asking goes to its service. `failed` could not be asked, and
 * `old` is too old for this page.
 */
export type AiState = 'ready' | 'missing' | 'signed-out' | 'unchecked' | 'failed' | 'old' | 'new'

export type ProgramStatus = {
  id: ProgramId
  name: string
  service: string
  state: AiState
  /** Who pays: a plan, or the person for each use. Not known for another service or an older program. */
  pays?: 'plan' | 'use'
  /** Where the AI runs when the person's own settings send it to another service, such as a company's gateway. */
  runsOn?: string
  /** What the person can choose from, as the AI program itself tells. Without a list there is no choice. */
  models?: AiModel[]
  /** The one to use when the person has not chosen. */
  model?: string
}

export type AiStatus = {
  state: AiState
  /** Who pays: a plan of Claude, or the person for each use. Not known for another service or an older program. */
  pays?: 'plan' | 'use'
  /** Where the AI runs when the person's own settings send it to another service, such as a company's gateway. */
  runsOn?: string
  /** What the person can choose from, as the AI program itself tells. Without a list there is no choice. */
  models?: AiModel[]
  /** The one to use when the person has not chosen. */
  model?: string
  /** Active program chosen by the helper when several are registered. */
  program?: ProgramId
  /** Status of every registered AI program. */
  programs?: ProgramStatus[]
}

/** The ways to sign in. Every one belongs to its AI program, and the page never sees a password or a key. */
export const SIGN_INS = ['plan', 'console', 'google'] as const
export type SignIn = (typeof SIGN_INS)[number]

export type ProgramChoice = { model?: string; effort?: string }

/** What the person chose, for every browser on this computer. Never a password, a key or who is signed in. */
export type AiSettings = {
  /** Which AI program the person chose. Absent means pick a ready one. */
  program?: ProgramId
  /** The services that the person agreed to send to. */
  agreed: string[]
  search: boolean
  model?: string
  effort?: string
  /** Per-program model and effort choices. */
  choices?: Partial<Record<ProgramId, ProgramChoice>>
}
/** Only what changes. Null takes the choice back. */
export type SettingsChange = { program?: ProgramId; agree?: string; search?: boolean; model?: string; effort?: string | null }

/** The page names this many of the questions before. The newest one that the helper knows is enough. */
export const MAX_KEPT = 100

export type Question = {
  /** Made by the page, one for each chat. */
  chat: string
  /** Made by the page, a new one for each time that a question is sent. */
  turn: string
  /** The turns before this question that still count, oldest first. The AI remembers nothing of any other. */
  after: string[]
  /** Which AI program answers this question. Defaults to Claude Code when omitted. */
  program?: ProgramId
  /** The service the person agreed to use for this question. */
  service: string
  question: string
  layout: string
  /** Handles of the selected objects. */
  selected: string[]
  /** Names from `AiStatus.models`. Without them, the AI program decides. */
  model?: string
  effort?: string
  /** The person allows the AI to search the web for this answer. */
  search?: boolean
  /** The page can show a draft. Without this, the AI cannot draw. */
  draws?: boolean
  files?: ChatFile[]
}

/** The answer comes as lines, each with one of these. The last one is always `end`. */
export type ChatEvent =
  | { type: 'text'; text: string }
  | { type: 'step'; step: Step }
  | { type: 'step-end'; id: number; failed: boolean; shown?: Shown; drawn?: Drawn }
  /** The AI drew these in its draft. They come while it still writes. */
  | { type: 'draw'; draft: string; steps: DraftStep[] }
  /** These are not in the draft after all. With a problem, the CLI refused them. */
  | { type: 'draw-gone'; draft: string; steps: number[]; problem?: ChatProblem }
  /** The answer is over, and the person decides about what is in this draft. */
  | { type: 'draft'; draft: string; steps: number }
  | { type: 'request'; request: Request }
  /** The AI does not wait for a reply any more, with or without one. */
  | { type: 'request-end'; id: string; reply?: Reply }
  /** `cost` is in US dollars, as the AI program estimates it. */
  | { type: 'end'; problem?: ChatProblem; cost?: number }

/** `code` has its words in the page's languages. `message` is the English one. `resetsAt` is in milliseconds. */
export type ChatProblem = { code: string; message: string; resetsAt?: number }
