import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { useQuery } from '@tanstack/react-query'
import { BoxIcon, LayersIcon, SearchIcon, TypeIcon } from 'lucide-react'
import * as fmt from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Entity, LayerGroup } from '../../lib/types'

type Props = {
  docId: string
  layout: string
  layers: LayerGroup[]
  blocks: { block: string; count: number }[]
  onText: (hit: Entity) => void
  onBlock: (name: string) => void
  onLayer: (name: string) => void
}
type Result = { key: string; name: string; detail: string; Icon: typeof BoxIcon; run: () => void }

export function SearchBox({ docId, layout, layers, blocks, onText, onBlock, onLayer }: Props) {
  const input = useRef<HTMLInputElement>(null)
  const [value, setValue] = useState('')
  const [text, setText] = useState('')
  const [open, setOpen] = useState(false)
  const [cursor, setCursor] = useState(0)

  useEffect(() => {
    const timer = setTimeout(() => setText(value.trim()), 220)
    return () => clearTimeout(timer)
  }, [value])

  useEffect(() => {
    const onKey = (event: globalThis.KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault()
        input.current?.focus()
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  const found = useQuery({ ...queries.search(docId, layout, text), enabled: text.length > 0 })

  const has = (name: string) => name.toLowerCase().includes(text.toLowerCase())
  const results: Result[] = text
    ? [
        ...blocks.filter((b) => has(b.block)).slice(0, 5).map((b) => ({
          key: `b-${b.block}`, name: b.block, detail: fmt.plural(b.count, 'block'), Icon: BoxIcon, run: () => onBlock(b.block),
        })),
        ...layers.filter((l) => has(l.layer)).slice(0, 5).map((l) => ({
          key: `l-${l.layer}`, name: l.layer, detail: 'Show only this layer', Icon: LayersIcon, run: () => onLayer(l.layer),
        })),
        ...(found.data?.hits ?? []).map((hit, i) => ({
          key: `t-${hit.handle_hex}-${i}`, name: fmt.oneLine(hit.text ?? ''), detail: `Text on ${hit.layer}`, Icon: TypeIcon, run: () => onText(hit),
        })),
      ]
    : []

  const choose = (result?: Result) => {
    if (!result) return
    result.run()
    setOpen(false)
    input.current?.blur()
  }
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.nativeEvent.isComposing) return
    if (event.key === 'Escape') input.current?.blur()
    if (event.key === 'Enter') choose(results[cursor])
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const step = event.key === 'ArrowDown' ? 1 : -1
      setCursor((c) => Math.max(0, Math.min(results.length - 1, c + step)))
    }
  }

  return (
    <div className="relative w-full max-w-72" onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && setOpen(false)}>
      <label className="flex h-[var(--control)] items-center gap-2 rounded-md bg-track px-2.5 focus-within:outline-2 focus-within:outline-accent">
        <SearchIcon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
        <input
          ref={input}
          role="combobox"
          aria-label="Find text, blocks or layers"
          aria-expanded={open && text.length > 0}
          aria-controls="search-results"
          aria-activedescendant={open && results[cursor] ? `result-${cursor}` : undefined}
          value={value}
          placeholder="Find text, blocks or layers"
          className="w-full min-w-0 bg-transparent text-ink outline-none placeholder:text-muted"
          onFocus={() => setOpen(true)}
          onChange={(e) => {
            setValue(e.target.value)
            setCursor(0)
            setOpen(true)
          }}
          onKeyDown={onKeyDown}
        />
      </label>
      {open && text && (
        <div
          id="search-results"
          role="listbox"
          aria-label="Results"
          className="floating pop absolute top-8 right-0 z-30 max-h-96 w-80 max-w-[90vw] overflow-y-auto rounded-xl p-1"
        >
          {results.map((result, i) => (
            <button
              key={result.key}
              id={`result-${i}`}
              type="button"
              role="option"
              aria-selected={i === cursor}
              tabIndex={-1}
              className={`row px-2.5 py-1 ${i === cursor ? 'bg-accent-soft' : ''}`}
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => choose(result)}
            >
              <result.Icon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
              <span className="min-w-0">
                <span className="block truncate font-medium text-ink">{result.name}</span>
                <span className="block truncate text-xs text-muted">{result.detail}</span>
              </span>
            </button>
          ))}
          {results.length === 0 && (
            <p className="px-2.5 py-3 text-xs text-muted">
              {found.isError ? 'Search did not work. Please try again.' : found.isPending ? 'Searching…' : `Nothing found for “${text}”.`}
            </p>
          )}
        </div>
      )}
    </div>
  )
}
