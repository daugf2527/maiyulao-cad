export type Os = 'mac' | 'windows' | 'linux'

export function osFrom(userAgent: string): Os {
  if (/Macintosh|Mac OS X/.test(userAgent)) return 'mac'
  return userAgent.includes('Windows') ? 'windows' : 'linux'
}

const command = (os: Os, key: string) => [os === 'mac' ? '⌘' : 'Ctrl', key]
const functionKey = (os: Os, key: string) => (os === 'mac' ? ['fn', key] : [key])

/** Keys with another name, or another combination, on each system. */
export const keysFor = (os: Os) => ({
  search: command(os, 'K'),
  undo: command(os, 'Z'),
  redo: os === 'mac' ? ['⇧', '⌘', 'Z'] : ['Ctrl', 'Y'],
  save: command(os, 'S'),
  open: command(os, 'O'),
  all: command(os, 'A'),
  // A Mac keeps the F keys for itself unless fn is held.
  snap: functionKey(os, 'F3'),
  ortho: functionKey(os, 'F8'),
  help: functionKey(os, 'F1'),
  erase: [os === 'mac' ? 'delete' : 'Delete'],
  cancel: [os === 'mac' ? 'esc' : 'Esc'],
  finish: [os === 'mac' ? 'return' : 'Enter'],
})
