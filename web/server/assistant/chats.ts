import { mkdir } from 'node:fs/promises'
import path from 'node:path'
import { CAN, type AiStatus, type AiTool, type ChatEvent, type ChatProblem, type DraftResult, type ProgramId, type ProgramStatus, type Question, type Reply, type SignIn } from '../../shared/chat.ts'
import { CliError } from '../cli/run.ts'
import { createFolder, FORGOTTEN_MS, hasDoc, removeDoc, summary, type Folder, type StoredDoc } from '../documents/store.ts'
import { AiError, type Session } from './adapter.ts'
import { CadProgram, cadProgramsGone, cadProgramsLeft, killCadPrograms } from './cadProgram.ts'
import type { Draft } from './draw/draft.ts'
import { drawingFor } from './draw/tool.ts'
import { forgetUntil, lastBegun, type Memory } from './memory.ts'
import { personFor, type Waiting } from './person.ts'
import { instructionsFor, wordsFor } from './prompt.ts'
import { allProgramsGone, allProgramsLeft, forgetAll, harnessOf, killAllPrograms } from './registry.ts'
import { scriptsOf } from './scripts.ts'
import { forgetStatuses, programStatus, readStatus, statusOf } from './statuses.ts'
import { openDoor } from './toolDoor.ts'
import { shortTitle, toolsFor, type Begin } from './tools.ts'
import { withoutPaths } from './withoutPaths.ts'

/** Each chat has a copy of its drawing and two programs. Nobody needs this many at the same time. */
const MAX_CHATS = 12

type Chat = Waiting & {
  id: string
  /** Holds only the copy of the drawing. The CAD program sees nothing else. */
  drawing: Folder
  /** Holds what belongs to the AI program. */
  own: Folder
  program: CadProgram
  copy?: { of: string; name: string }
  /** By the turn that the page made. Also those that the person went back from: the page brings them back when a new answer does not begin. */
  memories: Map<string, Memory>
  /** Which AI program owns the stored sessions in `memories`. Switching programs clears them. */
  programId?: ProgramId
  lastUsed: number
  /** What the AI drew, until the person keeps it or not. */
  draft?: Draft
  /** The question in which the AI drew the draft. */
  drewIn?: Memory
  /** What the person did with the last draft, for the next question. After Keep, `kept` tells it. */
  decided?: 'undone'
  /** The last Keep. Its answer may not reach the page, which then asks again. */
  kept?: { draft: string; doc: string; last: number; done: Promise<{ doc: StoredDoc; steps: number[] }> }
  answer?: { stop: AbortController; ended: Promise<unknown> }
}

const chats = new Map<string, Promise<Chat>>()
/** The same chats, for when there is no time to wait. */
const open = new Set<Chat>()
/** The questions that somebody still waits for, from the first moment on. Their chats must stay. */
const asked = new Set<Question>()
/** Chats that are being deleted. They still use the computer. */
const ending = new Set<Promise<void>>()
/** The end of a chat can arrive before its question. Only the last ones matter. */
const ended = new Set<string>()
const MAX_ENDED = 1000
/** Answers that are not over yet, each with what stops it. Also those whose chat is not there yet or was taken away. */
const answering = new Map<Promise<void>, AbortController>()
/** How many `closeChats` are not over. Meanwhile nothing new starts, so that what they wait for comes to an end. */
let closing = 0
const CLOSE_MS = 10_000
const stopping = () => new CliError('HELPER_DOWN', 'The local helper is stopping.', 503)

async function openChat(id: string): Promise<Chat> {
  const [drawing, own] = await Promise.all([createFolder(), createFolder()])
  await mkdir(path.join(own.path, 'work'))
  const chat: Chat = { id, drawing, own, program: new CadProgram(drawing.path), memories: new Map(), lastUsed: Date.now(), requests: new Map(), askedUntil: 0 }
  open.add(chat)
  return chat
}

const workOf = (chat: Chat) => path.join(chat.own.path, 'work')

/**
 * Makes place for one more chat: ends the ones that nobody came back to, and the oldest ones when all places are taken.
 * A chat with a question, or with a draft that somebody may still keep, is never ended for another one. Must take the places before it waits for anything, so two chats
 * that open at the same time do not count on the same place.
 */
