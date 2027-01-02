const MOVING = 'fluid-size'
const MOVE = { duration: 260, easing: 'cubic-bezier(0.32, 0.72, 0, 1)' }

/** Moves elements that are in a new place from `distance` pixels below it. */
export function slideFrom(distance: number, elements: Element[]) {
  if (Math.abs(distance) < 1 || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
  for (const element of elements) element.animate([{ transform: `translateY(${distance}px)` }, { transform: 'none' }], MOVE)
}

/**
 * For the `ref` of a box: when its content changes, it goes to its new size instead of jumping. Another change on the
 * way goes on from the height that is seen then. Typing into a field is not such a change, so new words show at once.
 */
const fluid = (side: 'height' | 'width') => (box: HTMLElement | null) => {
  if (!box) return
  const sizeOf = () => (side === 'height' ? box.offsetHeight : box.offsetWidth)
  let seen = sizeOf()
  const size = new ResizeObserver(() => (seen = sizeOf()))
  size.observe(box)
  // It is told before the new content is painted.
  const content = new MutationObserver(() => {
    const moving = box.getAnimations().filter(({ id }) => id === MOVING)
    const from = moving.length > 0 ? sizeOf() : seen
    for (const animation of moving) animation.cancel()
    const to = sizeOf()
    if (from === to || window.matchMedia('(prefers-reduced-motion: reduce)').matches) return
    box.animate([{ [side]: `${from}px`, overflow: 'clip' }, { [side]: `${to}px`, overflow: 'clip' }], MOVE).id = MOVING
  })
  content.observe(box, { childList: true, subtree: true, characterData: true })
  return () => {
    size.disconnect()
    content.disconnect()
  }
}
export const fluidHeight = fluid('height')
export const fluidWidth = fluid('width')
