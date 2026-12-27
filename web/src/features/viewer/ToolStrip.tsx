import { useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { ChevronsRightIcon, MousePointer2Icon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { shortName, type CommandId } from '../../lib/commands'
import { KEYS } from '../../lib/keys'
import type { Tool } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'
import { Keys } from '../../ui/Keys'
import { Menu } from '../../ui/Menu'
import { ScrollArea } from '../../ui/ScrollArea'
import { TOOL_GROUPS } from './tools'

type Props = {
  tool: Tool
  /** False on a layout sheet and on the older version of a comparison. */
  editable: boolean
  canOrder: boolean
  onSelect: () => void
  onRun: (id: CommandId) => void
  /** What stands at the right end. */
  children?: ReactNode
}

/**
 * How many children fit in one row. The row wraps, and what does not fit lands on a second line that is cut off,
 * so the browser does the measuring and it also works with larger buttons on a touch screen.
 */
function useFitting(total: number) {
  const rowRef = useRef<HTMLDivElement>(null)
  const [fitting, setFitting] = useState(total)
  useLayoutEffect(() => {
    const row = rowRef.current!
    const measure = () => {
      const items = [...row.children] as HTMLElement[]
      const cut = items.findIndex((item) => item.offsetTop > items[0]!.offsetTop)
      setFitting(cut < 0 ? items.length : cut)
    }
    const observer = new ResizeObserver(measure)
    observer.observe(row)
    measure()
    return () => observer.disconnect()
  }, [total])
  return { rowRef, fitting }
}

/** All tools in one row under the header, as in AutoCAD's ribbon. Those without room are in a menu at the end. */
export function ToolStrip({ tool, editable, canOrder, onSelect, onRun, children }: Props) {
  const { t } = useI18n()
  const groups = TOOL_GROUPS.filter(({ edits }) => editable || !edits)
  const tools = groups.flatMap(({ id: group, tools: list }) =>
    list.filter(({ id }) => canOrder || id !== 'drawOrder').map((button, i) => ({ ...button, starts: i === 0 && group !== 'view' })),
  )
  // Select stands in front of the tools and always fits.
  const { rowRef, fitting } = useFitting(tools.length + 1)
  const more = tools.slice(Math.max(0, fitting - 1))

  return (
    <div
      role="toolbar"
      aria-label={t.tools.label}
      className="relative z-10 flex h-[calc(var(--control)+14px)] shrink-0 items-center gap-1 border-b border-line bg-bar px-1.5"
      // The keyboard belongs to the drawing, so a click here must not take it.
      onMouseDown={(event) => event.preventDefault()}
    >
      <div ref={rowRef} className="flex h-[calc(var(--control)+8px)] min-w-0 flex-wrap content-start gap-x-0.5 gap-y-2 overflow-hidden p-1">
        <IconButton label={t.tools.select} keys={KEYS.cancel} aria-pressed={tool === 'select'} onClick={onSelect}>
          <MousePointer2Icon className="size-3.5" />
        </IconButton>
        {tools.map(({ id, Icon, starts }, i) => (
          // The line belongs to the tool behind it, so it never stands alone at the end.
          <span key={id} className={`flex items-center ${i + 1 < fitting ? '' : 'invisible'}`}>
            {starts && <span className="mx-1.5 h-4 w-px bg-line" />}
            <IconButton label={t.commands[id]} typed={shortName(id)} aria-pressed={tool === id} onClick={() => onRun(id)}>
              <Icon className="size-3.5" />
            </IconButton>
          </span>
        ))}
      </div>
      {more.length > 0 && (
        <Menu
          label={t.tools.more}
          button={<ChevronsRightIcon className="size-3.5" />}
          buttonClass={`control ${more.some(({ id }) => id === tool) ? 'bg-accent-soft text-accent-ink!' : ''}`}
          menuClass="w-48 py-1"
        >
          <ScrollArea className="max-h-80">
            {more.map(({ id, Icon, starts }, i) => (
              <div key={id} role="none" className={starts && i > 0 ? 'mt-1 border-t border-line pt-1' : undefined}>
                <button type="button" role="menuitem" className="row px-2 text-ink focus-visible:-outline-offset-2" onClick={() => onRun(id)}>
                  <Icon className={`size-3.5 ${tool === id ? 'text-accent-ink' : 'text-muted'}`} aria-hidden="true" />
                  <span className="flex-1 font-medium">{t.commands[id]}</span>
                  <Keys typed={shortName(id)} />
                </button>
              </div>
            ))}
          </ScrollArea>
        </Menu>
      )}
      <div className="ml-auto shrink-0 pr-1">{children}</div>
    </div>
  )
}