async function makeRoom() {
  const busy = new Set([...asked].map(({ chat }) => chat))
  const isForgotten = ({ lastUsed }: Chat) => lastUsed < Date.now() - FORGOTTEN_MS
  const idle = [...open].filter((chat) => chats.has(chat.id) && !busy.has(chat.id) && (!chat.draft || isForgotten(chat))).sort((a, b) => a.lastUsed - b.lastUsed)
  const tooMany = chats.size + 1 - MAX_CHATS
  if (tooMany > idle.length) throw new AiError('AI_TOO_MANY', `${MAX_CHATS} chats are answering now or have a draft. Please wait until one is ready, or decide about a draft.`)
  for (const [i, chat] of idle.entries()) if (i < tooMany || isForgotten(chat)) void endChat(chat.id).catch(() => {})
  // Also those that the page ended. A folder that cannot be deleted now is no reason to refuse a new chat. It goes when the helper stops.
  await Promise.allSettled(ending)
}

function chatFor(id: string): Promise<Chat> {
  const known = chats.get(id)
  if (known) return known
  const opened = makeRoom().then(() => openChat(id))
  chats.set(id, opened)
  opened.catch(() => chats.get(id) === opened && chats.delete(id))
  return opened
}

async function close(opened: Promise<Chat>) {
  const chat = await opened.catch(() => null)
  if (!chat) return
  open.delete(chat)
  chat.answer?.stop.abort()
  await chat.answer?.ended
  await dropDraft(chat)
  await chat.program.stop()
  forgetAll(workOf(chat))
  await Promise.all([chat.drawing.remove(), chat.own.remove()])
}

/** Stops the answer and the programs, and deletes everything the chat left on this computer. */
export async function endChat(id: string) {
  ended.add(id)
  const [oldest] = ended
  if (oldest && ended.size > MAX_ENDED) ended.delete(oldest)
  const opened = chats.get(id)
  if (!opened) return
  chats.delete(id)
  const closing = close(opened)
  ending.add(closing)
  await closing.finally(() => ending.delete(closing))
}

/** Nobody looks at the chat now. The next question starts the CAD program again, which takes a moment. */
export async function restChat(id: string) {
  const chat = await chats.get(id)?.catch(() => null)
  if (chat && !chat.answer) await chat.program.stop()
}

async function dropDraft(chat: Chat) {
  const { draft } = chat
  chat.draft = undefined
  await draft?.discard()
}

async function keepDraft(chat: Chat, draft: Draft, last: number) {
  const kept = await draft.keep(last).catch(async (error: unknown) => {
    // The person can try again, as long as nothing came in between.
    if (open.has(chat) && !chat.answer && !chat.draft) chat.draft = draft
    else await draft.discard()
    throw error
  })
  if (open.has(chat)) return kept
  await removeDoc(kept.doc.id)
  throw gone()
}
const gone = () => new CliError('DRAFT_GONE', 'This draft is not there any more.')
const old = () => new CliError('DRAFT_OLD', 'The drawing was changed after this draft began.')

/** The person decided about a draft. Keeping it gives the new version of the drawing, which must still be the one it was made for. */
export async function decide(id: string, draftId: string, keep?: { doc: string; last: number }): Promise<DraftResult> {
  const chat = await chats.get(id)?.catch(() => null)
  // The person may have stopped the answer just now, and the draft is only there when that is done.
  await chat?.answer?.ended
  if (!chat) throw gone()
  const { draft } = chat
  if (draft?.id === draftId) {
    if (!keep) {
      chat.decided = 'undone'
      await dropDraft(chat)
      return {}
    }
    if (draft.base.id !== keep.doc) throw old()
    // The next question must not find it.
    chat.draft = undefined
    chat.kept = { draft: draftId, ...keep, done: keepDraft(chat, draft, keep.last) }
  }
  const { kept } = chat
  // Without a draft, the answer to Keep did not reach the page, and the person decides again.
  if (kept?.draft !== draftId) throw gone()
  // Only the same Keep again gets its answer, and never that of one for another version or for fewer objects.
  if (keep && (kept.doc !== keep.doc || kept.last !== keep.last)) throw old()
  const { doc, steps } = await kept.done
  if (!keep) {
    // A version that somebody opened is their drawing now, and a late Undo must not take it away. The page must see that it stays.
    if (doc.isOpened) return hasDoc(doc.id) ? { doc: summary(doc), steps } : {}
    chat.kept = undefined
    chat.decided = 'undone'
    await removeDoc(doc.id)
    return {}
  }
  if (!hasDoc(doc.id)) throw gone()
  return { doc: summary(doc), steps }
}

