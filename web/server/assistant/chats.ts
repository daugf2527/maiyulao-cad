import { realpathSync } from 'node:fs'
import { mkdir } from 'node:fs/promises'
import path from 'node:path'
import type { ChatEvent, ChatProblem, Question } from '../../shared/chat.ts'
import { CliError, type Json } from '../cli/run.ts'
import { createFolder, FORGOTTEN_MS, keepOnly, type Folder, type StoredDoc } from '../documents/store.ts'
import { AiError, type Adapter, type Session } from './adapter.ts'
import { CadProgram, killCadPrograms } from './cadProgram.ts'
import { claude } from './claude/run.ts'
import { killPrograms } from './claude/program.ts'
import { INSTRUCTIONS, wordsFor } from './prompt.ts'
import { openDoor, type Tool } from './toolDoor.ts'
import { shortTitle, toolsFor, type Begin } from './tools.ts'

/** Each chat has a copy of its drawing. Nobody needs this many at the same time. */
const MAX_CHATS = 12

type Chat = {
  adapter: Adapter
  /** Holds only the copy of the drawing. The CAD program sees nothing else. */
  drawing: Folder
  /** Holds what belongs to the AI program. */
  own: Folder
  program: CadProgram
  copy?: { of: string; name: string }
  session?: Session
  /** What the last answer was about. Not known after an answer that was stopped, because the AI may remember a part of it. */
  seen?: string
  /** At least one answer was complete, so there is something to lose. */
  hasAnswered?: boolean
  lastUsed: number
  answer?: { stop: AbortController; ended: Promise<unknown> }
}

const chats = new Map<string, Promise<Chat>>()
/** The same chats, for when there is no time to wait. */
const open = new Set<Chat>()
/** The end of a chat can arrive before its question. */
const ended = new Set<string>()

async function openChat(adapter: Adapter): Promise<Chat> {
  const [drawing, own] = await Promise.all([createFolder(), createFolder()])
  await mkdir(path.join(own.path, 'work'))
  const chat: Chat = { adapter, drawing, own, program: new CadProgram(drawing.path), lastUsed: Date.now() }
  open.add(chat)
  return chat
}

const workOf = (chat: Chat) => path.join(chat.own.path, 'work')

/** The page that had it is gone, or crashed and could not say so. */
async function removeOld() {
  const all = await Promise.all([...chats].map(async ([id, chat]) => ({ id, chat: await chat.catch(() => null) })))
  const idle = all.filter(({ chat }) => !chat?.answer).sort((a, b) => (a.chat?.lastUsed ?? 0) - (b.chat?.lastUsed ?? 0))
  const tooMany = Math.max(0, chats.size - MAX_CHATS)
  const old = idle.filter(({ chat }, i) => i < tooMany || !chat || chat.lastUsed < Date.now() - FORGOTTEN_MS)
  await Promise.all(old.map(({ id }) => endChat(id)))
}

async function chatFor(id: string, adapter: Adapter): Promise<Chat> {
  const known = chats.get(id)
  if (known) return known
  const opened = removeOld().then(() => openChat(adapter))
  chats.set(id, opened)
  opened.catch(() => chats.delete(id))
  return opened
}

/** Stops the answer and the programs, and deletes everything the chat left on this computer. */
export async function endChat(id: string) {
  ended.add(id)
  const chat = await chats.get(id)?.catch(() => null)
  chats.delete(id)
  if (!chat) return
  open.delete(chat)
  chat.answer?.stop.abort()
  await chat.answer?.ended
  chat.program.stop()
  chat.adapter.forget(workOf(chat))
  await Promise.all([chat.drawing.remove(), chat.own.remove()])
}

/** Nobody looks at the chat now. The next question starts the CAD program again, which takes a moment. */
export async function restChat(id: string) {
  const chat = await chats.get(id)?.catch(() => null)
  if (chat && !chat.answer) chat.program.stop()
}

/** For when the helper stops, so nothing here may take time. The folders are inside the one that `cleanUp` deletes. */
export function stopChats() {
  killPrograms()
  killCadPrograms()
  for (const chat of open) chat.adapter.forget(workOf(chat))
  open.clear()
  chats.clear()
}

/** Runs a script on the copy, and removes any file that it wrote. */
async function runScript({ program, drawing }: Chat, name: string, layout: string, code: string): Promise<Json> {
  const start = `const doc = cad.open(${JSON.stringify(name)}, ${JSON.stringify({ layout, auto_rotate: false })}); { `
  try {
    return await program.run(`${start}${code}\n}`)
  } finally {
    await keepOnly(drawing.path, name)
  }
}

const isLost = (error: unknown) => error instanceof AiError && error.code === 'AI_CHAT_LOST'

