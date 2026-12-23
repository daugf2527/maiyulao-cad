import type { Vec } from '../../../../shared/types'
import { boxAround } from '../../../lib/box'
import * as fmt from '../../../lib/format'
import type { Change, Diff, DimIssue, Entity, Instances, Room, Side, Tab, Units } from '../../../lib/types'
import type { Mark } from './Highlights'
import { outline } from './hitTest'

/** The one thing the person is looking at now. */
export type Focus =
  | { kind: 'block'; name: string }
  | { kind: 'room'; room: Room }
  | { kind: 'issue'; issue: DimIssue }
  | { kind: 'change'; change: Change }
  | { kind: 'entities'; entities: Entity[]; units?: Units }

type Shown = {
  focus: Focus | null
  tab: Tab
  side: Side
  diff?: Diff
  issues: DimIssue[]
  instances?: Instances
  /** Half the size of the box around a dimension problem, in world units. */
  issueSize: number
}

const CHANGE_TONES = { added: 'added', removed: 'removed', modified: 'warn' } as const

function changeMarks(diff: Diff, side: Side, active: string | null): Mark[] {
  const absent = side === 'before' ? 'added' : 'removed'
  return diff.changes.flatMap((change, i) => {
    if (!change.bbox || change.status === absent) return []
    const key = fmt.changeKey(change)
    return [{ key: `${key}-${i}`, box: change.bbox, tone: CHANGE_TONES[change.status], dashed: key !== active }]
  })
}

/** Everything to point out on the drawing for the open tab and the current focus. */
export function marksFor({ focus, tab, side, diff, issues, instances, issueSize }: Shown): Mark[] {
  if (tab === 'compare' && diff) return changeMarks(diff, side, focus?.kind === 'change' ? fmt.changeKey(focus.change) : null)
  if (focus?.kind === 'block') {
    return (instances?.instances ?? []).flatMap((item, i) =>
      item.bbox && (item.canonical_block === focus.name || item.block_name === focus.name)
        ? [{ key: `${i}`, box: item.bbox, tone: 'accent' as const }]
        : [],
    )
  }
  if (focus?.kind === 'entities') {
    return focus.entities.map((entity, i) => ({ key: `${i}`, box: entity.bbox, tone: 'accent', line: outline(entity) ?? undefined }))
  }
  const shown = [...(tab === 'check' ? issues : []), ...(focus?.kind === 'issue' ? [focus.issue] : [])]
  return shown.map((issue, i) => ({ key: `${issue.handle}-${i}`, box: boxAround(issue, issueSize), tone: 'warn', dashed: true }))
}

export const roomOf = (focus: Focus | null): Vec[] | null => (focus?.kind === 'room' ? focus.room.vertices : null)
