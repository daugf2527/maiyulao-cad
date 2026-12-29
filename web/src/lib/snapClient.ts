import type { SnapGeometry } from '../../shared/types.ts'
import { decodeSnapBinary } from './snapBinary.ts'
import { packedToSnapGeometry } from './snapPacked.ts'
import type { SnapWorkerIn, SnapWorkerOut } from './snapWorker.ts'

type Pending = { resolve: (g: SnapGeometry) => void; reject: (e: Error) => void }

let worker: Worker | null = null
let seq = 0
const pending = new Map<number, Pending>()

function ensureWorker(): Worker {
  if (worker) return worker
  worker = new Worker(new URL('./snapWorker.ts', import.meta.url), { type: 'module' })
  worker.onmessage = (event: MessageEvent<SnapWorkerOut>) => {
    const msg = event.data
    const slot = pending.get(msg.id)
    if (!slot) return
    pending.delete(msg.id)
    if (msg.ok) slot.resolve(packedToSnapGeometry(msg.packed))
    else slot.reject(new Error(msg.message))
  }
  worker.onerror = () => {
    for (const [, slot] of pending) slot.reject(new Error('Snap worker failed'))
    pending.clear()
    worker?.terminate()
    worker = null
  }
  return worker
}

/** Decode `SnapBinaryV1` off-main-thread into packed `Flatbush` trees when Web Workers are available. */
export function decodeSnapOffThread(buffer: ArrayBuffer): Promise<SnapGeometry> {
  if (typeof Worker === 'undefined' || typeof OffscreenCanvas === 'undefined') {
    return Promise.resolve(decodeSnapBinary(buffer))
  }
  return new Promise((resolve, reject) => {
    seq += 1
    const id = seq
    pending.set(id, { resolve, reject })
    const msg: SnapWorkerIn = { id, buffer }
    ensureWorker().postMessage(msg, { transfer: [buffer] })
  })
}
