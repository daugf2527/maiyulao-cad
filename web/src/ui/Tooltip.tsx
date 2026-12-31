import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Keys } from './Keys'
import { tipOf, type Tip } from './tip'

const WAIT_MS = 400
/** Going from one button to the next shows its label at once. */
const WARM_MS = 250
const GAP = 8
/** On something longer than this, such as a panel edge, the label stays near the pointer. */
const LONG = 320

type Shown = Tip & { box: DOMRect; beside: boolean }

function place(label: HTMLElement, { box, beside }: Shown) {
  const { offsetWidth: width, offsetHeight: height } = label
  const inside = (at: number, size: number, room: number) => Math.max(GAP, Math.min(at, room - size - GAP))
  const below = box.top < window.innerHeight / 2
  const left = beside ? box.right + GAP : box.left + box.width / 2 - width / 2
  const top = beside ? box.top + box.height / 2 - height / 2 : below ? box.bottom + GAP : box.top - height - GAP
  label.style.left = `${inside(left, width, window.innerWidth)}px`
  label.style.top = `${inside(top, height, window.innerHeight)}px`
}

/** The hover label of the whole page. An element gets one with `tip()`. */
export function Tooltip() {
  const [shown, setShown] = useState<Shown | null>(null)
  const labelRef = useRef<HTMLDivElement>(null)

  useEffect(() => {
    let over: HTMLElement | null = null
    let timer = 0
    let hiddenAt = -Infinity
    let visible = false
    let pressed = false

    const hide = () => {
      clearTimeout(timer)
      if (visible) hiddenAt = performance.now()
      visible = false
      setShown(null)
    }
    const show = (element: HTMLElement, at?: PointerEvent) => {
      const found = element.isConnected && tipOf(element)
      if (!found) return
      const box = element.getBoundingClientRect()
      visible = true
      setShown({
        ...found,
        box: at && box.height > LONG ? new DOMRect(box.x, at.clientY, box.width, 0) : box,
        beside: box.height > LONG || element.closest('[aria-orientation]')?.ariaOrientation === 'vertical',
      })
    }
    const onOver = (event: PointerEvent) => {
      const next = (event.target as Element).closest<HTMLElement>('[data-tip]')
      if (next === over) return
      over = next
      hide()
      if (!next || event.pointerType === 'touch') return
      timer = window.setTimeout(() => show(next, event), performance.now() - hiddenAt < WARM_MS ? 0 : WAIT_MS)
    }
    const onFocus = ({ target }: FocusEvent) => {
      // A click also moves the focus, but then the person already knows the button.
      if (!pressed && target instanceof HTMLElement && target.dataset.tip && target.matches(':focus-visible')) show(target)
    }
    // The pointer can also leave the window, and then nothing else is under it.
    const onOut = (event: PointerEvent) => {
      if (event.relatedTarget) return
      over = null
      hide()
    }
    const press = ({ type }: Event) => {
      pressed = type === 'pointerdown'
    }
    const stop = new AbortController()
    const options = { signal: stop.signal, capture: true, passive: true }
    document.addEventListener('pointerover', onOver, options)
    document.addEventListener('pointerout', onOut, options)
    document.addEventListener('focusin', onFocus, options)
    document.addEventListener('pointerdown', press, options)
    document.addEventListener('keydown', press, options)
    for (const type of ['pointerdown', 'keydown', 'scroll', 'focusout']) document.addEventListener(type, hide, options)
    return () => {
      clearTimeout(timer)
      stop.abort()
    }
  }, [])

  useLayoutEffect(() => {
    const label = labelRef.current
    if (!label || !shown) return
    // A popover lies above everything, also above a dialog.
    if (!label.matches(':popover-open')) label.showPopover()
    place(label, shown)
  }, [shown])

  return (
    shown && (
      <div
        ref={labelRef}
        popover="manual"
        aria-hidden="true"
        className="floating tooltip pointer-events-none fixed m-0 max-w-72 items-center gap-2 rounded-md px-2 py-1 text-xs font-medium text-ink open:flex"
      >
        <span className="min-w-0 break-words">{shown.text}</span>
        {(shown.typed || shown.keys) && <span className="flex shrink-0 items-center gap-1"><Keys typed={shown.typed} keys={shown.keys} /></span>}
      </div>
    )
  )
}
