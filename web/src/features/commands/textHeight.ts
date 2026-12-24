/** Small, but still readable when the whole drawing is on screen. */
const SHARE = 0.01

/** A height that suits the drawing: the one most of its text has, or else a round number for its size. */
export function usualHeight(texts: { height: number }[], drawingSize: number): number {
  const counts = new Map<number, number>()
  for (const { height } of texts) if (height > 0) counts.set(height, (counts.get(height) ?? 0) + 1)
  const [usual] = [...counts].sort((a, b) => b[1] - a[1])
  if (usual) return usual[0]
  return Number((drawingSize > 0 ? drawingSize * SHARE : 1).toPrecision(1))
}
