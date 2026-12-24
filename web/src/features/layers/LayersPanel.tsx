import { EyeIcon, EyeOffIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { count } from '../../lib/format'
import type { LayerGroup } from '../../lib/types'
import { ScrollArea } from '../../ui/ScrollArea'
import { tip } from '../../ui/tip'

type Props = {
  layers: LayerGroup[]
  paint: (layer: string) => string
  hidden: ReadonlySet<string>
  onToggle: (layer: string) => void
  onShowAll: () => void
  onHideAll: () => void
}

export function LayersPanel({ layers, paint, hidden, onToggle, onShowAll, onHideAll }: Props) {
  const { t } = useI18n()
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex h-9 shrink-0 items-center gap-1.5 px-5">
        <h2 className="text-xs font-medium text-muted">{t.layers.title}</h2>
        <span className="font-mono text-xs text-muted/70 tabular-nums">{layers.length}</span>
        <button
          type="button"
          className="ml-auto text-xs text-muted hover:text-ink"
          onClick={hidden.size > 0 ? onShowAll : onHideAll}
        >
          {hidden.size > 0 ? t.layers.showAll : t.layers.hideAll}
        </button>
      </header>
      <ScrollArea className="min-h-0 flex-1 px-3 pb-3">
        {layers.map(({ layer, count: total }) => {
          const off = hidden.has(layer)
          return (
            <button
              key={layer}
              type="button"
              aria-pressed={!off}
              aria-label={t.layers.state(layer, off)}
              className={`group row px-2 py-1 ${off ? 'opacity-50' : ''}`}
              onClick={() => onToggle(layer)}
            >
              <span className="size-2 shrink-0 rounded-[3px]" style={{ background: paint(layer) }} />
              <span className="min-w-0 flex-1 truncate font-medium" {...tip(layer)}>{layer}</span>
              {off ? (
                <EyeOffIcon className="size-3.5 text-muted" />
              ) : (
                <>
                  <span className="font-mono text-xs text-muted tabular-nums group-hover:hidden">{count(total)}</span>
                  <EyeIcon className="hidden size-3.5 text-muted group-hover:block" />
                </>
              )}
            </button>
          )
        })}
      </ScrollArea>
    </div>
  )
}
