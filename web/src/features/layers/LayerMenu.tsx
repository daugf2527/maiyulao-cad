import { ChevronDownIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import type { CurrentLayer } from './useCurrentLayer'

/** Chooses the layer that new objects go on. */
export function LayerMenu({ layer, paint, onChange }: { layer: CurrentLayer; paint: (layer: string) => string; onChange: (name: string) => void }) {
  const { t } = useI18n()
  return (
    <ChoiceMenu
      label={t.layers.current(layer.name)}
      button={
        <>
          <span className="size-2 shrink-0 rounded-[3px]" style={{ background: paint(layer.name) }} />
          <span className="max-w-32 truncate text-ink">{layer.name}</span>
          <ChevronDownIcon className="size-3.5" />
        </>
      }
      buttonClass="control outlined px-2 text-xs"
      choices={layer.choices.map(({ name }) => ({ id: name, name, color: paint(name) }))}
      value={layer.name}
      onChange={onChange}
    />
  )
}
