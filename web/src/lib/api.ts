import type { AiSettings, AiStatus, ChatEvent, DraftResult, ProgramId, Question, Reply, SettingsChange, SignIn } from '../../shared/chat.ts'
import type { Box, Drawing, EditRequest, EditResult, ExportKind, LayerInfo, NoteText, Properties, SnapGeometry } from '../../shared/types.ts'
import type { NewUnits } from '../../shared/blankSheet.ts'
import type { Messages } from '../i18n/en.ts'
import { forProgram } from '../i18n/forProgram.ts'
import { lookUp } from './format.ts'
import { decodeInstancesBinary, decodeRoomsBinary } from './panelBinary.ts'
import { canBinaryPick, loadPickScene, type PickSceneHandle } from './pickClient.ts'
import { decodeSnapOffThread } from './snapClient.ts'
import type { Audit, Diff, Doc, Inspect, Instances, Layers, Measure, Picked, Rooms, Search, Theme } from './types.ts'

export class ApiError extends Error {
  readonly code: string
  /** The AI program that it is about, when it is one. */
  program?: ProgramId
  constructor(code: string, message: string) {
    super(message)
    this.code = code
  }
}

const TOKEN_KEY = 'maiyulao-web-token'
let fallbackToken: string | null = null

/** Captures the one-time capability token from `#token=<hex>` on load and scrubs it from the address bar. */
function extractSessionToken(): void {
  if (typeof window === 'undefined') return
  const hash = window.location.hash
  if (!hash) return
  const token = new URLSearchParams(hash.slice(1)).get('token')?.trim()
  if (!token) return
  try {
    window.sessionStorage.setItem(TOKEN_KEY, token)
  } catch {
    fallbackToken = token
  }
  window.history.replaceState(null, '', window.location.pathname + window.location.search)
}

function readSessionToken(): string | null {
  if (typeof window === 'undefined') return null
  try {
    return window.sessionStorage.getItem(TOKEN_KEY)
  } catch {
    return fallbackToken
  }
}

extractSessionToken()

const helperDown = () => new ApiError('HELPER_DOWN', 'The local helper did not answer.')

async function fetchApi(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers)
  headers.set('x-maiyulao-client', 'web')
  const token = readSessionToken()
  if (token) headers.set('Authorization', `Bearer ${token}`)
  return fetch(`/api${path}`, { ...init, headers }).catch((error: unknown) => {
    if (error instanceof DOMException && error.name === 'AbortError') throw error
    throw helperDown()
  })
}

async function throwApiError(response: Response): Promise<never> {
  const body = (await response.json().catch(() => null)) as { code?: string; message?: string } | null
  throw body?.code && body.message ? new ApiError(body.code, body.message) : helperDown()
}

async function call(path: string, init: RequestInit = {}): Promise<Response> {
  const response = await fetchApi(path, init)
  if (response.ok) return response
  return throwApiError(response)
}

/** Prefers the binary/SVG endpoint on the Rust server, falling back to the legacy route only on route 404. */
async function fetchPreferred(
  preferredPath: string,
  fallbackPath: string,
  accept: string,
  signal: AbortSignal,
): Promise<Response> {
  const response = await fetchApi(preferredPath, { signal, headers: { accept } })
  if (response.status !== 404) {
    if (!response.ok) return throwApiError(response)
    return response
  }
  const body = (await response.clone().json().catch(() => null)) as { code?: string; message?: string } | null
  if (body?.code && body.message) throw new ApiError(body.code, body.message)
  return call(fallbackPath, { signal })
}

function parseBboxHeader(raw: string | null): Box {
  if (!raw) throw new ApiError('NO_SIZE', 'The size of this drawing could not be read.')
  const trimmed = raw.trim()
  let values: unknown
  if (trimmed.startsWith('[')) {
    try {
      values = JSON.parse(trimmed)
    } catch {
      throw new ApiError('NO_SIZE', 'The size of this drawing could not be read.')
    }
  } else {
    const parts = trimmed.split(',')
    values = parts.every((part) => part.trim() !== '') ? parts.map(Number) : null
  }
  if (!Array.isArray(values) || values.length !== 4 || !values.every((v) => typeof v === 'number' && Number.isFinite(v))) {
    throw new ApiError('NO_SIZE', 'The size of this drawing could not be read.')
  }
  return values as Box
}

function positiveHeader(headers: Headers, name: string): number {
  const raw = headers.get(name)?.trim()
  const value = raw ? Number(raw) : NaN
  if (!Number.isFinite(value) || value <= 0) {
    throw new ApiError('NO_SIZE', 'The size of this drawing could not be read.')
  }
  return value
}

