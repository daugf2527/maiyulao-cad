import type { Box } from '../../shared/types.ts'
import {
  decodePickBinary,
  queryPickArea,
  queryPickHandles,
  queryPickPoint,
  type PickScene,
  type PickWireResult,
} from './pickBinary.ts'

export type PickWorkerIn =
  | { id: number; type: 'load'; key: string; buffer: ArrayBuffer }
  | { id: number; type: 'point'; key: string; area: Box; hidden: string[]; exclude: string[] }
  | { id: number; type: 'area'; key: string; box: Box; crossing: boolean; hidden: string[]; limit: number }
  | { id: number; type: 'handles'; key: string; handles: string[] }

export type PickWorkerOut =
  | { id: number; ok: true; type: 'loaded'; key: string; evicted: string[] }
  | { id: number; ok: true; type: 'result'; result: PickWireResult }
  | { id: number; ok: false; message: string; errorCode?: 'SCENE_NOT_LOADED' }

const MAX_SCENES = 8
const scenes = new Map<string, PickScene>()

class SceneNotLoadedError extends Error {
  constructor() {
    super('Pick scene not loaded')
  }
}

function getScene(key: string): PickScene {
  const s = scenes.get(key)
  if (!s) throw new SceneNotLoadedError()
  scenes.delete(key)
  scenes.set(key, s)
  return s
}

function postResult(id: number, result: PickWireResult) {
  const msg: PickWorkerOut = { id, ok: true, type: 'result', result }
  if (result.packedCoords) {
    (self as unknown as Worker).postMessage(msg, [result.packedCoords.buffer])
  } else {
    (self as unknown as Worker).postMessage(msg)
  }
}

self.onmessage = (event: MessageEvent<PickWorkerIn>) => {
  const msg = event.data
  try {
    if (msg.type === 'load') {
      const decoded = decodePickBinary(msg.buffer)
      scenes.delete(msg.key)
      const evicted: string[] = []
      while (scenes.size >= MAX_SCENES) {
        const oldest = scenes.keys().next().value
        if (oldest === undefined) break
        scenes.delete(oldest)
        evicted.push(oldest)
      }
      scenes.set(msg.key, decoded)
      self.postMessage({ id: msg.id, ok: true, type: 'loaded', key: msg.key, evicted } satisfies PickWorkerOut)
      return
    }
    const scene = getScene(msg.key)
    if (msg.type === 'point') {
      postResult(msg.id, queryPickPoint(scene, msg.area, new Set(msg.hidden), msg.exclude.length > 0 ? new Set(msg.exclude) : undefined))
    } else if (msg.type === 'area') {
      postResult(msg.id, queryPickArea(scene, msg.box, msg.crossing, new Set(msg.hidden), msg.limit))
    } else {
      postResult(msg.id, queryPickHandles(scene, msg.handles))
    }
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err)
    const errorCode = err instanceof SceneNotLoadedError ? 'SCENE_NOT_LOADED' : undefined
    self.postMessage({ id: msg.id, ok: false, message, errorCode } satisfies PickWorkerOut)
  }
}
