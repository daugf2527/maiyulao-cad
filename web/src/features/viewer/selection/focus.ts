import type { Box } from '../../../../shared/types.ts'
import { boxAround } from '../../../../shared/box.ts'
import { changeKey } from '../../../lib/format.ts'
import type { Change, Diff, DimIssue, Entity, Instances, Room, RoomPolygon, Side, Tab, Units } from '../../../lib/types.ts'

export type Tone = 'accent' | 'warn' | 'added' | 'removed'
/** Something to point out with a box around it. */
export type Mark = { key: string; box: Box; tone: Tone; dashed?: boolean }

/** The one thing the person is looking at now. */
export type Focus =
  | { kind: 'block'; name: string }
  | { kind: 'room'; room: Room }
  | { kind: 'issue'; issue: DimIssue }
  | { kind: 'change'; change: Change }
  /** A part of the drawing, without any object of its own. */
  | { kind: 'area'; box: Box }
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
    const key = changeKey(change)
    return [{ key: `${key}-${i}`, box: change.bbox, tone: CHANGE_TONES[change.status], dashed: key !== active }]
  })
}

/** Everything to point out on the drawing for the open tab and the current focus. */
export function marksFor({ focus, tab, side, diff, issues, instances, issueSize }: Shown): Mark[] {
  const area: Mark[] = focus?.kind === 'area' ? [{ key: 'area', box: focus.box, tone: 'accent', dashed: true }] : []
  if (tab === 'compare' && diff) return [...changeMarks(diff, side, focus?.kind === 'change' ? changeKey(focus.change) : null), ...area]
  if (area.length > 0) return area
  if (focus?.kind === 'block') {
    return (instances?.instances ?? []).flatMap((item, i) =>
      item.bbox && (item.canonical_block === focus.name || item.block_name === focus.name)
        ? [{ key: `${i}`, box: item.bbox, tone: 'accent' as const }]
        : [],
    )
  }
  const shown = [...(tab === 'check' ? issues : []), ...(focus?.kind === 'issue' ? [focus.issue] : [])]
  return shown.map((issue, i) => ({ key: `${issue.handle}-${i}`, box: boxAround(issue, issueSize), tone: 'warn', dashed: true }))
}

const NONE: Entity[] = []
export const selectionOf = (focus: Focus | null): Entity[] => (focus?.kind === 'entities' ? focus.entities : NONE)

const entityKey = (entity: Entity) => (entity.space ? `${entity.space}\0${entity.handle_hex}` : entity.handle_hex)

/** `toggle` is for fingers, which have no Shift key: a second tap takes the object out again. */
export type Take = 'add' | 'remove' | 'replace' | 'toggle'
export function select(focus: Focus | null, found: Entity[], units: Units, take: Take): Focus | null {
  const chosen = take === 'replace' ? NONE : selectionOf(focus)
  const without = (list: Entity[], other: Entity[]) => {
    const keys = new Set(other.map(entityKey))
    return list.filter((entity) => !keys.has(entityKey(entity)))
  }
  const added = without(found, chosen)
  const takesAway = take === 'remove' || (take === 'toggle' && added.length === 0)
  // What was already chosen keeps its place, so only the new objects have to be drawn.
  const entities = takesAway ? without(chosen, found) : [...chosen, ...added]
  return entities.length > 0 ? { kind: 'entities', entities, units } : null
}

export function roomOf(focus: Focus | null): RoomPolygon[] | null {
  if (focus?.kind !== 'room') return null
  const { net_polygons, vertices, holes } = focus.room
  return net_polygons ?? [{ points: vertices, holes: holes ?? [] }]
}
