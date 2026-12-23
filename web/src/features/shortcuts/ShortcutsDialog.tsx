import { XIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { osFrom } from '../../lib/platform'
import { IconButton } from '../../ui/Buttons'
import { Dialog } from '../../ui/Dialog'
import { ScrollArea } from '../../ui/ScrollArea'
import { OS_NAMES, shortcutsFor, type Shortcut } from './shortcuts'

/** Every mouse and key action, named as on the person's own system. */
export function ShortcutsDialog({ onClose }: { onClose: () => void }) {
  const { t } = useI18n()
  const os = osFrom(navigator.userAgent)
  return (
    <Dialog label={t.shortcuts.title} className="w-[min(27rem,calc(100vw-2rem))]" onClose={onClose}>
      <header className="flex shrink-0 items-center gap-2 px-4 pt-3 pb-2">
        <h2 className="text-sm font-semibold text-ink">{t.shortcuts.title}</h2>
        <span className="rounded-md bg-accent-soft px-1.5 py-0.5 text-xs font-medium text-accent-ink">{OS_NAMES[os]}</span>
        <form method="dialog" className="ml-auto">
          <IconButton type="submit" label={t.common.close} className="-mr-1.5">
            <XIcon className="size-3.5" />
          </IconButton>
        </form>
      </header>
      {/* It has the focus, so the arrow keys and Page Down work at once. */}
      <ScrollArea tabIndex={0} data-main className="min-h-0 px-4 pb-4 outline-none">
        {shortcutsFor(os, t).map(({ title, detail, items }) => (
          <section key={title} className="not-first:mt-3">
            <h3 className="border-b border-line pb-1.5 text-xs text-muted">{title}</h3>
            {detail && <p className="pt-1.5 text-xs text-muted">{detail}</p>}
            <dl className="pt-1">{items.map((item) => <Row key={item.action} {...item} />)}</dl>
          </section>
        ))}
      </ScrollArea>
    </Dialog>
  )
}

const Row = ({ action, typed, keys = [], then }: Shortcut) => (
  <div className="flex min-h-7 items-center justify-between gap-4">
    <dt className="text-ink">{action}</dt>
    <dd className="flex shrink-0 items-center gap-1 text-xs text-muted">
      {typed && <code className="mr-1 font-mono text-[11px] font-medium text-accent-ink">{typed}</code>}
      {keys.map((key) => (
        <kbd key={key} className="grid h-5 min-w-5 place-items-center rounded-[5px] border border-line bg-track px-1.5 font-sans text-[11px] font-medium text-ink">
          {key}
        </kbd>
      ))}
      {then && <span>{then}</span>}
    </dd>
  </div>
)
