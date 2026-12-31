import assert from 'node:assert/strict'
import { spawn, type ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { existsSync, mkdtempSync, readdirSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { createInterface } from 'node:readline'
import { after, before, test } from 'node:test'
import { fileURLToPath } from 'node:url'
import type { Doc, EditResult, Entity, LayerInfo, Properties } from '../shared/types.ts'
import { decodeSnapBinary } from '../src/lib/snapBinary.ts'

const webRoot = fileURLToPath(new URL('..', import.meta.url))
const repoRoot = path.resolve(webRoot, '..')

function resolveBinary(): string {
  const fromEnv = process.env.MAIYULAO_CAD_BIN?.trim()
  if (fromEnv) return fromEnv
  const exe = process.platform === 'win32' ? 'maiyulao-cad.exe' : 'maiyulao-cad'
  for (const profile of ['debug', 'ci', 'release']) {
    const candidate = path.join(repoRoot, 'rust/cadpeek_rs/target', profile, exe)
    if (existsSync(candidate)) return candidate
  }
  assert.fail('Missing maiyulao-cad binary (set MAIYULAO_CAD_BIN or build debug target)')
}

type StartupInfo = {
  ok: boolean
  url: string
  origin: string
  token: string
  host: string
  port: number
  file: string | null
  ui_source: string
}

const tempWorkRoot = mkdtempSync(path.join(tmpdir(), 'rust-web-smoke-'))
let proc: ChildProcess | null = null
let startup: StartupInfo

before(async () => {
  const bin = resolveBinary()
  proc = spawn(bin, ['web', '--no-open', '--port=0', '--json'], {
    cwd: repoRoot,
    env: {
      ...process.env,
      MAIYULAO_WEB_WORK_DIR: tempWorkRoot,
    },
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  const lines = createInterface({ input: proc.stdout! })
  const timer = setTimeout(() => {
    proc?.kill('SIGKILL')
  }, 30_000)
  try {
    for await (const line of lines) {
      const trimmed = line.trim()
      if (!trimmed.startsWith('{')) continue
      startup = JSON.parse(trimmed) as StartupInfo
      break
    }
  } finally {
    clearTimeout(timer)
    lines.close()
  }
  assert.ok(startup?.ok, 'maiyulao-cad web failed to emit startup JSON')
  assert.ok(startup.port > 0, `expected valid ephemeral port, got ${startup.port}`)
  assert.ok(startup.url.includes(`#token=${startup.token}`), 'launch url must include #token=')
  assert.ok(['embedded', 'ui-dir'].includes(startup.ui_source), `unexpected ui_source=${startup.ui_source}`)
}, { timeout: 35_000 })

after(async () => {
  if (proc && proc.exitCode === null) {
    proc.kill('SIGTERM')
    await once(proc, 'exit')
  }
  rmSync(tempWorkRoot, { recursive: true, force: true })
})

async function apiFetch(route: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers)
  if (!headers.has('x-maiyulao-client')) headers.set('x-maiyulao-client', 'web')
  if (!headers.has('sec-fetch-site')) headers.set('sec-fetch-site', 'same-origin')
  if (!headers.has('sec-fetch-mode')) headers.set('sec-fetch-mode', 'cors')
  if (!headers.has('authorization')) headers.set('authorization', `Bearer ${startup.token}`)
  return fetch(`${startup.origin}/api${route}`, { ...init, headers })
}

async function apiOk(route: string, init: RequestInit = {}): Promise<Response> {
  const res = await apiFetch(route, init)
  if (!res.ok) assert.fail(`${route}: HTTP ${res.status} ${await res.text()}`)
  return res
}

const getJson = async <T>(route: string) => (await apiOk(route)).json() as Promise<T>
const postJson = (route: string, body?: object) =>
  apiOk(route, {
    method: 'POST',
    headers: body ? { 'content-type': 'application/json' } : {},
    body: body ? JSON.stringify(body) : undefined,
  })

test('embedded web asset security headers and bearer/origin guards work', async () => {
  const page = await fetch(`${startup.origin}/`)
  assert.equal(page.status, 200)
  const csp = page.headers.get('content-security-policy') ?? ''
  assert.ok(csp.includes("default-src 'self'"), `missing CSP header: ${csp}`)
  const html = await page.text()
  assert.ok(html.includes('<html') && html.includes('</html>'))

  const missingToken = await fetch(`${startup.origin}/api/samples`, {
    headers: { 'x-maiyulao-client': 'web', 'sec-fetch-site': 'same-origin' },
  })
  assert.equal(missingToken.status, 403)

  const missingSecFetch = await fetch(`${startup.origin}/api/samples`, {
    headers: { 'x-maiyulao-client': 'web', authorization: `Bearer ${startup.token}` },
  })
  assert.equal(missingSecFetch.status, 403)

  const evilOrigin = await apiFetch('/samples', {
    headers: { origin: 'https://evil.example' },
  })
  assert.equal(evilOrigin.status, 403)

  const samples = await getJson<string[]>('/samples')
  assert.ok(samples.includes('architectural_example-imperial.dwg'))
  assert.ok(samples.includes('canteen.dwg'))

  const assistant = await getJson<{ state: string }>('/assistant')
  assert.equal(assistant.state, 'missing')
  const askResp = await apiFetch('/docs/nonexistent/ask', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({}),
  })
  assert.equal(askResp.status, 503)
  assert.equal(((await askResp.json()) as { code: string }).code, 'ASSISTANT_UNAVAILABLE')
})

test('new drawings support units, empty Model SVG, mtext, and filename export without -edited', { timeout: 60_000 }, async () => {
  const created = (await (await postJson('/docs/new?units=mm')).json()) as Doc
  assert.equal(created.name, 'Drawing1.dwg')
  assert.equal(created.isNew, true)

  const svgResp = await apiOk(`/docs/${created.id}/drawing.svg?layout=Model&theme=dark`)
  assert.equal(svgResp.headers.get('x-cad-elements'), '0')
  assert.equal(svgResp.headers.get('x-cad-can-order'), '1')
  assert.ok(Number(svgResp.headers.get('x-cad-width')) > 0)
  assert.ok(Number(svgResp.headers.get('x-cad-height')) > 0)

  const edited = (await (
    await postJson(`/docs/${created.id}/edit`, {
      action: {
        op: 'add',
        layer: '0',
        shapes: [{ type: 'mtext', at: [10, 10], value: 'Line 1\nLine 2', height: 250, width: 0 }],
      },
      targets: [],
    })
  ).json()) as EditResult
  assert.equal(edited.doc.isNew, true)
  assert.deepEqual(edited.skipped, [])

  const downloaded = await postJson(`/docs/${edited.doc.id}/export`, {
    kind: 'drawing',
    layout: 'Model',
    notes: [],
    includeAudit: false,
  })
  const disp = downloaded.headers.get('content-disposition') ?? ''
  assert.ok(disp.includes('Drawing1.dwg'), `expected Drawing1.dwg in '${disp}'`)
  assert.ok(!disp.includes('-edited'), `new drawing export must not contain -edited: '${disp}'`)
})

test('native pure-Rust web routes cover SVG, SnapBinaryV1, inspect, measure, edit, diff and exports', { timeout: 90_000 }, async () => {
  const doc = (await (await postJson('/samples?name=architectural_example-imperial.dwg')).json()) as Doc
  const sheet = `/docs/${doc.id}`
  const model = '?layout=Model'

  const svgResp = await apiOk(`${sheet}/drawing.svg${model}&theme=dark`)
  assert.ok((svgResp.headers.get('content-type') ?? '').includes('image/svg+xml'))
  assert.equal(svgResp.headers.get('x-cad-can-order'), '1')
  assert.ok(Number(svgResp.headers.get('x-cad-width')) > 0)
  assert.ok(Number(svgResp.headers.get('x-cad-height')) > 0)
  assert.ok(Number(svgResp.headers.get('x-cad-elements')) > 0)
  assert.ok((svgResp.headers.get('x-cad-bbox') ?? '').split(',').length === 4)
  const svgText = await svgResp.text()
  assert.ok(svgText.includes('<svg'))

  const drawingJson = await getJson<{ canOrder?: boolean; layout: string }>(`${sheet}/drawing${model}&theme=dark`)
  assert.equal(drawingJson.canOrder, true)
  assert.equal(drawingJson.layout, 'Model')

  const snapResp = await apiOk(`${sheet}/snap.bin${model}`)
  assert.ok((snapResp.headers.get('content-type') ?? '').includes('application/octet-stream'))
  const snapBuf = await snapResp.arrayBuffer()
  assert.equal(Buffer.from(snapBuf, 0, 4).toString('ascii'), 'SNAP')
  const snap = decodeSnapBinary(snapBuf)
  assert.ok(snap.layers.length > 0 && snap.objects.length > 0 && snap.edges.length > 0)

  const [inspectPayload] = await Promise.all([
    getJson<{ inspect: { active_layout: string; visible_entities: number } }>(`${sheet}/inspect${model}`),
    getJson(`${sheet}/layers${model}`),
    getJson(`${sheet}/measure${model}`),
    getJson(`${sheet}/rooms${model}`),
    getJson(`${sheet}/audit${model}`),
  ])
  assert.equal(inspectPayload.inspect.active_layout, 'Model')
  assert.ok(inspectPayload.inspect.visible_entities > 0)
  assert.ok((await getJson<LayerInfo[]>(`${sheet}/layer-table`)).some(({ name }) => name === '0'))
  assert.ok(Object.keys(await getJson<Properties>(`${sheet}/properties`)).length > 0)

  const searchRes = await getJson<{ total: number }>(`${sheet}/search${model}&text=A%09B%00`)
  assert.equal(typeof searchRes.total, 'number')

  const added = (await (
    await postJson(`${sheet}/edit`, {
      action: {
        op: 'add',
        layer: '0',
        shapes: [
          { type: 'line', from: [10, 10], to: [60, 10] },
          { type: 'mtext', at: [10, 20], value: 'Note A\nNote B', height: 5, width: 0 },
        ],
      },
      targets: [],
    })
  ).json()) as EditResult
  assert.deepEqual(added.skipped, [])

  const picked = await getJson<{ entities: Entity[] }>(`/docs/${added.doc.id}/at${model}&bbox=9,9,61,11`)
  const line = picked.entities.find(({ etype, length }) => etype === 'LINE' && Math.abs(length - 50) < 1e-6)
  assert.ok(line, 'added line must be queryable via R-tree /at')

  const byHandle = await getJson<{ entities: Entity[] }>(
    `/docs/${added.doc.id}/objects${model}&handles=${encodeURIComponent(line.handle_hex)}`,
  )
  assert.equal(byHandle.entities[0]?.handle_hex, line.handle_hex)

  const ordered = (await (
    await postJson(`/docs/${added.doc.id}/edit`, {
      action: { op: 'draw_order', to: 'back' },
      targets: [{ handle_hex: line.handle_hex, etype: line.etype }],
    })
  ).json()) as EditResult
  assert.deepEqual(ordered.skipped, [])

  const moved = (await (
    await postJson(`/docs/${ordered.doc.id}/edit`, {
      action: { op: 'move', delta: [0, 5] },
      targets: [{ handle_hex: line.handle_hex, etype: line.etype }],
    })
  ).json()) as EditResult
  assert.deepEqual(moved.skipped, [])

  const diffRes = await getJson<{ modified: number; total_changes: number }>(
    `/diff?before=${doc.id}&after=${moved.doc.id}&layout=Model`,
  )
  assert.ok(diffRes.total_changes >= 1)
  const redline = await postJson(`/diff/pdf?before=${doc.id}&after=${moved.doc.id}&layout=Model`)
  assert.ok((await redline.text()).startsWith('%PDF'))

  const expectedExports: Record<string, [string, string]> = {
    drawing: ['AC10', 'architectural_example-imperial-edited.dwg'],
    dxf: ['  0', 'architectural_example-imperial.dxf'],
    pdf: ['%PDF', 'architectural_example-imperial.pdf'],
    'pdf-all': ['%PDF', 'architectural_example-imperial-all-sheets.pdf'],
    svg: ['<?xml', 'architectural_example-imperial.svg'],
    png: ['\u0089PNG', 'architectural_example-imperial.png'],
    'csv-blocks': ['', 'architectural_example-imperial-blocks.csv'],
    'csv-layers': ['', 'architectural_example-imperial-layers.csv'],
    'notes-dwg': ['AC10', 'architectural_example-imperial-reviewed.dwg'],
    'notes-dxf': ['  0', 'architectural_example-imperial-reviewed.dxf'],
  }
  const notes = [{ x: 10, y: 10, message: '检查 this' }]
  await Promise.all(
    Object.entries(expectedExports).map(async ([kind, [prefix, expectedName]]) => {
      const resp = await postJson(`/docs/${moved.doc.id}/export`, {
        kind,
        layout: 'Model',
        notes,
        includeAudit: false,
      })
      const disp = resp.headers.get('content-disposition') ?? ''
      assert.ok(
        disp.includes(encodeURIComponent(expectedName)),
        `${kind}: Content-Disposition '${disp}' missing '${expectedName}'`,
      )
      const bytes = Buffer.from(await resp.arrayBuffer()).toString('latin1')
      assert.ok(bytes.length > 0 && bytes.startsWith(prefix), `${kind}: unexpected header`)
    }),
  )
})

test('handles real-scale 48k-entity canteen.dwg SVG and SnapBinaryV1 rapidly', { timeout: 60_000 }, async () => {
  const doc = (await (await postJson('/samples?name=canteen.dwg')).json()) as Doc
  const svgResp = await apiOk(`/docs/${doc.id}/drawing.svg?layout=Model&theme=light`)
  assert.ok(Number(svgResp.headers.get('x-cad-elements')) > 1000)

  const snapResp = await apiOk(`/docs/${doc.id}/snap.bin?layout=Model`)
  const snap = decodeSnapBinary(await snapResp.arrayBuffer())
  assert.ok(snap.edges.length > 10000, `expected >10k snap edges, got ${snap.edges.length}`)
})

test('cleans temporary work directories on SIGTERM', { timeout: 15_000, skip: process.platform === 'win32' }, async () => {
  const activeDirs = readdirSync(tempWorkRoot).filter((name) => name.startsWith('maiyulao-web-'))
  assert.equal(activeDirs.length, 1, `expected active work dir, got ${activeDirs.join(', ')}`)
  assert.ok(proc && proc.exitCode === null)
  proc.kill('SIGTERM')
  const [code] = await once(proc, 'exit')
  proc = null
  assert.equal(code, 0)
  const remaining = readdirSync(tempWorkRoot).filter((name) => name.startsWith('maiyulao-web-'))
  assert.deepEqual(remaining, [])
})