function decodeHeaderText(value: string | null): string | null {
  if (!value) return null
  try {
    return decodeURIComponent(value)
  } catch {
    return value
  }
}

function drawingMetaOf(headers: Headers, fallbackLayout: string) {
  const width = positiveHeader(headers, 'x-cad-width')
  const height = positiveHeader(headers, 'x-cad-height')
  const bbox = parseBboxHeader(headers.get('x-cad-bbox'))
  const rawElements = headers.get('x-cad-elements')?.trim()
  const elements = rawElements ? Number(rawElements) : 0
  if (!Number.isFinite(elements) || elements < 0) {
    throw new ApiError('BAD_PICTURE', 'The picture of this drawing is damaged, so it cannot be shown.')
  }
  const layout = decodeHeaderText(headers.get('x-cad-layout'))?.trim() || fallbackLayout
  const canOrder = headers.get('x-cad-can-order')?.trim() === '1'
  const unseen = headers.get('x-cad-unseen')?.trim() === '1' ? (true as const) : undefined
  return { canOrder, layout, width, height, bbox, elements, ...(unseen && { unseen }) }
}

async function drawingFromSvg(response: Response, fallbackLayout: string): Promise<Drawing> {
  const meta = drawingMetaOf(response.headers, fallbackLayout)
  return { ...meta, svg: await response.text() }
}

async function get<T>(path: string, query: Record<string, string> = {}, signal?: AbortSignal): Promise<T> {
  const search = new URLSearchParams(query).toString()
  return (await call(search ? `${path}?${search}` : path, { signal })).json() as Promise<T>
}

async function download(path: string, init: RequestInit): Promise<string> {
  const response = await call(path, init)
  const header = response.headers.get('content-disposition') ?? ''
  const name = decodeURIComponent(header.split("filename*=UTF-8''")[1] ?? 'drawing')
  const url = URL.createObjectURL(await response.blob())
  const link = document.createElement('a')
  link.href = url
  link.download = name
  link.click()
  setTimeout(() => URL.revokeObjectURL(url), 10_000)
  return name
}

const post = async <T>(path: string, body?: BodyInit) => (await call(path, { method: 'POST', body })).json() as Promise<T>
const asJson = (body: unknown): RequestInit => ({
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body),
})

/** Reads an answer that comes line by line. */
async function* linesOf<T>(response: Response): AsyncGenerator<T> {
  let open = ''
  const reader = response.body!.pipeThrough(new TextDecoderStream()).getReader()
  try {
    for (;;) {
      const { done, value } = await reader.read()
      if (done) return
      const lines = (open + value).split('\n')
      open = lines.pop()!
      // An empty line only says that the helper is still there.
      for (const line of lines) if (line) yield JSON.parse(line) as T
    }
  } catch (error) {
    if (error instanceof DOMException && error.name === 'AbortError') throw error
    throw helperDown()
  } finally {
    void reader.cancel().catch(() => {})
  }
}

export type ExportRequest = { kind: ExportKind; layout: string; notes: NoteText[]; includeAudit: boolean }

/** A server refuses an address that is too long: Node takes 16 KB for it and all headers together. */
const MAX_ADDRESS = 8000

/** The handles with commas between them, in as many texts as it takes. Always at least one, for a list without any. */
function inAddresses(handles: string[]): string[] {
  const texts: string[] = []
  let text = ''
  let length = 0
  for (const handle of handles) {
    // A comma takes three characters in an address.
    const more = encodeURIComponent(handle).length + 3
    if (text && length + more > MAX_ADDRESS) {
      texts.push(text)
      text = ''
      length = 0
    }
    text += text ? `,${handle}` : handle
    length += more
  }
  return [...texts, text]
}

