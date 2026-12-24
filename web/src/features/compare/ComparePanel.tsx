import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ArrowRightIcon, MinusIcon, PencilIcon, PlusIcon, UploadIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { changeKey } from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Change, ChangeStatus, Diff, Doc, Side } from '../../lib/types'
import { SaveButton } from '../../ui/Buttons'
import { ScrollArea } from '../../ui/ScrollArea'
import { Segments } from '../../ui/Segments'
import { Loaded, PanelHint } from '../../ui/Status'
import { tip } from '../../ui/tip'

type Props = {
  doc: Doc
  before: Doc | null
  layout: string
  side: Side
  active: string | null
  opening: boolean
  saving: boolean
  onChoose: () => void
  onClear: () => void
  onSide: (side: Side) => void
  onChange: (change: Change) => void
  onSave: () => void
}

const PAGE = 200
const ICONS = { added: PlusIcon, removed: MinusIcon, modified: PencilIcon }
const TONES: Record<ChangeStatus, string> = {
  added: 'bg-good-soft text-good', removed: 'bg-bad-soft text-bad', modified: 'bg-warn-soft text-warn',
}

export function ComparePanel(props: Props) {
  return props.before ? <Comparison {...props} before={props.before} /> : <ChooseOlder {...props} />
}

function ChooseOlder({ doc, opening, onChoose }: Props) {
  const { t } = useI18n()
  return (
    <div className="flex flex-col items-start gap-3 p-3">
      <div>
        <h2 className="font-semibold text-ink">{t.compare.title}</h2>
        <p className="mt-1 text-xs text-muted">
          {t.compare.intro(doc.name)}
        </p>
      </div>
      <button type="button" className="control outlined w-full" disabled={opening} onClick={onChoose}>
        <UploadIcon className="size-3.5" aria-hidden="true" />
        {opening ? t.compare.opening : t.compare.choose}
      </button>
    </div>
  )
}

function Comparison({ doc, before, layout, side, onClear, onSide, ...list }: Props & { before: Doc }) {
  const { t } = useI18n()
  const diff = useQuery(queries.diff(before.id, doc.id, layout))
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-col gap-3 p-3 pb-1.5">
        <p className="flex min-w-0 items-center gap-2 text-xs">
          <span className="truncate text-muted" {...tip(before.name)}>{before.name}</span>
          <ArrowRightIcon className="size-3.5 shrink-0 text-muted" aria-label={t.compare.comparedWith} />
          <span className="truncate font-medium text-ink" {...tip(doc.name)}>{doc.name}</span>
          <button type="button" className="ml-auto shrink-0 text-accent-ink hover:underline" onClick={onClear}>
            {t.compare.change}
          </button>
        </p>
        <Segments
          label={t.compare.shown}
          items={[{ id: 'before', label: t.compare.before }, { id: 'after', label: t.compare.after }]}
          value={side}
          onChange={onSide}
        />
      </div>
      <Loaded query={diff} title={t.compare.loading}>
        {(data) => <ChangeList diff={data} {...list} />}
      </Loaded>
    </div>
  )
}

function ChangeList({ diff, active, saving, onChange, onSave }: Pick<Props, 'active' | 'saving' | 'onChange' | 'onSave'> & { diff: Diff }) {
  const { t, fmt } = useI18n()
  const [limit, setLimit] = useState(PAGE)
  return (
    <>
      <p className="flex gap-4 px-3 py-1.5 text-xs">
        <span className="text-good">{t.compare.added(diff.added)}</span>
        <span className="text-warn">{t.compare.modified(diff.modified)}</span>
        <span className="text-bad">{t.compare.removed(diff.removed)}</span>
      </p>
      <ScrollArea className="flex min-h-0 flex-1 flex-col gap-1.5 px-3 py-1">
        {diff.changes.length === 0 && <PanelHint>{t.compare.same}</PanelHint>}
        {diff.changes.slice(0, limit).map((change, i) => {
          const Icon = ICONS[change.status]
          const selected = changeKey(change) === active
          return (
            <button
              key={`${changeKey(change)}-${i}`}
              type="button"
              aria-pressed={selected}
              disabled={!change.bbox}
              className={`row card shrink-0 p-2 ${selected ? 'is-active' : ''}`}
              onClick={() => onChange(change)}
            >
              <span className={`grid size-6 shrink-0 place-items-center rounded-lg ${TONES[change.status]}`}>
                <Icon className="size-3.5" aria-hidden="true" />
              </span>
              <span className="min-w-0">
                <span className="block truncate font-medium text-ink">
                  {t.compare.item[change.status](fmt.entityName(change.entity_type))}
                </span>
                <span className="block truncate text-xs text-muted">
                  {change.status === 'modified' ? fmt.changeDetail(change.detail) : t.compare.onLayer(change.layer)}
                </span>
              </span>
            </button>
          )
        })}
        {diff.changes.length > limit && (
          <button type="button" className="control outlined shrink-0" onClick={() => setLimit(limit + PAGE)}>
            {t.common.showMore}
          </button>
        )}
      </ScrollArea>
      <SaveButton saving={saving} onClick={onSave}>{t.compare.save}</SaveButton>
    </>
  )
}
