import { useEffect, useEffectEvent, useState } from 'react'
import { osFrom } from '../../lib/platform'
import { findCommand, suggest, type CommandId } from '../../lib/commands'
import type { Aid } from '../../lib/types'

type Options = {
  /** True while a command waits for something. What is typed is then an answer, not a new command. */
  running: boolean
  onRun: (id: CommandId) => void
  /** Returns false when the running command cannot use the text. */
  onAnswer: (text: string) => boolean
  onEnter: () => void
  onCancel: () => void
  onUnknown: (text: string, running: boolean) => void
  /** Does nothing when nothing is selected. */
  onDelete: () => void
  onSelectAll: () => void
  onAid: (aid: Aid) => void
}

const TYPED = /^[a-z0-9.,@#<+-]$/i
const AIDS: Record<string, Aid> = { F3: 'snap', F7: 'grid', F8: 'ortho', F9: 'gridSnap', F10: 'polar', F11: 'track' }
const isMac = osFrom(navigator.userAgent) === 'mac'
/** AutoCAD's keyboard. Anything typed over the drawing goes to the command line, without clicking on it first. */
export function useCommandLine(options: Options) {
  const { running, onRun, onAnswer, onEnter, onCancel, onUnknown } = options
  const [typed, setTyped] = useState('')
  const [cursor, setCursor] = useState(0)
  const [last, setLast] = useState<CommandId | null>(null)
  const offers = running ? [] : suggest(typed)

  const write = (text: string) => {
    setTyped(text)
    setCursor(0)
  }
  const run = (id: CommandId) => {
    write('')
    setLast(id)
    onRun(id)
  }
  const enter = () => {
    write('')
    if (typed === '') {
      if (running) onEnter()
      else if (last) run(last)
      return
    }
    if (running && onAnswer(typed)) return
    const id = findCommand(typed) ?? offers[cursor]?.id
    if (id) run(id)
    else onUnknown(typed, running)
  }

  const onPlainKey = (event: KeyboardEvent): (() => void) | undefined => {
    const { key } = event
    if (key === 'Escape') {
      return () => {
        write('')
        onCancel()
      }
    }
    if (key === 'Enter' || key === ' ') {
      // Someone who moves around with Tab expects these keys to press the button they are on.
      const onButton = typed === '' && event.target instanceof Element && event.target.matches('button:focus-visible')
      return onButton ? undefined : event.repeat ? () => {} : enter
    }
    if (key === 'Backspace' && typed !== '') return () => write(typed.slice(0, -1))
    if (key === 'Delete' || (key === 'Backspace' && isMac)) return options.onDelete
    if ((key === 'ArrowUp' || key === 'ArrowDown') && offers.length > 1) {
      return () => setCursor((cursor + (key === 'ArrowDown' ? 1 : -1) + offers.length) % offers.length)
    }
    if (key === '?' || key === 'F1') return () => run('help')
    const aid = AIDS[key]
    if (aid) return () => options.onAid(aid)
    return TYPED.test(key) ? () => write(typed + key.toUpperCase()) : undefined
  }
  const onCommandKey = (event: KeyboardEvent): (() => void) | undefined => {
    const key = event.key.toLowerCase()
    if (key === 'z') return () => onRun(event.shiftKey ? 'redo' : 'undo')
    if (key === 'y') return () => onRun('redo')
    if (key === 's') return () => onRun('save')
    if (key === 'o') return () => onRun('open')
    if (key === 'a') return options.onSelectAll
    return undefined
  }

  const onKey = useEffectEvent((event: KeyboardEvent) => {
    if (event.defaultPrevented || event.altKey || event.isComposing) return
    // An open dialog, menu or text box keeps the keyboard to itself.
    if (document.querySelector('dialog[open], [role=menu]')) return
    if (event.target instanceof Element && event.target.closest('input, textarea')) return
    const action = event.metaKey || event.ctrlKey ? onCommandKey(event) : onPlainKey(event)
    if (!action) return
    event.preventDefault()
    action()
  })
  useEffect(() => {
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  return { typed, offers, cursor, run, answer: (text: string) => void onAnswer(text), clear: () => write('') }
}