export const api = {
  session: async (): Promise<Doc | null> => {
    const response = await fetchApi('/session')
    if (response.status === 404) return null
    if (!response.ok) return throwApiError(response)
    return (await response.json()) as Doc | null
  },
  samples: () => get<string[]>('/samples'),
  openSample: (name: string) => post<Doc>(`/samples?${new URLSearchParams({ name })}`),
  newDrawing: (units: NewUnits) => post<Doc>(`/docs/new?${new URLSearchParams({ units })}`),
  openFile: (file: File) => post<Doc>(`/docs?${new URLSearchParams({ name: file.name })}`, file),
  inspect: (id: string, layout: string, signal: AbortSignal) => get<Inspect>(`/docs/${id}/inspect`, { layout }, signal),
  inspectInfo: (id: string, layout: string, signal: AbortSignal) =>
    get<Inspect>(`/docs/${id}/inspect`, { layout, detail: 'info' }, signal),
  drawing: async (id: string, layout: string, theme: Theme, signal: AbortSignal, allowBinary = true): Promise<Drawing> => {
    const query = new URLSearchParams({ layout, theme }).toString()
    const canBin = allowBinary && typeof Worker !== 'undefined' && typeof OffscreenCanvas !== 'undefined'
    if (canBin) {
      const binResp = await fetchApi(`/docs/${id}/drawing.bin?${query}`, {
        signal,
        headers: { accept: 'application/octet-stream' },
      })
      if (binResp.ok && (binResp.headers.get('content-type')?.toLowerCase() ?? '').includes('application/octet-stream')) {
        const meta = drawingMetaOf(binResp.headers, layout)
        return { ...meta, svg: '', binary: await binResp.arrayBuffer() }
      }
      if (binResp.status !== 404) return throwApiError(binResp)
    }
    const response = await fetchPreferred(
      `/docs/${id}/drawing.svg?${query}`,
      `/docs/${id}/drawing?${query}`,
      'image/svg+xml, application/json',
      signal,
    )
    const contentType = response.headers.get('content-type')?.toLowerCase() ?? ''
    if (contentType.includes('image/svg+xml')) {
      return drawingFromSvg(response, layout)
    }
    return (await response.json()) as Drawing
  },
  layers: (id: string, layout: string, signal: AbortSignal) => get<Layers>(`/docs/${id}/layers`, { layout }, signal),
  layerTable: (id: string, signal: AbortSignal) => get<LayerInfo[]>(`/docs/${id}/layer-table`, {}, signal),
  properties: (id: string, layout = 'Model', signal?: AbortSignal, handles?: string[]) =>
    get<Properties>(
      `/docs/${id}/properties`,
      { layout, ...(handles !== undefined ? { handles: handles.join(',') } : {}) },
      signal,
    ),
  measure: (id: string, layout: string, signal: AbortSignal, fast = false) =>
    get<Measure>(`/docs/${id}/measure`, fast ? { layout, fast: '1' } : { layout }, signal),
  rooms: async (id: string, layout: string, signal: AbortSignal): Promise<Rooms> => {
    const query = new URLSearchParams({ layout }).toString()
    if (canBinaryPick()) {
      const response = await fetchPreferred(
        `/docs/${id}/rooms.bin?${query}`,
        `/docs/${id}/rooms?${query}`,
        'application/octet-stream, application/json',
        signal,
      )
      if ((response.headers.get('content-type')?.toLowerCase() ?? '').includes('application/octet-stream')) {
        return decodeRoomsBinary(await response.arrayBuffer())
      }
      return (await response.json()) as Rooms
    }
    return get<Rooms>(`/docs/${id}/rooms`, { layout }, signal)
  },
  audit: (id: string, layout: string, signal: AbortSignal) => get<Audit>(`/docs/${id}/audit`, { layout }, signal),
  instances: async (id: string, layout: string, block: string, signal: AbortSignal): Promise<Instances> => {
    const query = new URLSearchParams({ layout, block }).toString()
    if (canBinaryPick()) {
      const response = await fetchPreferred(
        `/docs/${id}/instances.bin?${query}`,
        `/docs/${id}/instances?${query}`,
        'application/octet-stream, application/json',
        signal,
      )
      if ((response.headers.get('content-type')?.toLowerCase() ?? '').includes('application/octet-stream')) {
        return decodeInstancesBinary(await response.arrayBuffer())
      }
      return (await response.json()) as Instances
    }
    return get<Instances>(`/docs/${id}/instances`, { layout, block }, signal)
  },
  pick: async (id: string, layout: string, signal: AbortSignal): Promise<PickSceneHandle | null> => {
    if (!canBinaryPick()) return null
    const query = new URLSearchParams({ layout }).toString()
    const response = await fetchApi(`/docs/${id}/pick.bin?${query}`, {
      signal,
      headers: { accept: 'application/octet-stream' },
    })
    if (response.status === 404) return null
    if (!response.ok) return throwApiError(response)
    if (!(response.headers.get('content-type')?.toLowerCase() ?? '').includes('application/octet-stream')) {
      return null
    }
    return loadPickScene(id, layout, await response.arrayBuffer(), signal)
  },
  snap: async (id: string, layout: string, signal: AbortSignal): Promise<SnapGeometry> => {
    const query = new URLSearchParams({ layout }).toString()
    const response = await fetchPreferred(
      `/docs/${id}/snap.bin?${query}`,
      `/docs/${id}/snap?${query}`,
      'application/octet-stream, application/json',
      signal,
    )
    const contentType = response.headers.get('content-type')?.toLowerCase() ?? ''
    if (contentType.includes('application/octet-stream')) {
      return decodeSnapOffThread(await response.arrayBuffer())
    }
    return (await response.json()) as SnapGeometry
  },
  search: (id: string, layout: string, text: string, signal: AbortSignal) =>
    get<Search>(`/docs/${id}/search`, { layout, text }, signal),
  at: (id: string, layout: string, box: Box, signal?: AbortSignal) =>
    get<Picked>(`/docs/${id}/at`, { layout, bbox: box.join(',') }, signal),
  objects: async (id: string, layout: string, handles: string[], signal?: AbortSignal): Promise<Picked> => {
    const parts = await Promise.all(inAddresses(handles).map((some) => get<Picked>(`/docs/${id}/objects`, { layout, handles: some }, signal)))
    return { ...parts[0]!, entities: parts.flatMap(({ entities }) => entities), truncated: parts.some(({ truncated }) => truncated) }
  },
  inside: (id: string, layout: string, box: Box, insideOnly = false, signal?: AbortSignal) =>
    get<Picked>(`/docs/${id}/at`, { layout, bbox: box.join(','), many: '1', ...(insideOnly ? { inside: '1' } : {}) }, signal),
  diff: (before: string, after: string, layout: string, signal: AbortSignal) =>
    get<Diff>('/diff', { before, after, layout }, signal),
  saveRedline: (before: string, after: string, layout: string) =>
    download(`/diff/pdf?${new URLSearchParams({ before, after, layout })}`, { method: 'POST' }),
  export: (id: string, body: ExportRequest) =>
    download(`/docs/${id}/export`, asJson(body)),
  edit: async (id: string, body: EditRequest) =>
    (await call(`/docs/${id}/edit`, asJson(body))).json() as Promise<EditResult>,
  /** `program` is one that goes to its service for its status, so it is asked only by name. */
  assistant: (program?: ProgramId) => get<AiStatus>(program ? `/assistant?program=${program}` : '/assistant'),
  /** Ends when the person is signed in. Stopping the signal stops the sign-in too. */
  signIn: async (way: SignIn, signal: AbortSignal, program?: ProgramId) => {
    for await (const event of linesOf<ChatEvent>(await call('/assistant/sign-in', { ...asJson({ way, ...(program && { program }) }), signal }))) {
      if (event.type !== 'end') continue
      if (event.problem) throw new ApiError(event.problem.code, event.problem.message)
      return
    }
    throw helperDown()
  },
  settings: () => get<AiSettings>('/assistant/settings'),
  changeSettings: async (change: SettingsChange) => (await call('/assistant/settings', asJson(change))).json() as Promise<AiSettings>,
  /** Asks the AI. Stopping the signal stops the AI too. */
  ask: async function* (id: string, question: Question, signal: AbortSignal) {
    yield* linesOf<ChatEvent>(await call(`/docs/${id}/ask`, { ...asJson(question), signal }))
  },
  /** Answers something that the AI asked the person. */
  reply: (chat: string, request: string, reply: Reply) => call(`/chats/${chat}/requests/${request}`, asJson(reply)),
  /** Puts what the AI drew into the drawing, up to the step `last`. The answer is the new version. */
  keepDraft: async (chat: string, draft: string, what: { doc: string; last: number }) => (await call(`/chats/${chat}/drafts/${draft}`, asJson(what))).json() as Promise<DraftResult>,
  dropDraft: (chat: string, draft: string) => void call(`/chats/${chat}/drafts/${draft}`, { method: 'DELETE' }).catch(() => {}),
  /** Nobody looks at the chat now, so the helper can stop its programs. */
  restChat: (chat: string) => void call(`/chats/${chat}/rest`, { method: 'POST' }).catch(() => {}),
  /** The page may be closing, so the browser has to finish this on its own. */
  endChat: (chat: string) => void call(`/chats/${chat}`, { method: 'DELETE', keepalive: true }).catch(() => {}),
  /** Throws a version away. It does not matter when this fails, because closing the helper removes everything. */
  forget: (id: string) => void call(`/docs/${id}`, { method: 'DELETE' }).catch(() => {}),
}

/** What to tell the person about any error, in their language. */
export function errorText(error: unknown, t: Messages): string {
  if (!(error instanceof ApiError)) return t.unknownError
  return lookUp(forProgram(t, error.program).errors, error.code) ?? t.otherError(error.message)
}
