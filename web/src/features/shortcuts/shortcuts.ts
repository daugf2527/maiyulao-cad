import type { Messages } from '../../i18n/en'
import { keysFor, type Os } from '../../lib/platform'

/** `keys` are pressed together. `then` is what to do with the mouse, or after the keys. */
export type Shortcut = { action: string; keys?: string[]; then?: string }
type Group = { title: string; items: Shortcut[] }

export const OS_NAMES: Record<Os, string> = { mac: 'Mac', windows: 'Windows', linux: 'Linux' }

export function shortcutsFor(os: Os, words: Messages['shortcuts']): Group[] {
  const keys = keysFor(os)
  return [
    {
      title: words.lookAround,
      items: [
        { action: words.zoom, then: os === 'mac' ? words.scrollMac : words.scroll },
        { action: words.move, then: words.holdWheel },
        { action: words.moveNoWheel, keys: ['H'], then: words.thenDrag },
        { action: words.fit, keys: ['F'], then: words.orWheel },
      ],
    },
    {
      title: words.tools,
      items: [
        { action: words.select, keys: ['V'] },
        { action: words.inside, keys: ['V'], then: words.dragRight },
        { action: words.touching, keys: ['V'], then: words.dragLeft },
        { action: words.measure, keys: ['M'] },
        { action: words.snap, keys: keys.snap },
        { action: words.note, keys: ['N'], then: words.thenClick },
        { action: words.finishNote, keys: keys.finish },
      ],
    },
    {
      title: words.page,
      items: [
        { action: words.search, keys: keys.search },
        { action: words.cancel, keys: keys.cancel },
        { action: words.resize, then: words.dragEdge },
        { action: words.reset, then: words.doubleClickEdge },
        { action: words.help, keys: ['?'] },
      ],
    },
  ]
}
