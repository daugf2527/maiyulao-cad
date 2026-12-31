import { ChevronDownIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { ChoiceMenu } from '../../ui/ChoiceMenu'

/** Chooses a layer: the one that new objects go on, or that of the selected objects. `value` is undefined when they differ. */
export function LayerMenu({ label, value, choices, paint, onChange }: {
  label: string
  value: string | undefined
  choices: string[]
  paint: (layer: string) => string
  onChange: (name: string) => void
}) {
  const { t } = useI18n()
  return (
    <ChoiceMenu
      label={label}
      button={
        <>
          {value !== undefined && <span className="size-2 shrink-0 rounded-[3px]" style={{ background: paint(value) }} />}
          <span className="max-w-32 truncate text-ink">{value ?? t.properties.varies}</span>
          <ChevronDownIcon className="size-3.5" />
        </>
      }
      buttonClass="control outlined px-2 text-xs"
      choices={choices.map((name) => ({ id: name, name, color: paint(name) }))}
      value={value}
      onChange={onChange}
    />
  )
}
