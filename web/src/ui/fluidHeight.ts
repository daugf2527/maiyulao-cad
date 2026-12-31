const MOVING = 'fluid-height'
const MOVE = { duration: 260, easing: 'cubic-bezier(0.32, 0.72, 0, 1)' }

/** Moves elements that are in a new place from `distance` pixels below it. */
export function slideFrom(distance: number, elements: Element[]) {
  if (Math.abs(distance) < 1 || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  for (const element of elements) element.animate([{ transform: `translateY(${distance}px)` }, { transform: 'none' }], MOVE)
}

/**
 * For the `ref` of a box: when its content changes, it goes to its new height instead of jumping. Another change on the
 * way goes on from the height that is seen then. Typing into a field is not such a change, so new words show at once.
 */
export function fluidHeight(box: HTMLElement | null) {
  if (!box) return
  let seen = box.offsetHeight
  const size = new ResizeObserver(() => (seen = box.offsetHeight))
  size.observe(box)
  // It is told before the new content is painted.
  const content = new MutationObserver(() => {
    const moving = box.getAnimations().filter(({ id }) => id === MOVING)
    const from = moving.length > 0 ? box.offsetHeight : seen
    for (const animation of moving) animation.cancel()
    const to = box.offsetHeight
    if (from === to || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
    box.animate([{ height: `${from}px`, overflow: 'clip' }, { height: `${to}px`, overflow: 'clip' }], MOVE).id = MOVING
  })
  content.observe(box, { childList: true, subtree: true, characterData: true })
  return () => {
    size.disconnect()
    content.disconnect()
  }
}
