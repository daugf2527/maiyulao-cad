export type Os = 'mac' | 'windows' | 'linux'

export function osFrom(userAgent: string): Os {
  if (/Macintosh|Mac OS X/.test(userAgent)) return 'mac'
  return userAgent.includes('Windows') ? 'windows' : 'linux'
}

/** Keys with another name, or another combination, on each system. */
export const keysFor = (os: Os) => ({
  search: os === 'mac' ? ['⌘', 'K'] : ['Ctrl', 'K'],
  // A Mac keeps F3 for Mission Control unless fn is held.
  snap: os === 'mac' ? ['fn', 'F3'] : ['F3'],
  cancel: [os === 'mac' ? 'esc' : 'Esc'],
  finish: [os === 'mac' ? 'return' : 'Enter'],
})
