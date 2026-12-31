import { pastesFiles } from './readFile.ts'
import type { ClipboardEvent, KeyboardEvent } from 'react'

const MAX_HEIGHT = 140

/** Enter and Escape first belong to the Chinese input. Safari only tells so with the old key code. */
export const isComposing = ({ nativeEvent }: KeyboardEvent) => nativeEvent.isComposing || nativeEvent.keyCode === 229

/** A question field is as high as its text, up to a limit. */
export function fitText(field: HTMLTextAreaElement) {
  field.style.height = '0'
  field.style.height = `${Math.min(MAX_HEIGHT, window.innerHeight / 6, field.scrollHeight)}px`
}

/** Files that the person pastes go on the question. */
export function takePaste(event: ClipboardEvent, add: (files: File[]) => void) {
  const { clipboardData } = event
  if (!pastesFiles(clipboardData.files, clipboardData.getData('text/plain'))) return
  event.preventDefault()
  add([...clipboardData.files])
}

/** Gives an element the keyboard as soon as it can have it: not while its panel is still hidden. */
export function takeKeyboard(element: HTMLElement, onTaken?: () => void) {
  let frame = 0
  const take = (tries: number) => {
    // The panel may still be opening, and must not scroll to it.
    element.focus({ preventScroll: true })
    if (document.activeElement !== element && tries > 0) frame = requestAnimationFrame(() => take(tries - 1))
    else onTaken?.()
  }
  take(30)
  return () => cancelAnimationFrame(frame)
}

/** For the button that comes in the place of the one that was pressed. It must not take the keyboard from anything else. */
export const takeLostKeyboard = (element: HTMLElement | null) => {
  if (document.activeElement === document.body) element?.focus()
}

/** The same for something that is no control. It can have the keyboard only now: a click in it must leave the keys to the drawing. */
export function lendKeyboard(element: HTMLElement) {
  if (document.activeElement !== document.body) return
  const giveBack = () => element.blur()
  element.tabIndex = -1
  element.focus()
  element.addEventListener('pointerdown', giveBack)
  element.addEventListener('blur', () => {
    element.removeEventListener('pointerdown', giveBack)
    element.removeAttribute('tabindex')
  }, { once: true })
}
