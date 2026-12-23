import type { EditTarget } from '../../shared/types.ts'

/** What the CLI refused in one try. Empty when the edit worked. */
export type Refusal = {
  handles: Set<string>
  /** True when the object is allowed together with others, such as a hatch with its outline. */
  linked: boolean
}

/** The CLI names one object for each try. Several small groups at the same time find them all much sooner. */
const GROUPS = 6

const without = (targets: EditTarget[], { handles }: Refusal) => targets.filter((target) => !handles.has(target.handle_hex))

/** Finds the objects that can be changed together, by leaving out what the CLI refuses. */
export async function leaveOut(
  targets: EditTarget[],
  attempt: (targets: EditTarget[], last: boolean) => Promise<Refusal>,
): Promise<EditTarget[]> {
  const first = await attempt(targets, true)
  if (first.handles.size === 0) return targets

  const rest = without(targets, first)
  const size = Math.max(1, Math.ceil(rest.length / GROUPS))
  const groups = Array.from({ length: Math.ceil(rest.length / size) }, (_, i) => rest.slice(i * size, (i + 1) * size))
  const allowed = await Promise.all(
    groups.map(async (group) => {
      // A linked object may only be missing its partner from another group, so the whole selection decides about it below.
      const undecided: EditTarget[] = []
      let left = group
      while (left.length > 0) {
        const refusal = await attempt(left, false)
        if (refusal.handles.size === 0) break
        if (refusal.linked) undecided.push(...left.filter((target) => refusal.handles.has(target.handle_hex)))
        left = without(left, refusal)
      }
      return [...left, ...undecided]
    }),
  )

  let left = allowed.flat()
  while (left.length > 0) {
    const refusal = await attempt(left, true)
    if (refusal.handles.size === 0) break
    left = without(left, refusal)
  }
  return left
}
