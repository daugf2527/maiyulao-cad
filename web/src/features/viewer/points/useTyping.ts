import { useEffect, useEffectEvent, useRef, useState, type ChangeEvent, type CompositionEvent } from 'react'
import { DOUBLE_CLICK_MS } from '../canvas/useGestures.ts'
import { clean, limitOf, type Kind, type Refusal } from './typed.ts'

type Options = Kind & {
  earlier?: boolean
  /** Returns false when the text has to wait. The box then stays open and can be finished again. */
  onFinish: (text: string) => boolean
  onRefused: (why: Refusal) => void
}
type Box = HTMLInputElement | HTMLTextAreaElement

/** What both text boxes on the drawing share: what may be typed, and when it is finished. */
export function useTyping<T extends Box>({ earlier, onFinish, onRefused, ...kind }: Options) {
  const [text, setText] = useState('')
  const boxRef = useRef<T>(null)
  /** Taking the box away also takes the focus away, and that must not finish it a second time. */
  const done = useRef(false)

  const take = (at: T) => {
    const { text: taken, caret, refused } = clean(at.value, kind, at.selectionStart ?? at.value.length)
    if (refused) onRefused(refused)
    if (taken !== at.value) {
      // React would put the caret at the end.
      at.value = taken
      at.setSelectionRange(caret, caret)
    }
    setText(taken)
  }
  const finish = (last: string) => {
    if (done.current) return
    done.current = true
    done.current = onFinish(clean(last, kind).text)
  }
  /** True once something was pressed after the box opened. */
  const pressed = useRef(false)
  const opened = useRef(0)
  const onPress = useEffectEvent((event: PointerEvent) => {
    const { target } = event
    const button = target instanceof Element ? target.closest('button') : null
    const beside = target !== boxRef.current && !button && target instanceof Node && boxRef.current?.parentElement?.contains(target) === true
    // The second half of a double click on the last point belongs to that point. A finger may still move the drawing with it.
    if (beside && event.button === 0 && text === '' && performance.now() - opened.current < DOUBLE_CLICK_MS) {
      if (event.pointerType !== 'touch') event.stopPropagation()
      return
    }
    pressed.current = true
    // Buttons leave the focus in the box, so without this the next command would take the text away with it.
    if (button && !button.closest('[data-cancels]')) finish(text)
    // A click on the drawing only ends the text, and does not select anything. A finger may still move the drawing.
    if (beside && event.button === 0 && event.pointerType !== 'touch') {
      event.stopPropagation()
      finish(text)
    }
  })
  // A touch screen sends the mouse events after the finger is up, so those of the tap that opened the box would take the focus away.
  const onMouse = useEffectEvent((event: MouseEvent) => {
    if (!pressed.current) event.preventDefault()
  })
  // A letter that has no room at all never gets in, which leaves the undo of the box as it is. Taking it out again later would break that.
  const onLetter = useEffectEvent((event: InputEvent) => {
    const { current } = boxRef
    if (!current || event.target !== current || event.isComposing) return
    const adds = event.inputType === 'insertLineBreak' || event.inputType === 'insertText'
    const chosen = (current.selectionEnd ?? 0) - (current.selectionStart ?? 0)
    if (!adds || current.value.length - chosen < limitOf(kind)) return
    event.preventDefault()
    onRefused(kind.long ? 'long' : 'line')
  })
  // A file that is dragged onto the page opens another drawing, which asks first only when this text is in the old one.
  const onDrag = useEffectEvent((event: DragEvent) => {
    if (event.dataTransfer?.types.includes('Files')) finish(text)
  })
  const onLeave = useEffectEvent((event: BeforeUnloadEvent) => {
    if (earlier || text.trim() !== '') event.preventDefault()
  })
  useEffect(() => {
    opened.current = performance.now()
    const listening = new AbortController()
    const early = { capture: true, signal: listening.signal }
    window.addEventListener('pointerdown', onPress, early)
    window.addEventListener('mousedown', onMouse, early)
    window.addEventListener('beforeinput', onLetter, early)
    window.addEventListener('dragenter', onDrag, early)
    window.addEventListener('beforeunload', onLeave, early)
    return () => listening.abort()
  }, [])

  return {
    text, setText, finish, boxRef,
    box: {
      ref: boxRef,
      value: text,
      spellCheck: false,
      // Chinese input writes its own letters first, and gets confused when those change.
      onChange: (event: ChangeEvent<T>) => ((event.nativeEvent as InputEvent).isComposing ? setText(event.target.value) : take(event.target)),
      onCompositionEnd: (event: CompositionEvent<T>) => take(event.currentTarget),
      // The box stays the active one while another window is in front, so somebody can copy something there.
      onBlur: () => document.activeElement !== boxRef.current && finish(text),
      onPointerDown: (event: { stopPropagation: () => void }) => event.stopPropagation(),
      // The browser's own menu, to paste. On the drawing a right-click is Enter.
      onContextMenu: (event: { stopPropagation: () => void }) => event.stopPropagation(),
    },
  }
}
