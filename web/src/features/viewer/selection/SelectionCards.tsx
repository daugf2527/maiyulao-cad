import { useI18n } from '../../../i18n/useI18n'
import { count } from '../../../lib/format'
import type { Entity, Units } from '../../../lib/types'
import { Fact } from '../../../ui/Fact'
import { FloatingCard } from '../../../ui/FloatingCard'
import { ScrollArea } from '../../../ui/ScrollArea'

type Common = { units?: Units; onClose: () => void }

export function EntityCard({ entity, units, onClose }: Common & { entity: Entity }) {
  const { t, fmt } = useI18n()
  return (
    <FloatingCard title={fmt.entityName(entity.etype)} onClose={onClose}>
      {entity.text && <p className="mb-2 line-clamp-4 whitespace-pre-line text-ink">{entity.text}</p>}
      <div className="flex flex-col gap-1">
        <Fact mono name={t.selection.layer} value={entity.layer} />
        {entity.length > 0 && <Fact mono name={t.selection.length} value={fmt.length(entity.length, units)} />}
        {entity.area > 0 && <Fact mono name={t.selection.area} value={fmt.area(entity.area, units)} />}
        <Fact mono name={t.selection.id} value={entity.handle_hex} />
      </div>
    </FloatingCard>
  )
}

export function GroupCard({ entities, units, onClose }: Common & { entities: Entity[] }) {
  const { t, fmt } = useI18n()
  const kinds = new Map<string, number>()
  for (const { etype } of entities) {
    const name = fmt.entityName(etype)
    kinds.set(name, (kinds.get(name) ?? 0) + 1)
  }
  const length = entities.reduce((sum, entity) => sum + entity.length, 0)
  return (
    <FloatingCard title={t.selection.count(entities.length)} onClose={onClose}>
      <ScrollArea className="flex max-h-56 flex-col gap-1">
        {[...kinds].sort((a, b) => b[1] - a[1]).map(([name, total]) => <Fact key={name} mono name={name} value={count(total)} />)}
        <Fact mono name={t.selection.totalLength} value={fmt.length(length, units)} />
      </ScrollArea>
    </FloatingCard>
  )
}
