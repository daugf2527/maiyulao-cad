import { keysFor, type Os } from '../../lib/platform'

/** `keys` are pressed together. `then` is what to do with the mouse, or after the keys. */
export type Shortcut = { action: string; keys?: string[]; then?: string }
type Group = { title: string; items: Shortcut[] }

export const OS_NAMES: Record<Os, string> = { mac: 'Mac', windows: 'Windows', linux: 'Linux' }

export function shortcutsFor(os: Os): Group[] {
  const keys = keysFor(os)
  return [
    {
      title: 'Look around',
      items: [
        { action: 'Zoom at the pointer', then: os === 'mac' ? 'Scroll, or slide two fingers' : 'Scroll' },
        { action: 'Move the drawing', then: 'Hold the wheel and drag' },
        { action: 'Move without a wheel', keys: ['H'], then: 'then drag' },
        { action: 'Fit the drawing', keys: ['F'], then: 'or double-click the wheel' },
      ],
    },
    {
      title: 'Tools',
      items: [
        { action: 'Select', keys: ['V'] },
        { action: 'Select what is fully inside', keys: ['V'], then: 'then drag right' },
        { action: 'Also select what the box touches', keys: ['V'], then: 'then drag left' },
        { action: 'Measure', keys: ['M'] },
        { action: 'Object snap on or off', keys: keys.snap },
        { action: 'Add a note', keys: ['N'], then: 'then click' },
        { action: 'Finish a note', keys: keys.finish },
      ],
    },
    {
      title: 'Page',
      items: [
        { action: 'Search', keys: keys.search },
        { action: 'Cancel', keys: keys.cancel },
        { action: 'Resize a panel', then: 'Drag its edge' },
        { action: 'Reset a panel', then: 'Double-click its edge' },
        { action: 'Show this list', keys: ['?'] },
      ],
    },
  ]
}