/** The person replied to something that the AI asked. */
export async function replyTo(id: string, asked: string, reply: Reply) {
  const chat = await chats.get(id)?.catch(() => null)
  const request = chat?.requests.get(asked)
  if (!request || ('permission' in reply) === (request.kind === 'questions')) throw new CliError('BAD_REQUEST', 'Nothing waits for this reply.')
  request.reply(reply)
}

/**
 * For when the helper stops, so nothing here may take time. The folders are inside the one that `cleanUp` deletes.
 * Programs that are killed now can still write for a moment, and answers that were on their way go on, so a folder that
 * must be gone afterwards needs `closeChats` instead.
 */
export function stopChats() {
  killAllPrograms()
  killCadPrograms()
  for (const chat of open) forgetAll(workOf(chat))
  open.clear()
  chats.clear()
}

/**
 * Stops every answer and chat, and ends when nothing that they started is there any more: no answer that could start a
 * program, and no program, also none that tidies up after a chat. Only then may their folders be deleted. Questions that
 * come meanwhile are refused. Fails with what is still there after `within` milliseconds, and the rest still goes on.
 */
export async function closeChats(within = CLOSE_MS) {
  closing++
  const closed = closeAll().finally(() => closing--)
  let timer: NodeJS.Timeout | undefined
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      const pids = [...allProgramsLeft(), ...cadProgramsLeft()]
      reject(new Error(`The chats did not stop within ${within} ms. Still there: ${answering.size} answers, programs ${pids.join(', ') || 'none'}.`))
    }, within)
  })
  try {
    await Promise.race([closed, late])
  } finally {
    clearTimeout(timer)
  }
}

async function closeAll() {
  // An answer can start programs until it is over, so the answers end first.
  while (answering.size > 0) {
    for (const stop of answering.values()) stop.abort()
    await Promise.allSettled(answering.keys())
  }
  await Promise.allSettled([...chats.keys()].map(endChat))
  await Promise.allSettled(ending)
  // What is left only asked about the AI programs themselves, and nobody waits for that now.
  killAllPrograms()
  await Promise.all([allProgramsGone(), cadProgramsGone()])
}

/** `program` is the one that the page wants to know about. See `programStatus`. */
export async function aiStatus(preferred?: ProgramId): Promise<AiStatus> {
  if (closing > 0) throw stopping()
  return readStatus(preferred)
}

const isOffered = (program: ProgramStatus | undefined, { model, effort }: Pick<Question, 'model' | 'effort'>) => {
  const chosen = program?.models?.find(({ id }) => id === model)
  return !program?.models || (chosen !== undefined && (!effort || chosen.efforts.includes(effort)))
}

/** Lets only through what the person can choose from. Without a list, the AI program itself says what is wrong. */
async function withModel(question: Question): Promise<Question> {
  const harness = harnessOf(question.program)
  const choose = (program: ProgramStatus | undefined) => ({ ...question, program: harness.id, model: question.model ?? program?.model })
  let current = statusOf(harness.id)
  // The list may have changed since the page got it.
  if (!current || !isOffered(current, choose(current))) {
    if (closing > 0) throw stopping()
    current = await programStatus(harness, harness.id)
    // A different service can offer different models. Ask for agreement before asking for another model.
    if (current && (current.runsOn ?? harness.service) !== question.service) {
      throw new AiError('AI_OTHER_SERVICE', `${harness.name} now uses another service.`)
    }
  }
  const chosen = choose(current)
  if (!isOffered(current, chosen)) throw new AiError('AI_MODEL', 'This model cannot be used.')
  return chosen
}

const isLost = (error: unknown) => error instanceof AiError && error.code === 'AI_CHAT_LOST'

/** `memory` is `one` or comes after it, so the AI remembers what happened in `one`. */
function isWithin(memory: Memory | undefined, one: Memory) {
  for (let found = memory; found; found = found.before) if (found === one) return true
  return false
}

