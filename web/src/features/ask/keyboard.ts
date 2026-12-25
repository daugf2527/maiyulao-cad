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
