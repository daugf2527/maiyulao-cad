import { randomUUID } from 'node:crypto'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { after, afterEach } from 'node:test'
import { fileURLToPath } from 'node:url'
import { ANTIGRAVITY, type ChatEvent } from '../../../shared/chat.ts'
import type { Json } from '../../cli/run.ts'

/** What the tests of Antigravity share: the stand-in programs and the page's way to the helper. */
export async function agyTest() {
  const temp = mkdtempSync(path.join(tmpdir(), 'agy-test-'))
  const LOG = path.join(temp, 'log')
  const standIn = (name: string) => fileURLToPath(new URL(`../testing/${name}.mjs`, import.meta.url))
  Object.assign(process.env, {
    STAND_IN_LOG: LOG,
    MAIYULAO_CLAUDE_BIN: standIn('claude'),
    MAIYULAO_AGY_BIN: standIn('agy'),
    MAIYULAO_CAD_BIN: standIn('cad'),
    CLAUDE_CONFIG_DIR: temp,
    MAIYULAO_WEB_SETTINGS: path.join(temp, 'web.json'),
  })
  const { app } = await import('../../app.ts')
  const { closeChats } = await import('../chats.ts')
  const { addUpload, cleanUp } = await import('../../documents/store.ts')
  const usedChats: string[] = []

  const headers = { host: 'localhost:5173', 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' }
  const from = { incoming: { socket: { remoteAddress: '127.0.0.1' } } }
  const request = (url: string, init: RequestInit = {}) => app.request(`http://localhost:5173/api${url}`, { headers, ...init }, from)
  const post = (url: string, body: object) => request(url, { method: 'POST', body: JSON.stringify(body) })
  const eventsOf = (text: string): ChatEvent[] => text.trim().split('\n').filter(Boolean).map((line) => JSON.parse(line) as ChatEvent)

  after(async () => {
    await closeChats()
    cleanUp()
    rmSync(temp, { recursive: true, force: true })
  })
  const standInSwitches = Object.keys(process.env).filter((name) => name.startsWith('STAND_IN_'))
  afterEach(async () => {
    for (const name of Object.keys(process.env)) if (name.startsWith('STAND_IN_') && !standInSwitches.includes(name)) delete process.env[name]
    process.env.MAIYULAO_AGY_BIN = standIn('agy')
    process.env.MAIYULAO_CLAUDE_BIN = standIn('claude')
    rmSync(`${LOG}.agy-signed-in`, { force: true })
    rmSync(process.env.MAIYULAO_WEB_SETTINGS!, { force: true })
    await Promise.all(usedChats.splice(0).map((id) => request(`/chats/${id}`, { method: 'DELETE' })))
  })

  const openPlan = async () => (await addUpload('plan.dxf', 6, (async function* () { yield Buffer.from('0\nEOF\n') })())).id
  const logs = () => {
    try {
      return readFileSync(LOG, 'utf8').trim().split('\n').map((line) => JSON.parse(line) as Json)
    } catch {
      return []
    }
  }
  /** One chat with Antigravity about a new drawing. */
  const chatAbout = async () => {
    const doc = await openPlan()
    const chat = randomUUID()
    usedChats.push(chat)
    const after_: string[] = []
    const ask = async (question: string, more: Json = {}) => {
      const turn = randomUUID()
      const res = await post(`/docs/${doc}/ask`, { chat, turn, after: after_, program: 'agy', service: ANTIGRAVITY, layout: 'Model', selected: [], question, ...more })
      after_.push(turn)
      return eventsOf(await res.text())
    }
    return { doc, chat, ask }
  }
  return { temp, standIn, request, post, eventsOf, openPlan, logs, usedChats, chatAbout, closeChats }
}

export const textOf = (events: ChatEvent[]) => events.flatMap((event) => (event.type === 'text' ? [event.text] : [])).join('')
export const problemOf = (events: ChatEvent[]) => {
  const end = events.at(-1)
  return end?.type === 'end' ? end.problem : undefined
}
