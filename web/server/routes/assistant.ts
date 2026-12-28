import { Hono, type Context } from 'hono'
import {
  IMAGE_TYPES, MAX_FILE_BYTES, MAX_FILE_TEXT, MAX_FILES, MAX_KEPT, MAX_QUESTION, MAX_SELECTED, PERMISSIONS, SIGN_INS, type ChatFile, type Question, type Reply, type SettingsChange,
} from '../../shared/chat.ts'
import { aiStatus, askChat, decide, endChat, replyTo, restChat, signIn } from '../assistant/chats.ts'
import { eventStream } from '../assistant/eventStream.ts'
import { gather } from '../assistant/gather.ts'
import { isProgram } from '../assistant/registry.ts'
import { changeSettings, readSettings } from '../assistant/settings.ts'
import type { Json } from '../cli/run.ts'
import { badRequest, bodyOf, docOf, nameOf, tooBig } from './request.ts'

/** What the page makes to name a chat or a turn. */
const ID = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/
const HANDLE = /^[0-9A-F]{1,16}$/i

/** These become arguments of the AI program, so they must not look like an option. */
const NAME = /^[A-Za-z0-9][\w.:/@[\]-]{0,199}$/
const isOption = (value: unknown): value is string | undefined => value === undefined || (typeof value === 'string' && NAME.test(value))

const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/
/** The files as base64, and room for the question itself. */
const MAX_BODY = Math.ceil(MAX_FILE_BYTES * 1.4) + 8 * 1024 * 1024

function parseFiles(value: unknown): ChatFile[] {
  if (value === undefined) return []
  if (!Array.isArray(value)) throw badRequest()
  if (value.length > MAX_FILES) throw tooBig()
  let bytes = 0
  return value.map((file: Json | null) => {
    const { name, type, data } = file ?? {}
    if (typeof name !== 'string' || typeof data !== 'string' || !data) throw badRequest()
    const isText = type === 'text/plain'
    if (!isText && (!['application/pdf', ...IMAGE_TYPES].includes(type as ChatFile['type']) || !BASE64.test(data))) throw badRequest()
    bytes += Buffer.byteLength(data, isText ? 'utf8' : 'base64')
    if (bytes > MAX_FILE_BYTES || (isText && data.length > MAX_FILE_TEXT)) throw tooBig()
    return { name: name.replace(/\s+/g, ' ').trim().slice(0, 200) || 'file', type: type as ChatFile['type'], data }
  })
}

const MAX_REPLY = 20
/** A browser may give up on an answer without any news, and a person can take long to reply. */
const ALIVE_MS = 15_000
function parseReply({ permission, answers }: Json): Reply {
  const allowed = PERMISSIONS.find((one) => one === permission)
  if (allowed) return { permission: allowed }
  // Without any words, the question was skipped, which is null.
  const isAnswer = (one: unknown) =>
    one === null || (Array.isArray(one) && one.length > 0 && one.length <= MAX_REPLY && one.every((words) => typeof words === 'string' && words.trim() && words.length <= MAX_QUESTION))
  if (!Array.isArray(answers) || answers.length > MAX_REPLY || !answers.every(isAnswer)) throw badRequest()
  return { answers: answers as (string[] | null)[] }
}

const isId = (value: unknown): value is string => typeof value === 'string' && ID.test(value)

function parseQuestion({ chat, turn, after, program, question, layout, selected, service, model, effort, search, draws, files }: Json): Question {
  if (!isId(chat) || !isId(turn) || !Array.isArray(after) || !after.every(isId) || (program !== undefined && !isProgram(program)) || typeof question !== 'string' || !question.trim() || !Array.isArray(selected) || typeof service !== 'string' || !service || !isOption(model) || !isOption(effort)) {
    throw badRequest()
  }
  if (question.length > MAX_QUESTION || after.length > MAX_KEPT || selected.length > MAX_SELECTED) throw tooBig()
  return { chat, turn, after, ...(program && { program }), service, files: parseFiles(files), model, effort, search: search === true, draws: draws === true, question: question.trim(), layout: nameOf(layout), selected: selected.filter((handle) => typeof handle === 'string' && HANDLE.test(handle)) }
}

function parseChange({ program, agree, search, model, effort }: Json): SettingsChange {
  const isAgree = agree === undefined || (typeof agree === 'string' && agree.length > 0 && agree.length <= 200)
  if ((program !== undefined && !isProgram(program)) || !isAgree || (search !== undefined && typeof search !== 'boolean') || !isOption(model) || !(effort === null || isOption(effort))) throw badRequest()
  return { ...(program && { program }), agree, search, model, effort }
}

function chatOf(c: Context): string {
  const chat = c.req.param('chat') ?? ''
  if (!isId(chat)) throw badRequest()
  return chat
}

/** A browser gives up on an answer that says nothing for a while, so this one says all the time that it is still there. */
const streamed = (work: Parameters<typeof eventStream>[0]) =>
  new Response(eventStream(work, ALIVE_MS), { headers: { 'content-type': 'application/x-ndjson', 'cache-control': 'no-store' } })

/** The chat with an AI about the open drawing. What the AI draws is a draft, and only the person can keep it. */
export const assistantRoutes = new Hono()
  .get('/assistant', async (c) => {
    const raw = c.req.query('program')
    if (raw !== undefined && !isProgram(raw)) throw badRequest()
    return c.json(await aiStatus(raw))
  })
  /** Ends when the person is signed in, which can take minutes. The page stops it by leaving. */
  .post('/assistant/sign-in', async (c) => {
    const { way, program } = await bodyOf(c)
    const chosen = SIGN_INS.find((one) => one === way)
    if (!chosen || (program !== undefined && !isProgram(program))) throw badRequest()
    return streamed((send, left) => signIn(program, chosen, AbortSignal.any([left, c.req.raw.signal]), send))
  })
  .get('/assistant/settings', async (c) => c.json(await readSettings()))
  .post('/assistant/settings', async (c) => c.json(await changeSettings(parseChange(await bodyOf(c)))))
  .post('/docs/:id/ask', async (c) => {
    const question = parseQuestion(await bodyOf(c, MAX_BODY))
    const doc = docOf(c)
    return streamed((send, left) => askChat(doc, question, AbortSignal.any([left, c.req.raw.signal]), gather(send)))
  })
  .post('/chats/:chat/requests/:request', async (c) => {
    await replyTo(chatOf(c), c.req.param('request'), parseReply(await bodyOf(c)))
    return c.json({ ok: true })
  })
  /** Keep. `doc` is the version that the person sees and `last` the newest step. The answer is the version with the draft in it. */
  .post('/chats/:chat/drafts/:draft', async (c) => {
    const { doc, last } = await bodyOf(c)
    if (typeof doc !== 'string' || !Number.isInteger(last)) throw badRequest()
    return c.json(await decide(chatOf(c), c.req.param('draft'), { doc, last: last as number }))
  })
  .delete('/chats/:chat/drafts/:draft', async (c) => c.json(await decide(chatOf(c), c.req.param('draft'))))
  .post('/chats/:chat/rest', async (c) => {
    await restChat(chatOf(c))
    return c.json({ ok: true })
  })
  .delete('/chats/:chat', async (c) => {
    await endChat(chatOf(c))
    return c.json({ ok: true })
  })
