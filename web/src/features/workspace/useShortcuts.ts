import { useEffect, useEffectEvent } from 'react'
import type { Tool } from '../../lib/types'

const TOOL_KEYS: Record<string, Tool> = { v: 'select', h: 'pan', m: 'measure', n: 'note' }

type Actions = { onTool: (tool: Tool) => void; onFit: () => void; onSnap: () => void; onHelp: () => void; onEscape: () => void }

export function useShortcuts({ onTool, onFit, onSnap, onHelp, onEscape }: Actions) {
  const onKey = useEffectEvent((event: KeyboardEvent) => {
    const typing = event.target instanceof HTMLElement && event.target.closest('input, textarea')
    // An open dialog keeps the keys to itself, so Escape only closes the dialog.
    if (document.querySelector('dialog[open]')) return
    if (typing || event.metaKey || event.ctrlKey || event.altKey) return
    const key = event.key.toLowerCase()
    if (TOOL_KEYS[key]) onTool(TOOL_KEYS[key])
    if (key === 'f') onFit()
    if (key === '?') onHelp()
    if (key === 'escape') onEscape()
    if (key === 'f3') {
      event.preventDefault()
      onSnap()
    }
  })
  useEffect(() => {
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])
}
