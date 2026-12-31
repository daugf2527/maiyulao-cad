import type { Messages } from '../../i18n/en'
import { ASK_KEY, keysFor, type Os } from '../../lib/platform'
import { shortName, type CommandId } from '../../lib/commands'

/** `typed` is a command name, `keys` are pressed together, and `then` is what to do with the mouse or after the keys. */
export type Shortcut = { action: string; typed?: string; keys?: string[]; then?: string }
type Group = { title: string; detail?: string; items: Shortcut[] }

export const OS_NAMES: Record<Os, string> = { mac: 'Mac', windows: 'Windows', linux: 'Linux' }

export function shortcutsFor(os: Os, { shortcuts: words, commands }: Messages): Group[] {
  const keys = keysFor(os)
  const command = (id: CommandId, pressed?: string[]): Shortcut => ({ action: commands[id], typed: shortName(id), keys: pressed })
  return [
    {
      title: words.draw,
      items: [command('line'), command('polyline'), command('rectangle'), command('circle'), command('arc'), command('ellipse'), command('hatch')],
    },
    {
      title: words.annotate,
      items: [
        command('text'),
        command('mtext'),
        command('dimension'),
        command('dimLinear'),
        command('dimAligned'),
        command('dimRadius'),
        command('dimDiameter'),
        command('dimAngular'),
        command('leader'),
      ],
    },
    {
      title: words.modify,
      items: [
        command('move'),
        command('copy'),
        command('rotate'),
        command('scale'),
        command('mirror'),
        command('offset'),
        command('trim'),
        command('extend'),
        command('break'),
        command('drawOrder'),
        command('join'),
        command('fillet'),
        command('chamfer'),
        command('array'),
        command('erase', keys.erase),
        command('properties'),
        { ...command('textEdit'), then: words.orDoubleClick },
      ],
    },
    {
      title: words.aids,
      items: [
        { action: words.snap, keys: keys.snap },
        { action: words.grid, keys: keys.grid },
        { action: words.ortho, keys: keys.ortho },
        { action: words.gridSnap, keys: keys.gridSnap },
        { action: words.polar, keys: keys.polar },
        { action: words.track, keys: keys.track, then: words.restFirst },
        { ...command('lineWeights'), action: words.lineWeights },
      ],
    },
    {
      title: words.commands,
      detail: words.commandsDetail,
      items: [
        command('undo', keys.undo),
        command('redo', keys.redo),
        command('distance'),
        command('note'),
        command('save', keys.save),
        command('open', keys.open),
        command('newDrawing'),
        { action: words.repeat, keys: keys.finish },
        { action: words.cancel, keys: keys.cancel },
      ],
    },
    {
      title: words.select,
      items: [
        { action: words.add, then: words.click },
        { action: words.remove, keys: ['⇧'], then: words.click },
        { action: words.inside, then: words.dragRight },
        { action: words.touching, then: words.dragLeft },
        { action: words.all, keys: keys.all },
        { action: words.typeAll, typed: 'ALL' },
        { action: words.typePrevious, typed: 'P' },
      ],
    },
    {
      title: words.points,
      items: [
        { action: words.byDistance, typed: '500' },
        { action: words.byOffset, typed: '100,50' },
        { action: words.byAngle, typed: '100<45' },
        { action: words.byPlace, typed: '#100,50' },
      ],
    },
    {
      title: words.lookAround,
      items: [
        { action: words.zoom, then: os === 'mac' ? words.scrollMac : words.scroll },
        { action: words.move, then: words.holdWheel },
        { ...command('pan'), action: words.moveNoWheel, then: words.thenDrag },
        { action: words.fit, typed: `${shortName('zoom')} E`, then: words.orWheel },
        { action: words.window, typed: shortName('zoom'), then: words.twoCorners },
        { action: words.previous, typed: `${shortName('zoom')} P` },
      ],
    },
    {
      title: words.page,
      items: [
        { action: words.search, keys: keys.search },
        { action: words.ask, keys: [ASK_KEY] },
        { action: words.resize, then: words.dragEdge },
        { action: words.reset, then: words.doubleClickEdge },
        { action: words.help, keys: keys.help },
      ],
    },
  ]
}
