import { DownloadIcon } from 'lucide-react'
import type { ExportKind } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { Menu } from '../../ui/Menu'

type Item = { kind: ExportKind; name: string; detail: string; disabled?: boolean }

export function ExportMenu({ edited, isNew = false, notes, saving, onExport }: {
  edited: boolean
  /** There is no original that stays as it was. */
  isNew?: boolean
  notes: number
  saving: boolean
  onExport: (kind: ExportKind) => void
}) {
  const { t } = useI18n()
  const words = t.export
  const files: Item[] = [
    { kind: 'pdf', name: words.pdf, detail: words.pdfDetail },
    { kind: 'pdf-all', name: words.pdfAll, detail: words.pdfAllDetail },
    { kind: 'svg', name: words.svg, detail: words.svgDetail },
    { kind: 'png', name: words.png, detail: words.pngDetail },
  ]
  const lists: Item[] = [
    { kind: 'csv-blocks', name: words.csvBlocks, detail: words.csvDetail },
    { kind: 'csv-layers', name: words.csvLayers, detail: words.csvDetail },
  ]
  const why = notes > 0 ? words.withNotes(notes) : words.needsNote
  const copies: Item[] = [
    { kind: 'drawing', name: words.edited, detail: !edited ? words.notEdited : isNew ? words.newDetail : words.editedDetail, disabled: !edited },
    { kind: 'dxf', name: words.asDxf, detail: words.asDxfDetail },
    { kind: 'notes-dwg', name: words.dwg, detail: why, disabled: notes === 0 },
    { kind: 'notes-dxf', name: words.dxf, detail: why, disabled: notes === 0 },
  ]
  const group = (title: string, items: Item[]) => (
    <div role="group" aria-label={title} className="border-line py-1 not-last:border-b">
      <p className="px-2.5 pt-1.5 pb-1 text-xs text-muted">{title}</p>
      {items.map((item) => (
        <button
          key={item.kind}
          type="button"
          role="menuitem"
          disabled={item.disabled}
          className="row px-2 py-1 disabled:pointer-events-none disabled:opacity-50"
          onClick={() => onExport(item.kind)}
        >
          <span>
            <span className="block font-medium text-ink">{item.name}</span>
            <span className="block text-xs text-muted">{item.detail}</span>
          </span>
        </button>
      ))}
    </div>
  )
  return (
    <Menu
      label={saving ? words.saving : words.button}
      buttonClass="primary max-sm:px-2"
      disabled={saving}
      button={
        <>
          <DownloadIcon className="size-3.5" aria-hidden="true" />
          <span className="max-sm:hidden">{saving ? t.common.saving : words.button}</span>
        </>
      }
    >
      {group(words.copies, copies)}
      {group(words.drawing, files)}
      {group(words.lists, lists)}
    </Menu>
  )
}
