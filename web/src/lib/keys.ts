import { keysFor, osFrom } from './platform'

/** The keys, named as on the person's own system. */
export const KEYS = keysFor(osFrom(navigator.userAgent))
