import { useLayoutEffect, useRef } from 'react'

type SegmentItem<T extends string> = { id: T; label: string; badge?: number }

/** A row of tabs. The highlight slides from the old tab to the new one. */
export function Segments<T extends string>({ label, items, value, onChange, className = '' }: {
  label: string
  items: SegmentItem<T>[]
  value: T
  onChange: (id: T) => void
  className?: string
}) {
  const listRef = useRef<HTMLDivElement>(null)
  const pillRef = useRef<HTMLSpanElement>(null)
  const index = items.findIndex((item) => item.id === value)
  const lastIndex = useRef(index)

  useLayoutEffect(() => {
    const from = listRef.current?.children[lastIndex.current]
    const to = listRef.current?.children[index]
    lastIndex.current = index
    if (!(from instanceof HTMLElement) || !(to instanceof HTMLElement) || from === to) return
    if (window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
    pillRef.current?.animate(
      [
        { left: `${from.offsetLeft - to.offsetLeft}px`, width: `${from.offsetWidth}px` },
        { left: '0px', width: `${to.offsetWidth}px` },
      ],
      { duration: 320, easing: getComputedStyle(to).getPropertyValue('--ease-fluid') || 'ease-out' },
    )
  }, [index])

  return (
    <div ref={listRef} role="tablist" aria-label={label} className={`segments ${className}`}>
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          role="tab"
          aria-selected={item.id === value}
          className="segment"
          onClick={() => onChange(item.id)}
        >
          {item.id === value && <span ref={pillRef} className="segment-pill" />}
          <span className="relative">{item.label}</span>
          {item.badge ? <span className="relative text-[11px] text-accent-ink tabular-nums">{item.badge}</span> : null}
        </button>
      ))}
    </div>
  )
}