async function makeAnswer(chat: Chat, doc: StoredDoc, { turn: id, after, program, question, layout, selected, service, model, effort, search = false, draws = false, files = [] }: Question, signal: AbortSignal, send: (event: ChatEvent) => void, onCost: (cost: number) => void) {
  signal.throwIfAborted()
  const harness = harnessOf(program)
  const can = CAN[harness.id]
  // Refused before anything goes out: the program would drop them without a word.
  if (!can.pdf && files.some(({ type }) => type === 'application/pdf')) throw new AiError('AI_NO_PDF', `${harness.name} cannot read PDF files.`)
  // A request can ask for a search also where the page shows no switch.
  search &&= can.search
  // Never pass one harness's session ID into another harness.
  if (chat.programId && chat.programId !== harness.id) chat.memories.clear()
  chat.programId = harness.id
  const before = after.findLast((earlier) => chat.memories.has(earlier))
  const memory: Memory = { before: before === undefined ? undefined : chat.memories.get(before) }
  // Only a question that is asked again finds one: the page wants a decision before any other. The AI must hear that it
  // is gone when this answer goes on after the one that drew it, but not when that question is asked again, because then
  // it never drew it. Decided here, because also an answer that fails before it begins takes the draft away.
  if (chat.draft && chat.drewIn && isWithin(lastBegun(memory.before), chat.drewIn)) {
    chat.kept = undefined
    chat.decided = 'undone'
  }
  await dropDraft(chat)
  if (chat.copy?.of !== doc.id) chat.copy = { of: doc.id, name: await chat.drawing.keepCopy(doc) }
  const { name } = chat.copy
  // An old CLI must be found out before anything goes to the AI.
  await chat.program.start(signal)
  let steps = 0
  const begin: Begin = (about) => {
    const id = ++steps
    send({ type: 'step', step: { id, ...about } })
    return (failed, shown, drawn) => send({ type: 'step-end', id, failed, ...(shown && { shown }), ...(drawn && { drawn }) })
  }
  const over = new AbortController()
  const person = personFor(chat, search, AbortSignal.any([signal, over.signal]), send)
  const scripts = scriptsOf(chat.program, chat.drawing, name, layout)
  const drawing = drawingFor(doc, layout, begin, send, scripts.run, person.allowMore, signal)
  const tools = await openDoor(
    [...toolsFor({ doc, layout, selected, signal, run: scripts.run }, begin, person), ...(draws ? [drawing.tool] : [])].map((tool) => withoutPaths(tool, chat.drawing.path, path.dirname(chat.drawing.path))),
  )
  const seen = `${doc.id} ${layout}`
  chat.memories.set(id, memory)
  // After Keep, the person may have undone it, or gone back to a version before it.
  const kept = await chat.kept?.done.catch(() => undefined)
  const decided = kept ? (doc.line.includes(kept.doc.id) ? 'kept' : 'undone') : chat.decided
  const answerAfter = async (from: Memory | undefined): Promise<void> => {
    const turn = {
      question: wordsFor(question, { changed: from !== undefined && from.seen !== seen, selected: selected.length, decided, search, canSearch: can.search, files: files.length }),
      files, service, askedUntil: () => (chat.requests.size > 0 ? Date.now() : chat.askedUntil), instructions: instructionsFor(draws), model, effort, search, allowSearch: person.allowSearch, session: from?.session, folder: workOf(chat), secretFile: path.join(chat.own.path, 'tools.json'), tools, signal,
      onSearch: (words: string) => begin({ tool: 'search', title: shortTitle(words) }),
      onCost,
      onInput: (tool: AiTool, use: string, piece: string) => tool === 'draw' && drawing.onPiece(use, piece),
      onText: (text: string) => send({ type: 'text', text }),
      onSession: (session: Session) => {
        memory.session = session
        // A question refused before the session starts has not told the AI about Keep or Undo.
        chat.kept = chat.decided = undefined
      },
    }
    try {
      await harness.adapter.answer(turn)
    } catch (error) {
      if (!from || !isLost(error)) throw error
      // An answer that was stopped very early may not be saved. Nothing is lost then, and the person need not know.
      if (!from.isComplete) return answerAfter(lastBegun(from.before))
      // The next try starts again from nothing. What came after this place stays, because the page shows it again.
      forgetUntil(from)
      throw error
    }
  }
  try {
    await answerAfter(lastBegun(memory.before))
    memory.seen = seen
    memory.isComplete = true
  } catch (error) {
    // The session holds what the AI could not take, so every answer that goes on in it would fail too.
    if (error instanceof AiError && error.code === 'AI_TOO_MUCH') memory.session = undefined
    throw error
  } finally {
    // Also ends what still waits for the person. A program that died cannot hear the reply.
    over.abort()
    tools.close()
    chat.draft = drawing.end()
    if (chat.draft) {
      chat.drewIn = memory
      send({ type: 'draft', draft: chat.draft.id, steps: chat.draft.size })
    }
    await scripts.end()
  }
}

