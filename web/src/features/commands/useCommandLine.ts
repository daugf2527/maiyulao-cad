import { useEffect, useEffectEvent, useState } from 'react'
import { ASK_KEY, osFrom } from '../../lib/platform.ts'
import { findCommand, isOther, suggest, type CommandId } from '../../lib/commands.ts'
import type { Aid } from '../../lib/types.ts'

type Options = {
  /** True while a command waits for something. What is typed is then an answer, not a new command. */
  running: boolean
  /** True for a command that takes only the mouse, such as PAN. Another command can then be typed right away. */
  silent: boolean
  onRun: (id: CommandId) => void
  /** Returns false when the running command cannot use the text. */
  onAnswer: (text: string) => boolean
  onEnter: () => void
  /** Enter or Space when no command runs. Only Enter is a clear yes, as Space is pressed all the time to repeat a command. Returns false when nothing waits for it, and then the last command starts again. */
  onDecide: (isClear: boolean) => boolean
  onCancel: () => void
  onUnknown: (text: string, why: 'answer' | 'busy' | 'other' | 'unknown') => void
  /** Only when no command runs. Does nothing when nothing is selected. */
  onDelete: () => void
  onSelectAll: () => void
  onAid: (aid: Aid) => void
  /** Goes to the chat with the AI. */
  onAsk: () => void
}

const TYPED = /^[a-z0-9.,@#<+-]$/i
const AIDS: Record<string, Aid> = { F3: 'snap', F7: 'grid', F8: 'ortho', F9: 'gridSnap', F10: 'polar', F11: 'track' }
const isMac = osFrom(navigator.userAgent) === 'mac'
/** AutoCAD's keyboard. Anything typed over the drawing goes to the command line, without clicking on it first. */
export function useCommandLine(options: Options) {
  const { running, silent, onRun, onAnswer, onEnter, onCancel, onUnknown } = options
  const [typed, setTyped] = useState('')
  const [cursor, setCursor] = useState(0)
  const [last, setLast] = useState<CommandId | null>(null)
  const asking = running && !silent
  const offers = asking ? [] : suggest(typed)

  const write = (text: string) => {
    setTyped(text)
    // Nothing is chosen yet for the name of a command that is not here, so Enter does not start its neighbour.
    setCursor(isOther(text) ? -1 : 0)
  }
  const run = (id: CommandId) => {
    write('')
    setLast(id)
    onRun(id)
  }
  const enter = (key: 'Enter' | ' ') => {
    write('')
    if (typed === '') {
      if (running) onEnter()
      else if (!options.onDecide(key === 'Enter') && last) run(last)
      return
    }
    if (asking) {
      if (!onAnswer(typed)) onUnknown(typed, findCommand(typed) ? 'busy' : 'answer')
      return
    }
    const id = findCommand(typed) ?? offers[cursor]?.id
    if (id) run(id)
    else onUnknown(typed, isOther(typed) ? 'other' : 'unknown')
  }

  const onPlainKey = (event: KeyboardEvent): (() => void) | undefined => {
    const { key } = event
    if (key === 'Escape') {
      // A key that is held down is one press.
      return event.repeat ? () => {} : () => {
        write('')
        onCancel()
      }
    }
    if (key === 'Enter' || key === ' ') {
      // Someone who moves around with Tab expects these keys to press the button they are on.
      const onButton = typed === '' && event.target instanceof Element && event.target.matches('button:focus-visible')
      return onButton ? undefined : event.repeat ? () => {} : () => enter(key)
    }
    if (key === 'Backspace' && typed !== '') return () => write(typed.slice(0, -1))
    // Someone who corrects a number can press Backspace once too often, and must not lose the objects.
    if (key === 'Delete' || (key === 'Backspace' && isMac)) return running ? () => {} : options.onDelete
    if ((key === 'ArrowUp' || key === 'ArrowDown') && offers.length > 0) {
      const next = key === 'ArrowDown' ? cursor + 1 : cursor <= 0 ? offers.length - 1 : cursor - 1
      return () => setCursor(next % offers.length)
    }
    if (key === '?' || key === 'F1') return () => onRun('help')
    if (key === ASK_KEY) return options.onAsk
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
    if (document.querySelector('dialog[open], [data-menu]')) return
    if (event.target instanceof Element && event.target.closest('input, textarea, [data-keeps-keys]')) return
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
