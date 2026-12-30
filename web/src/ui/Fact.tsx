import type { ReactNode } from 'react'

/** One line with a name on the left and its value on the right. */
export function Fact({ name, value, mono = false }: { name: string; value: ReactNode; mono?: boolean }) {
  return (
    <div className="flex justify-between gap-3 text-xs">
      <span className="shrink-0 text-muted">{name}</span>
      <span className={`min-w-0 text-right break-words text-ink ${mono ? 'font-mono tabular-nums' : ''}`}>{value}</span>
    </div>
  )
}