function problemOf(error: unknown): ChatProblem {
  if (error instanceof AiError) return { code: error.code, message: error.message, resetsAt: error.resetsAt }
  if (error instanceof CliError) return { code: error.code, message: error.message }
  console.error(error)
  return { code: 'SERVER_ERROR', message: 'Something went wrong in the local helper.' }
}

/** Answers one question about one version of a drawing. `send` gets the answer piece by piece, and `end` as the last one. */
export function askChat(doc: StoredDoc, question: Question, signal: AbortSignal, send: (event: ChatEvent) => void): Promise<void> {
  const stop = new AbortController()
  const answer = answerChat(doc, question, AbortSignal.any([signal, stop.signal]), send)
  answering.set(answer, stop)
  return answer.finally(() => answering.delete(answer))
}

async function answerChat(doc: StoredDoc, question: Question, signal: AbortSignal, send: (event: ChatEvent) => void) {
  let done: () => void = () => {}
  let chat: Chat | undefined
  /** An answer that failed can cost something too. */
  let cost: number | undefined
  const onCost = (more: number) => {
    // On a plan nobody pays for one answer. The sign-in can change later, so this must be decided now.
    if (statusOf(harnessOf(question.program).id)?.pays !== 'plan') cost = (cost ?? 0) + more
  }
  // The page then offers to start the chat again. A page that is gone does not see it.
  const refuseEnded = () => {
    if (closing > 0) throw stopping()
    if (ended.delete(question.chat) || (chat && !open.has(chat))) throw new AiError('AI_CHAT_LOST', 'This chat has ended.')
  }
  try {
    signal.throwIfAborted()
    refuseEnded()
    asked.add(question)
    const chosen = await withModel(question)
    // Much can happen while the list is read again.
    signal.throwIfAborted()
    refuseEnded()
    chat = await chatFor(question.chat)
    // One answer at a time. The page asks again only after a stop, which may still be on its way.
    while (chat.answer) {
      chat.answer.stop.abort()
      await chat.answer.ended
    }
    refuseEnded()
    const stop = new AbortController()
    chat.answer = { stop, ended: new Promise<void>((resolve) => (done = resolve)) }
    chat.lastUsed = Date.now()
    await makeAnswer(chat, doc, chosen, AbortSignal.any([signal, stop.signal]), send, onCost)
    send({ type: 'end', cost })
  } catch (error) {
    // Who stopped it knows that.
    send(signal.aborted || (error as Error)?.name === 'AbortError' ? { type: 'end', cost } : { type: 'end', cost, problem: problemOf(error) })
  } finally {
    asked.delete(question)
    if (chat) chat.answer = undefined
    done()
  }
}

/** Waits for the person in the browser, and then sends `end`, with a problem when they are not signed in. */
export function signIn(program: ProgramId | undefined, way: SignIn, signal: AbortSignal, send: (event: ChatEvent) => void): Promise<void> {
  // `closeChats` stops it like an answer, because it starts programs too.
  const stop = new AbortController()
  const over = waitForSignIn(program, way, AbortSignal.any([signal, stop.signal]), send)
  answering.set(over, stop)
  return over.finally(() => answering.delete(over))
}

async function waitForSignIn(program: ProgramId | undefined, way: SignIn, signal: AbortSignal, send: (event: ChatEvent) => void) {
  try {
    if (closing > 0) throw stopping()
    await harnessOf(program).adapter.signIn(way, signal)
    forgetStatuses()
    send({ type: 'end' })
  } catch (error) {
    send({ type: 'end', problem: signal.aborted ? { code: 'CANCELLED', message: 'The sign-in was stopped.' } : problemOf(error) })
  }
}
