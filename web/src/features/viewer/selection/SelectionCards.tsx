import * as fmt from '../../../lib/format'
import type { Entity, Units } from '../../../lib/types'
import { Fact } from '../../../ui/Fact'
import { FloatingCard } from '../../../ui/FloatingCard'

type Common = { units?: Units; onClose: () => void }

export function EntityCard({ entity, units, onClose }: Common & { entity: Entity }) {
  return (
    <FloatingCard title={fmt.entityName(entity.etype)} onClose={onClose}>
      {entity.text && <p className="mb-2 line-clamp-4 whitespace-pre-line text-ink">{entity.text}</p>}
      <div className="flex flex-col gap-1">
        <Fact mono name="Layer" value={entity.layer} />
        {entity.length > 0 && <Fact mono name="Length" value={fmt.length(entity.length, units)} />}
        {entity.area > 0 && <Fact mono name="Area" value={fmt.area(entity.area, units)} />}
        <Fact mono name="ID" value={entity.handle_hex} />
      </div>
    </FloatingCard>
  )
}

export function GroupCard({ entities, units, onClose }: Common & { entities: Entity[] }) {
  const kinds = new Map<string, number>()
  for (const { etype } of entities) {
    const name = fmt.entityName(etype)
    kinds.set(name, (kinds.get(name) ?? 0) + 1)
  }
  const total = entities.reduce((sum, entity) => sum + entity.length, 0)
  return (
    <FloatingCard title={`${fmt.plural(entities.length, 'object')} selected`} onClose={onClose}>
      <div className="flex max-h-56 flex-col gap-1 overflow-y-auto">
        {[...kinds].sort((a, b) => b[1] - a[1]).map(([name, count]) => <Fact key={name} mono name={name} value={fmt.count(count)} />)}
        <Fact mono name="Total length" value={fmt.length(total, units)} />
      </div>
    </FloatingCard>
  )
}
