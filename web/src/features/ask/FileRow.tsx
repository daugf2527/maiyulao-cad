import { useState } from 'react'
import { FileTextIcon, TableIcon, TriangleAlertIcon, XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { fileSize } from '../../lib/format'
import { tip } from '../../ui/tip'
import type { Attached } from './readFile'
import type { Files } from './useFiles'

/** How wide the larger picture is, as in its class. */
const PREVIEW = 160
/** As many as fit beside each other in the narrow panel. */
const MAX_SHOWN = 4
const MAX_PROBLEMS = 2

/** The files on the question that is being written, and those that could not be added. */
export function FileTray({ files: { all, problems, remove }, className, onRemoved }: { files: Files; className: string; onRemoved?: () => void }) {
  const { ask } = useI18n().t
  if (all.length === 0 && problems.length === 0) return null
  const rest = problems.length - MAX_PROBLEMS
  return (
    <div className={`flex flex-col gap-1.5 ${className}`}>
      {all.length > 0 && <FileRow files={all} onRemove={(id) => {
        remove(id)
        onRemoved?.()
      }} />}
      {problems.length > 0 && (
        <div role="alert" className="flex items-start gap-1.5 px-1.5 text-xs text-accent-ink">
          <TriangleAlertIcon className="mt-0.5 size-3 shrink-0" aria-hidden="true" />
          <div className="min-w-0 break-words">
            {problems.slice(0, MAX_PROBLEMS).map(({ name, code }, i) => <p key={i}>{ask.badFile[code](name)}</p>)}
            {rest > 0 && <p>{ask.moreBadFiles(rest)}</p>}
          </div>
        </div>
      )}
    </div>
  )
}

/** The larger picture belongs to its chip, but stays inside the row, or it could leave the page. */
function placePreview({ currentTarget: chip }: { currentTarget: HTMLElement }) {
  const row = chip.parentElement!
  const left = chip.offsetLeft - row.offsetLeft
  const most = Math.max(0, row.offsetWidth - PREVIEW)
  chip.style.setProperty('--left', `${Math.min(0, most - left)}px`)
  chip.style.setProperty('--right', `${Math.min(0, most - (row.offsetWidth - left - chip.offsetWidth))}px`)
}

/** Files on a question, in one slim row. A picture is a small square that gets larger under the pointer. Without `onRemove`, the question is already sent. */
export function FileRow({ files, onRemove }: { files: Attached[]; onRemove?: (id: string) => void }) {
  const { ask } = useI18n().t
  const [showAll, setShowAll] = useState(false)
  const rest = files.length - MAX_SHOWN
  const shown = showAll || rest <= 1 ? files : files.slice(0, MAX_SHOWN)
  return (
    <ul className={`flex min-w-0 gap-1 ${showAll || rest === 1 ? 'flex-wrap' : ''} ${onRemove ? '' : 'ml-6 justify-end self-end'}`}>
      {shown.map((file) => <FileChip key={file.id} file={file} remove={ask.remove(file.name)} onRemove={onRemove && (() => onRemove(file.id))} />)}
      {rest > 1 && (
        <li className="shrink-0">
          <button type="button" aria-label={showAll ? ask.fewerFiles : ask.showFiles(rest)} {...tip(showAll ? ask.fewerFiles : ask.showFiles(rest))} className="control rounded-lg! bg-(--press) px-2 text-xs" onClick={() => setShowAll(!showAll)}>
            {showAll ? `−${rest}` : `+${rest}`}
          </button>
        </li>
      )}
    </ul>
  )
}

function FileChip({ file, remove, onRemove }: { file: Attached; remove: string; onRemove?: () => void }) {
  const { name, size, preview } = file
  const Icon = /\.(?:csv|tsv)$/i.test(name) ? TableIcon : FileTextIcon
  const about = `${name}, ${fileSize(size)}`
  return (
    <li onPointerEnter={placePreview} onFocus={placePreview} className={`file-chip pop group relative flex h-(--control) items-center rounded-lg bg-(--press) text-xs text-ink ${preview ? 'w-(--control) shrink-0' : 'max-w-42 min-w-14 gap-1.5 px-2'}`}>
      {preview ? (
        <>
          <img src={preview} alt={name} className="size-full rounded-lg object-cover outline -outline-offset-1 outline-line" />
          <span className={`file-preview floating pointer-events-none absolute z-20 w-40 rounded-lg p-1 ${onRemove ? 'bottom-[calc(100%+6px)] left-(--left) origin-bottom-left' : 'top-[calc(100%+6px)] right-(--right) origin-top-right'}`} aria-hidden="true">
            <img src={preview} alt={name} className="max-h-40 w-full rounded object-contain" />
            <span className="block truncate px-1 pt-1 text-[11px] text-muted">{about}</span>
          </span>
        </>
      ) : (
        <>
          <Icon className="size-3.5 shrink-0 text-accent-ink" aria-hidden="true" />
          <span {...tip(about)} className="min-w-0 truncate font-medium">{name}</span>
        </>
      )}
      {onRemove && (
        <button type="button" aria-label={remove} className="file-remove absolute -top-1 -right-1 grid size-4 place-items-center rounded-[5px] bg-ink text-panel" onClick={onRemove}>
          <XIcon className="size-2.5" />
        </button>
      )}
    </li>
  )
}
