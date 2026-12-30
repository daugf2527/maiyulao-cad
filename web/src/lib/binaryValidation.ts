/** Validate monotonic UTF-8 string end offsets inside a binary blob table. */
export function validateStringEnds(strEnds: Uint32Array, blobLen: number, label: string): void {
  let prev = 0
  for (let i = 0; i < strEnds.length; i += 1) {
    const end = strEnds[i]!
    if (end < prev || end > blobLen) throw new Error(`${label} binary string offset out of bounds`)
    prev = end
  }
}

/** Validate monotonic non-negative CSR offset array bounded by `limit`. */
export function validateCsrStarts(starts: Uint32Array, count: number, limit: number, label: string): void {
  if (starts.length !== count + 1) throw new Error(`${label} binary CSR length mismatch`)
  let prev = 0
  for (let i = 0; i <= count; i += 1) {
    const cur = starts[i]!
    if (cur < prev || cur > limit) throw new Error(`${label} binary CSR slice out of bounds`)
    prev = cur
  }
}

/** Validate a required string index (`0 <= idx < strCount`) or optional index (`>= -1`). */
export function checkStringIndex(idx: number, strCount: number, optional: boolean, label: string): void {
  if (optional && idx === -1) return
  if (idx < 0 || idx >= strCount) throw new Error(`${label} binary string index out of bounds`)
}
