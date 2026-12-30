import { packSnapBinary, type PackedSnapData } from './snapPacked.ts'

export type SnapWorkerIn = { id: number; buffer: ArrayBuffer }
export type SnapWorkerOut =
  | { id: number; ok: true; packed: PackedSnapData }
  | { id: number; ok: false; message: string }

self.onmessage = (event: MessageEvent<SnapWorkerIn>) => {
  const { id, buffer } = event.data
  try {
    const packed = packSnapBinary(buffer)
    const transfer: Transferable[] = [packed.raw, packed.ownerOffsets.buffer, packed.ownerEdges.buffer, packed.ownerSegCounts.buffer]
    if (packed.edgeTreeData instanceof ArrayBuffer) transfer.push(packed.edgeTreeData)
    if (packed.endTreeData instanceof ArrayBuffer) transfer.push(packed.endTreeData)
    const out: SnapWorkerOut = { id, ok: true, packed }
    self.postMessage(out, { transfer })
  } catch (err) {
    const message = err instanceof Error ? err.message : 'Invalid snap binary'
    const out: SnapWorkerOut = { id, ok: false, message }
    self.postMessage(out)
  }
}
