import { Hono, type Context } from 'hono'
import { MAX_QUESTION, MAX_SELECTED, PERMISSIONS, type ChatEvent, type Question, type Reply } from '../../shared/chat.ts'
import { aiStatus, askChat, endChat, replyTo, restChat } from '../assistant/chats.ts'
import { gather } from '../assistant/gather.ts'
import type { Json } from '../cli/run.ts'
import { badRequest, bodyOf, docOf, nameOf, tooBig } from './request.ts'

const CHAT = /^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/
const HANDLE = /^[0-9A-F]{1,16}$/i

/** These become arguments of the AI program, so they must not look like an option. */
const NAME = /^[A-Za-z0-9][\w.:/@[\]-]{0,199}$/
const isName = (value: unknown): value is string | undefined => value === undefined || (typeof value === 'string' && NAME.test(value))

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

function parseQuestion({ chat, question, layout, selected, model, effort, search }: Json): Question {
  if (typeof chat !== 'string' || !CHAT.test(chat) || typeof question !== 'string' || !question.trim() || !Array.isArray(selected) || !isName(model) || !isName(effort)) {
    throw badRequest()
  }
  if (question.length > MAX_QUESTION || selected.length > MAX_SELECTED) throw tooBig()
  return { chat, model, effort, search: search === true, question: question.trim(), layout: nameOf(layout), selected: selected.filter((handle) => typeof handle === 'string' && HANDLE.test(handle)) }
}

function chatOf(c: Context): string {
  const chat = c.req.param('chat') ?? ''
  if (!CHAT.test(chat)) throw badRequest()
  return chat
}

/** The chat with an AI about the open drawing. Nothing here can change a drawing. */
export const assistantRoutes = new Hono()
  .get('/assistant', async (c) => c.json(await aiStatus()))
  .post('/docs/:id/ask', async (c) => {
    const question = parseQuestion(await bodyOf(c))
    const doc = docOf(c)
    const left = new AbortController()
    const lines = new ReadableStream<Uint8Array>({
      start: async (stream) => {
        const encoder = new TextEncoder()
        const write = (event: ChatEvent) => !left.signal.aborted && stream.enqueue(encoder.encode(`${JSON.stringify(event)}\n`))
        const alive = setInterval(() => !left.signal.aborted && stream.enqueue(encoder.encode('\n')), ALIVE_MS)
        await askChat(doc, question, AbortSignal.any([left.signal, c.req.raw.signal]), gather(write)).finally(() => clearInterval(alive))
        if (!left.signal.aborted) stream.close()
      },
      // The page pressed Stop, or is gone.
      cancel: () => left.abort(),
    })
    return new Response(lines, { headers: { 'content-type': 'application/x-ndjson', 'cache-control': 'no-store' } })
  })
  .post('/chats/:chat/requests/:request', async (c) => {
    await replyTo(chatOf(c), c.req.param('request'), parseReply(await bodyOf(c)))
    return c.json({ ok: true })
  })
  .post('/chats/:chat/rest', async (c) => {
    await restChat(chatOf(c))
    return c.json({ ok: true })
  })
  .delete('/chats/:chat', async (c) => {
    await endChat(chatOf(c))
    return c.json({ ok: true })
  })
