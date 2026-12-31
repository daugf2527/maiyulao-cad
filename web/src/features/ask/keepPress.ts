const REST = ['mousedown', 'pointerup', 'mouseup', 'click'] as const
/** A click comes right after the button goes up. On a touch screen it takes a little longer. */
const CLICK_MS = 100

/** Keeps a whole press away from the page: the press itself, letting go, and the click after it. Call it in the capture phase. */
export function keepPress(press: Event) {
  press.stopPropagation()
  const keep = (event: Event) => {
    event.stopPropagation()
    if (event.type === 'pointerup') setTimeout(end, CLICK_MS)
  }
  const end = () => {
    for (const type of REST) window.removeEventListener(type, keep, true)
    window.removeEventListener('pointerdown', end, true)
    window.removeEventListener('pointercancel', end, true)
  }
  for (const type of REST) window.addEventListener(type, keep, true)
  // The next press belongs to the page again.
  window.addEventListener('pointerdown', end, true)
  window.addEventListener('pointercancel', end, true)
}
