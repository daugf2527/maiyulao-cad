import { ChevronDownIcon, FilePlusIcon, FolderOpenIcon } from 'lucide-react'
import { NEW_UNITS, type NewUnits } from '../../../shared/blankSheet'
import { useI18n } from '../../i18n/useI18n'
import { KEYS } from '../../lib/keys'
import { Keys } from '../../ui/Keys'
import { Menu } from '../../ui/Menu'
import { tip } from '../../ui/tip'

type Props = { fileName: string; unsaved: boolean; onOpen: () => void; onNew: (units: NewUnits) => void }

/** The name of the drawing. It opens another one, or starts a new one. */
export function FileMenu({ fileName, unsaved, onOpen, onNew }: Props) {
  const { t } = useI18n()
  return (
    <Menu
      label={t.header.file(fileName)}
      align="left"
      className="min-w-0"
      buttonClass="control max-w-full px-2"
      menuClass="w-60"
      button={
        <>
          <FolderOpenIcon className="size-3.5 shrink-0" aria-hidden="true" />
          <span className="max-w-44 min-w-0 truncate text-ink">{fileName}</span>
          {unsaved && <span role="img" aria-label={t.header.unsaved} {...tip(t.header.unsaved)} className="size-1.5 shrink-0 rounded-full bg-accent" />}
          <ChevronDownIcon className="size-3.5 shrink-0 max-sm:hidden" aria-hidden="true" />
        </>
      }
    >
      <div className="border-b border-line py-1">
        <button type="button" role="menuitem" className="row px-2 py-1" onClick={onOpen}>
          <FolderOpenIcon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
          <span className="min-w-0 flex-1 font-medium text-ink">{t.commands.open}</span>
          <Keys keys={KEYS.open} />
        </button>
      </div>
      <div role="group" aria-label={t.start.new} className="py-1">
        <p className="px-2 pt-1.5 pb-1 text-xs text-muted">{t.start.new}</p>
        {NEW_UNITS.map((units) => (
          <button key={units} type="button" role="menuitem" className="row px-2 py-1" onClick={() => onNew(units)}>
            <FilePlusIcon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
            <span className="min-w-0 flex-1 font-medium text-ink">{t.start.newIn[units]}</span>
            <span className="text-xs text-muted tabular-nums">{t.start.newSize[units]}</span>
          </button>
        ))}
      </div>
    </Menu>
  )
}
