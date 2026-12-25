import type { BlockText } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { ScrollArea } from '../../ui/ScrollArea'
import { TextField } from './TextField'

/** The texts that belong to one block, such as the date in a title block. */
export function BlockTexts({ fields, onChange }: { fields: BlockText[]; onChange: (tag: string, value: string) => void }) {
  const { t } = useI18n()
  return (
    <ScrollArea className="mb-1 max-h-56">
      {fields.map(({ tag, value }) => (
        <div key={tag} className="px-0.5 pt-0.5">
          <p className="mb-0.5 truncate text-xs text-muted" aria-hidden="true">{tag}</p>
          <TextField label={t.properties.blockText(tag)} value={value} long={false} styled={false} canBeEmpty onChange={(next) => onChange(tag, next)} />
        </div>
      ))}
    </ScrollArea>
  )
}
