import type { Ref, RefObject } from 'react'

/** For an element that its own component and the one around it both need. */
export const joinRefs = <T>(own: RefObject<T | null>, other: Ref<T> | undefined) => (element: T | null) => {
  own.current = element
  if (typeof other === 'function') return other(element)
  if (other) other.current = element
}
