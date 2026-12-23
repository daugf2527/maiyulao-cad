import { XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { osFrom } from '../../lib/platform'
import { IconButton } from '../../ui/Buttons'
import { OS_NAMES, shortcutsFor, type Shortcut } from './shortcuts'

/** Every mouse and key action, named as on the person's own system. */
export function ShortcutsDialog({ onClose }: { onClose: () => void }) {
  const { t } = useI18n()
  const os = osFrom(navigator.userAgent)
  return (
    <dialog
      ref={(node) => {
        if (node && !node.open) node.showModal()
      }}
      aria-labelledby="shortcuts-title"
      className="floating pop m-auto max-h-[85dvh] w-[min(27rem,calc(100vw-2rem))] origin-center overflow-y-auto rounded-xl text-body backdrop:bg-black/40"
      onClose={onClose}
      onClick={(event) => event.target === event.currentTarget && event.currentTarget.close()}
    >
      <div className="p-4 pt-3">
        <header className="flex items-center gap-2">
          <h2 id="shortcuts-title" className="text-sm font-semibold text-ink">{t.shortcuts.title}</h2>
          <span className="rounded-md bg-accent-soft px-1.5 py-0.5 text-xs font-medium text-accent-ink">{OS_NAMES[os]}</span>
          <form method="dialog" className="ml-auto">
            <IconButton type="submit" label={t.common.close} className="-mr-1.5">
              <XIcon className="size-3.5" />
            </IconButton>
          </form>
        </header>
        {shortcutsFor(os, t.shortcuts).map(({ title, items }) => (
          <section key={title} className="mt-3">
            <h3 className="border-b border-line pb-1.5 text-xs text-muted">{title}</h3>
            <dl className="pt-1">{items.map((item) => <Row key={item.action} {...item} />)}</dl>
          </section>
        ))}
      </div>
    </dialog>
  )
}

const Row = ({ action, keys = [], then }: Shortcut) => (
  <div className="flex min-h-7 items-center justify-between gap-4">
    <dt className="text-ink">{action}</dt>
    <dd className="flex shrink-0 items-center gap-1 text-xs text-muted">
      {keys.map((key) => (
        <kbd key={key} className="grid h-5 min-w-5 place-items-center rounded-[5px] border border-line bg-track px-1.5 font-sans text-[11px] font-medium text-ink">
          {key}
        </kbd>
      ))}
      {then && <span>{then}</span>}
    </dd>
  </div>
)
