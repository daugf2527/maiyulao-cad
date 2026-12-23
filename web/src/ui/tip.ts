import type { KeysProps } from './Keys'

const KEY_GAP = ' '

/** Gives an element a hover label. `Tooltip` shows it, so one label serves the whole page. */
export const tip = (text: string, { typed, keys }: KeysProps = {}) => ({
  'data-tip': text,
  'data-tip-typed': typed,
  'data-tip-keys': keys?.join(KEY_GAP),
})

export type Tip = KeysProps & { text: string }

/** Null when there is nothing to add: the menu of this button is open, or the whole name can be read already. */
export function tipOf(element: HTMLElement): Tip | null {
  const { tip: text, tipTyped: typed, tipKeys } = element.dataset
  if (!text || (element.ariaHasPopup && element.ariaExpanded === 'true')) return null
  if (element.textContent === text && element.scrollWidth <= element.clientWidth) return null
  return { text, typed, keys: tipKeys?.split(KEY_GAP) }
}
