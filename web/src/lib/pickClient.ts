import type { Box } from '../../shared/types.ts'
import type { Picked } from './types.ts'
import { attachPackedCoords } from './pickBinary.ts'
import type { PickWorkerIn, PickWorkerOut } from './pickWorker.ts'

export type PickSceneHandle = { docId: string; layout: string; key: string }

type Pending = {
  resolve: (out: PickWorkerOut & { ok: true }) => void
  reject: (err: Error) => void
  sceneKey?: string
  cleanup?: () => void
}

let worker: Worker | null = null
let seq = 0
const pending = new Map<number, Pending>()
const loadedKeys = new Set<string>()

/** Typed error emitted when `pickWorker` no longer holds the requested sheet scene. */
export class PickSceneNotLoadedError extends Error {
  constructor(message = 'Pick scene not loaded') {
    super(message)
  }
}

/** True when `handle` is still resident inside `pickWorker`. */
export const isPickSceneLoaded = (handle: PickSceneHandle): boolean => loadedKeys.has(handle.key)

/** True when browser Web Workers and OffscreenCanvas are available for binary pick/panel paths. */
export const canBinaryPick = (): boolean =>
  typeof Worker !== 'undefined' && typeof OffscreenCanvas !== 'undefined'

function ensureWorker(): Worker {
  if (worker) return worker
  worker = new Worker(new URL('./pickWorker.ts', import.meta.url), { type: 'module' })
  worker.onmessage = (event: MessageEvent<PickWorkerOut>) => {
    const msg = event.data
    if (msg.ok && msg.type === 'loaded') {
      for (const evicted of msg.evicted) loadedKeys.delete(evicted)
      loadedKeys.add(msg.key)
    }
    const slot = pending.get(msg.id)
    if (!slot) return
    pending.delete(msg.id)
    slot.cleanup?.()
    if (msg.ok) slot.resolve(msg)
    else if (msg.errorCode === 'SCENE_NOT_LOADED') {
      if (slot.sceneKey) loadedKeys.delete(slot.sceneKey)
      slot.reject(new PickSceneNotLoadedError(msg.message))
    } else {
      slot.reject(new Error(msg.message))
    }
  }
  worker.onerror = () => {
    loadedKeys.clear()
    for (const [, slot] of pending) {
      slot.cleanup?.()
      slot.reject(new Error('Pick worker failed'))
    }
    pending.clear()
    worker?.terminate()
    worker = null
  }
  return worker
}

function abortError(): Error {
  return new DOMException('Aborted', 'AbortError')
}

function callWorker(
  msg: PickWorkerIn,
  transfer?: Transferable[],
  signal?: AbortSignal,
): Promise<PickWorkerOut & { ok: true }> {
  if (signal?.aborted) return Promise.reject(abortError())
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      pending.delete(msg.id)
      reject(abortError())
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    pending.set(msg.id, {
      resolve,
      reject,
      sceneKey: msg.key,
      cleanup: signal ? () => signal.removeEventListener('abort', onAbort) : undefined,
    })
    ensureWorker().postMessage(msg, transfer ?? [])
  })
}

/** Transfer a `CPCK` binary buffer into `pickWorker` and build its `Flatbush` index off-thread. */
export async function loadPickScene(
  docId: string,
  layout: string,
  buffer: ArrayBuffer,
  signal?: AbortSignal,
): Promise<PickSceneHandle> {
  const key = `${docId}\0${layout}`
  seq += 1
  await callWorker({ id: seq, type: 'load', key, buffer }, [buffer], signal)
  return { docId, layout, key }
}

function unwrapPicked(out: PickWorkerOut & { ok: true }): Picked {
  if (out.type !== 'result') throw new Error('Unexpected pick worker response')
  const { units, entities, truncated, packedCoords } = out.result
  return { units, entities: attachPackedCoords(entities, packedCoords), truncated }
}

/** Query smallest visible object touching `area` inside `pickWorker` with zero HTTP traffic. */
export async function pickPointOffThread(
  handle: PickSceneHandle,
  area: Box,
  hidden: ReadonlySet<string>,
  exclude?: ReadonlySet<string>,
  signal?: AbortSignal,
): Promise<Picked> {
  seq += 1
  const out = await callWorker(
    { id: seq, type: 'point', key: handle.key, area, hidden: [...hidden], exclude: exclude ? [...exclude] : [] },
    undefined,
    signal,
  )
  return unwrapPicked(out)
}

/** Query visible objects in a window or crossing box inside `pickWorker` with zero HTTP traffic. */
export async function pickAreaOffThread(
  handle: PickSceneHandle,
  box: Box,
  crossing: boolean,
  hidden: ReadonlySet<string>,
  signal?: AbortSignal,
  limit = 100_000,
): Promise<Picked> {
  seq += 1
  const out = await callWorker(
    { id: seq, type: 'area', key: handle.key, box, crossing, hidden: [...hidden], limit },
    undefined,
    signal,
  )
  return unwrapPicked(out)
}

/** Look up objects by handle inside `pickWorker` with zero HTTP traffic. */
export async function pickHandlesOffThread(
  handle: PickSceneHandle,
  handles: string[],
  signal?: AbortSignal,
): Promise<Picked> {
  seq += 1
  const out = await callWorker(
    { id: seq, type: 'handles', key: handle.key, handles },
    undefined,
    signal,
  )
  return unwrapPicked(out)
}
