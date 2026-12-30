import { createElement, type ReactNode } from 'react'
import { XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { tip } from '../../ui/tip'
import { KIND_ICONS, type Mention } from './mentions'

/** The layers and blocks on the question that is being written, and what else belongs beside them. */
export function MentionRow({ mentions, onChange, children }: { mentions: Mention[]; onChange: (mentions: Mention[]) => void; children?: ReactNode }) {
  const { ask } = useI18n().t
  if (mentions.length === 0 && !children) return null
  return (
    <div className="flex flex-wrap gap-1 px-1.5 pt-1.5">
      {mentions.map((one) => (
        <Chip
          key={`${one.kind} ${one.name}`}
          icon={createElement(KIND_ICONS[one.kind], { className: 'size-3' })}
          name={one.name}
          remove={ask.remove(one.name)}
          onRemove={() => onChange(mentions.filter((other) => other !== one))}
        />
      ))}
      {children}
    </div>
  )
}

export function Chip({ icon, name, hint = name, remove, onRemove }: { icon: ReactNode; name: string; hint?: string; remove: string; onRemove: () => void }) {
  return (
    <span className="pop flex h-(--control) max-w-full items-center gap-1.5 rounded-lg bg-(--press) pr-1 pl-2 text-xs text-body">
      <span className="shrink-0 text-muted" aria-hidden="true">{icon}</span>
      <span {...tip(hint)} className="max-w-36 truncate">{name}</span>
      <button type="button" aria-label={remove} className="grid size-4.5 shrink-0 place-items-center rounded text-muted hover:bg-(--hover) hover:text-ink" onClick={onRemove}><XIcon className="size-3" /></button>
    </span>
  )
}
