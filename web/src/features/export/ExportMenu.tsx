import { DownloadIcon } from 'lucide-react'
import type { ExportKind } from '../../../shared/types'
import { Menu } from '../../ui/Menu'

type Item = { kind: ExportKind; name: string; detail: string }
const FILES: Item[] = [
  { kind: 'pdf', name: 'PDF', detail: 'This sheet, with sharp lines' },
  { kind: 'pdf-all', name: 'PDF of every sheet', detail: 'One file with all pages' },
  { kind: 'svg', name: 'SVG', detail: 'For editing in design apps' },
  { kind: 'png', name: 'PNG image', detail: 'Up to 4096 pixels' },
]
const LISTS: Item[] = [
  { kind: 'csv-blocks', name: 'Block counts', detail: 'CSV, opens in Excel' },
  { kind: 'csv-layers', name: 'Lengths and areas', detail: 'CSV, opens in Excel' },
]

export function ExportMenu({ notes, saving, onExport }: {
  notes: number
  saving: boolean
  onExport: (kind: ExportKind) => void
}) {
  const why = notes > 0 ? `Includes your ${notes === 1 ? 'note' : `${notes} notes`}` : 'Add a note first'
  const copies: Item[] = [
    { kind: 'notes-dwg', name: 'DWG with my notes', detail: why },
    { kind: 'notes-dxf', name: 'DXF with my notes', detail: why },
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
      label={saving ? 'Saving' : 'Export'}
      buttonClass="primary max-sm:px-2"
      disabled={saving}
      button={
        <>
          <DownloadIcon className="size-3.5" aria-hidden="true" />
          <span className="max-sm:hidden">{saving ? 'Saving…' : 'Export'}</span>
        </>
      }
    >
      {(close) => (
        <>
          {group(close, 'Drawing', FILES)}
          {group(close, 'Takeoff list', LISTS)}
          {group(close, 'Copy of the drawing', copies, notes === 0)}
        </>
      )}
    </Menu>
  )
}
