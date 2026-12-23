import { DownloadIcon } from 'lucide-react'
import type { ExportKind } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { Menu } from '../../ui/Menu'

type Item = { kind: ExportKind; name: string; detail: string }
export function ExportMenu({ notes, saving, onExport }: {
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
    { kind: 'notes-dwg', name: words.dwg, detail: why },
    { kind: 'notes-dxf', name: words.dxf, detail: why },
  ]
  const group = (close: () => void, title: string, items: Item[], disabled = false) => (
    <div role="group" aria-label={title} className="border-line py-1 not-last:border-b">
      <p className="px-2.5 pt-1.5 pb-1 text-xs text-muted">{title}</p>
      {items.map((item) => (
        <button
          key={item.kind}
          type="button"
          role="menuitem"
          disabled={disabled}
          className="row px-2 py-1 disabled:opacity-50"
          onClick={() => {
            close()
            onExport(item.kind)
          }}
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
      {(close) => (
        <>
          {group(close, words.drawing, files)}
          {group(close, words.lists, lists)}
          {group(close, words.copies, copies, notes === 0)}
        </>
      )}
    </Menu>
  )
}
