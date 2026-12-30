import { useEffect, useEffectEvent, type RefObject } from 'react'
import { keepPress } from './keepPress'

/** A click or the keyboard somewhere else puts the open question on the drawing away, as long as nothing is written. */
export function useLeaveDock(dock: RefObject<HTMLElement | null>, isOpen: boolean, isEmpty: boolean, onLeave: () => void) {
  const leave = useEffectEvent((event: Event) => {
    const { target } = event
    if (!(target instanceof Element) || !target.isConnected || dock.current?.contains(target)) return
    // The first click on the drawing only leaves the question. It must not select or draw something by accident.
    const isInUse = isEmpty || dock.current?.contains(document.activeElement)
    if (event instanceof PointerEvent && event.button === 0 && isInUse && target.closest('[data-viewer]')) keepPress(event)
    if (isEmpty) onLeave()
  })
  useEffect(() => {
    if (!isOpen) return
    const elsewhere = (event: Event) => leave(event)
    document.addEventListener('pointerdown', elsewhere, true)
    document.addEventListener('focusin', elsewhere)
    return () => {
      document.removeEventListener('pointerdown', elsewhere, true)
      document.removeEventListener('focusin', elsewhere)
    }
  }, [isOpen])
}