/** The AI has no use for where the files are, and on Windows that has the person's name in it. */
function withoutPaths(tool: Tool, folder: string): Tool {
  // In JSON, and in JSON inside JSON, Windows paths have more backslashes.
  const forms = [realpathSync(folder), folder].flatMap((name) => {
    const once = JSON.stringify(name).slice(1, -1)
    return [JSON.stringify(once).slice(1, -1), once, name]
  })
  const hide = (text: string) => forms.reduce((left, form) => left.replaceAll(form, '.'), text)
  return {
    ...tool,
    run: (input) => tool.run(input).then(hide, (error: unknown) => {
      throw error instanceof CliError ? new CliError(error.code, hide(error.message)) : error
    }),
  }
}

async function makeAnswer(chat: Chat, doc: StoredDoc, { question, layout, selected, model, effort, search = false }: Question, signal: AbortSignal, send: (event: ChatEvent) => void) {
  signal.throwIfAborted()
  if (chat.copy?.of !== doc.id) chat.copy = { of: doc.id, name: await chat.drawing.keepCopy(doc) }
  const { name } = chat.copy
  signal.throwIfAborted()
  // An old CLI must be found out before anything goes to the AI.
  await chat.program.start()
  signal.throwIfAborted()
  let steps = 0
  const begin: Begin = (about) => {
    const id = ++steps
    send({ type: 'step', step: { id, ...about } })
    return (failed) => send({ type: 'step-end', id, failed })
  }
  const scripts = new Set<Promise<Json>>()
  let isOver = false
  const run = async (code: string) => {
    if (isOver) throw new CliError('STOPPED', 'The answer was stopped.')
    const script = runScript(chat, name, layout, code)
    scripts.add(script)
    return script.finally(() => scripts.delete(script))
  }
  const tools = await openDoor(
    toolsFor({ doc, layout, selected, signal, run }, begin).map((tool) => withoutPaths(tool, chat.drawing.path)),
  )
  const seen = `${doc.id} ${layout}`
  try {
    const turn = {
      question: wordsFor(question, { changed: chat.session !== undefined && chat.seen !== seen, selected: selected.length, search }),
      instructions: INSTRUCTIONS, model, effort, search, session: chat.session, folder: workOf(chat), secretFile: path.join(chat.own.path, 'tools.json'), tools, signal,
      onSearch: (words: string) => begin({ tool: 'search', title: shortTitle(words) }),
      onText: (text: string) => send({ type: 'text', text }),
      onSession: (session: Session) => {
        chat.session = session
        chat.seen = undefined
      },
    }
    await chat.adapter.answer(turn).catch((error: unknown) => {
      if (!isLost(error)) throw error
      chat.session = undefined
      // Only a first answer that was stopped very early, so nothing is lost and the person need not know.
      if (!chat.hasAnswered) return chat.adapter.answer({ ...turn, session: undefined })
      chat.hasAnswered = false
      throw error
    })
    chat.seen = seen
    chat.hasAnswered = true
  } finally {
    isOver = true
    tools.close()
    // It would hold up the next question, and then clean up the folder with the name of the old copy.
    if (scripts.size > 0) chat.program.stop()
    await Promise.allSettled(scripts)
  }
}

function problemOf(error: unknown): ChatProblem {
  if (error instanceof AiError) return { code: error.code, message: error.message, resetsAt: error.resetsAt }
  if (error instanceof CliError) return { code: error.code, message: error.message }
  console.error(error)
  return { code: 'SERVER_ERROR', message: 'Something went wrong in the local helper.' }
}

/** Answers one question about one version of a drawing. `send` gets the answer piece by piece, and `end` as the last one. */
export async function askChat(doc: StoredDoc, question: Question, signal: AbortSignal, send: (event: ChatEvent) => void, adapter: Adapter = claude) {
  let done: () => void = () => {}
  let chat: Chat | undefined
  // The page then offers to start the chat again. A page that is gone does not see it.
  const refuseEnded = () => {
    if (ended.delete(question.chat)) throw new AiError('AI_CHAT_LOST', 'This chat has ended.')
  }
  try {
    signal.throwIfAborted()
    refuseEnded()
    chat = await chatFor(question.chat, adapter)
    // One answer at a time. The page asks again only after a stop, which may still be on its way.
    while (chat.answer) {
      chat.answer.stop.abort()
      await chat.answer.ended
    }
    refuseEnded()
    const stop = new AbortController()
    chat.answer = { stop, ended: new Promise<void>((resolve) => (done = resolve)) }
    chat.lastUsed = Date.now()
    await makeAnswer(chat, doc, question, AbortSignal.any([signal, stop.signal]), send)
    send({ type: 'end' })
  } catch (error) {
    // Who stopped it knows that.
    send(signal.aborted || (error as Error)?.name === 'AbortError' ? { type: 'end' } : { type: 'end', problem: problemOf(error) })
  } finally {
    if (chat) chat.answer = undefined
    done()
  }
}

export const aiStatus = (adapter: Adapter = claude) => adapter.status()
