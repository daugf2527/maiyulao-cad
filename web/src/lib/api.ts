import type { Box, Drawing, ExportKind, NoteText, SnapGeometry } from '../../shared/types'
import type { AtPoint, Audit, Diff, Doc, Inspect, Instances, Layers, Measure, Rooms, Search, Theme } from './types'

export class ApiError extends Error {
  readonly code: string
  constructor(code: string, message: string) {
    super(message)
    this.code = code
  }
}

const helperDown = () => new ApiError('HELPER_DOWN', 'The app is not running. Start it with "npm run dev".')

async function call(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers)
  headers.set('x-maiyulao-client', 'web')
  const response = await fetch(`/api${path}`, { ...init, headers }).catch((error: unknown) => {
    if (error instanceof DOMException && error.name === 'AbortError') throw error
    throw helperDown()
  })
  if (response.ok) return response
  const body = (await response.json().catch(() => null)) as { code?: string; message?: string } | null
  throw body?.code && body.message ? new ApiError(body.code, body.message) : helperDown()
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

export type ExportRequest = { kind: ExportKind; layout: string; notes: NoteText[]; includeAudit: boolean }

export const api = {
  samples: () => get<string[]>('/samples'),
  openSample: (name: string) => post<Doc>(`/samples?${new URLSearchParams({ name })}`),
  openFile: (file: File) => post<Doc>(`/docs?${new URLSearchParams({ name: file.name })}`, file),
  inspect: (id: string, layout: string) => get<Inspect>(`/docs/${id}/inspect`, { layout }),
  drawing: (id: string, layout: string, theme: Theme) => get<Drawing>(`/docs/${id}/drawing`, { layout, theme }),
  layers: (id: string, layout: string) => get<Layers>(`/docs/${id}/layers`, { layout }),
  measure: (id: string, layout: string) => get<Measure>(`/docs/${id}/measure`, { layout }),
  rooms: (id: string, layout: string) => get<Rooms>(`/docs/${id}/rooms`, { layout }),
  audit: (id: string, layout: string) => get<Audit>(`/docs/${id}/audit`, { layout }),
  instances: (id: string, layout: string, block: string) =>
    get<Instances>(`/docs/${id}/instances`, { layout, block }),
  snap: (id: string, layout: string) => get<SnapGeometry>(`/docs/${id}/snap`, { layout }),
  search: (id: string, layout: string, text: string, signal?: AbortSignal) =>
    get<Search>(`/docs/${id}/search`, { layout, text }, signal),
  at: (id: string, layout: string, box: Box) => get<AtPoint>(`/docs/${id}/at`, { layout, bbox: box.join(',') }),
  inside: (id: string, layout: string, box: Box) =>
    get<AtPoint>(`/docs/${id}/at`, { layout, bbox: box.join(','), many: '1' }),
  diff: (before: string, after: string, layout: string) => get<Diff>('/diff', { before, after, layout }),
  saveRedline: (before: string, after: string, layout: string) =>
    download(`/diff/pdf?${new URLSearchParams({ before, after, layout })}`, { method: 'POST' }),
  export: (id: string, body: ExportRequest) =>
    download(`/docs/${id}/export`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    }),
}

export function friendly(error: ApiError): string {
  if (error.code === 'EMPTY_DRAWING') return 'This sheet is empty. Try another sheet or another file.'
  if (error.code === 'PARSE_ERROR') return 'This file could not be read. It may be damaged, or not a real DWG or DXF.'
  if (error.code === 'CLI_MISSING') return 'The CAD program is not installed. Install maiyulao-cad, then try again.'
  return error.message
}
