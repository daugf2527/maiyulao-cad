import type { ReactNode } from 'react'
import { ChevronDownIcon, FolderOpenIcon, KeyboardIcon, PanelLeftCloseIcon, PanelLeftOpenIcon, PanelRightIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { KEYS } from '../../lib/keys'
import type { Theme } from '../../lib/types'
import { Logo, Wordmark } from '../../ui/Brand'
import { IconButton, ThemeButton } from '../../ui/Buttons'
import { ChoiceMenu } from '../../ui/ChoiceMenu'
import { LanguageMenu } from '../../ui/LanguageMenu'
import { tip } from '../../ui/tip'

type Props = {
  fileName: string
  unsaved: boolean
  sheet: string | undefined
  sheets: string[]
  theme: Theme
  layersOpen: boolean
  panelOpen: boolean
  history: ReactNode
  tabs: ReactNode
  search: ReactNode
  exportMenu: ReactNode
  onOpen: () => void
  onSheet: (name: string) => void
  onTheme: () => void
  onHelp: () => void
  onLayers: () => void
  onPanel: () => void
}

export function Header(props: Props) {
  const { t } = useI18n()
  const { fileName, unsaved, sheet, sheets, theme, layersOpen, panelOpen, history, tabs, search, exportMenu } = props
  const sheetName = (name: string) => (name === 'Model' ? t.header.model : name)
  return (
    <header className="relative z-20 flex h-12 shrink-0 items-center gap-1.5 border-b border-line bg-bar px-2.5">
      {/* On a wide screen the open sidebar already shows the brand. */}
      <div
        className={`grid shrink-0 transition-[grid-template-columns,margin,opacity,visibility] duration-300 ease-fluid ${
          layersOpen ? 'grid-cols-[1fr] lg:invisible lg:-mr-1.5 lg:grid-cols-[0fr] lg:opacity-0' : 'grid-cols-[1fr]'
        }`}
      >
        <span className="flex min-w-0 items-center gap-1.5 overflow-hidden">
          <IconButton
            label={layersOpen ? t.header.collapseSidebar : t.header.expandSidebar}
            aria-expanded={layersOpen}
            className="group size-9"
            onClick={props.onLayers}
          >
            {layersOpen ? (
              <PanelLeftCloseIcon className="size-4" />
            ) : (
              <>
                <span className="group-hover:hidden group-focus-visible:hidden"><Logo size={28} /></span>
                <PanelLeftOpenIcon className="hidden size-4 group-hover:block group-focus-visible:block" />
              </>
            )}
          </IconButton>
          <span className="mr-1 max-md:hidden"><Wordmark /></span>
        </span>
      </div>
      <button type="button" className="control min-w-0 shrink px-2" {...tip(t.header.openAnother(fileName))} onClick={props.onOpen}>
        <FolderOpenIcon className="size-3.5 shrink-0" aria-hidden="true" />
        <span className="max-w-44 truncate text-ink">{fileName}</span>
        {unsaved && <span role="img" aria-label={t.header.unsaved} {...tip(t.header.unsaved)} className="size-1.5 shrink-0 rounded-full bg-accent" />}
      </button>
      {sheets.length > 1 && (
        <ChoiceMenu
          label={t.header.sheet}
          align="left"
          buttonClass="control max-w-36 px-2 max-sm:max-w-20"
          button={
            <>
              <span className="truncate text-ink">{sheetName(sheet ?? '')}</span>
              <ChevronDownIcon className="size-3.5 shrink-0" aria-hidden="true" />
            </>
          }
          choices={sheets.map((id) => ({ id, name: sheetName(id) }))}
          value={sheet}
          onChange={props.onSheet}
        />
      )}
      <div className="border-l border-line pl-1.5 max-md:hidden">{history}</div>
      <div className="mx-auto max-lg:hidden">{tabs}</div>
      <div className="ml-auto flex items-center gap-1.5 max-md:shrink-0 md:min-w-0 lg:ml-0">
        <div className="min-w-0 max-md:hidden">{search}</div>
        <IconButton label={t.header.help} keys={KEYS.help} aria-haspopup="dialog" className="max-md:hidden" onClick={props.onHelp}>
          <KeyboardIcon className="size-3.5" />
        </IconButton>
        <LanguageMenu />
        <ThemeButton theme={theme} onClick={props.onTheme} />
        <IconButton label={panelOpen ? t.header.hideDetails : t.header.showDetails} aria-expanded={panelOpen} onClick={props.onPanel}>
          <PanelRightIcon className="size-3.5" />
        </IconButton>
        {exportMenu}
      </div>
    </header>
  )
}
