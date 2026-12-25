import { useLayoutEffect, useRef, useState } from 'react'
import { MAX_LONG_TEXT, MAX_TEXT } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'

type Props = {
  /** For a screen reader, when it is not simply the text. */
  label?: string
  value: string
  /** A text with several lines. */
  long: boolean
  /** The text has fonts or colours inside it, which a change takes away. */
  styled: boolean
  canBeEmpty?: boolean
  onChange: (value: string) => void
}

const MAX_HEIGHT = 160

/** The words of one text object. Enter or a click elsewhere changes the drawing, and Escape does not. */
export function TextField({ label, value, long, styled, canBeEmpty = false, onChange }: Props) {
  const { t } = useI18n()
  const [draft, setDraft] = useState<string | null>(null)
  const boxRef = useRef<HTMLTextAreaElement>(null)
  /** Escape also leaves the box, and must not save what was typed. */
  const dropped = useRef(false)
  const shown = draft ?? value

  useLayoutEffect(() => {
    const box = boxRef.current
    if (!box) return
    box.style.height = '0'
    box.style.height = `${Math.min(MAX_HEIGHT, box.scrollHeight)}px`
  }, [shown])

  const finish = () => {
    if (!dropped.current && draft !== null && (canBeEmpty || draft.trim() !== '') && draft !== value) onChange(draft)
    dropped.current = false
    setDraft(null)
  }
  return (
    <div className="mb-1.5">
      <textarea
        ref={boxRef}
        rows={1}
        value={shown}
        maxLength={long ? MAX_LONG_TEXT : MAX_TEXT}
        spellCheck={false}
        aria-label={label ?? t.properties.text}
        className="block w-full resize-none rounded-md bg-track px-2 py-1.5 text-ink outline-none focus:outline-2 focus:outline-accent"
        onFocus={(event) => event.target.select()}
        // The CLI takes no tabs, and a text of one line stays one line, also when several are pasted.
        onChange={(event) => setDraft(event.target.value.replace(long ? /[^\P{Cc}\n]/gu : /\p{Cc}/gu, ' '))}
        onBlur={finish}
        onKeyDown={(event) => {
          // Enter and Escape first belong to the Chinese input. Safari only tells so with the old key code.
          if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return
          if (event.key !== 'Escape' && (event.key !== 'Enter' || (long && event.shiftKey))) return
          event.preventDefault()
          dropped.current = event.key === 'Escape'
          event.currentTarget.blur()
        }}
      />
      {draft !== null && styled && <p className="mt-1 text-xs text-warn">{t.properties.losesStyle}</p>}
      {draft !== null && long && <p className="mt-1 text-xs text-muted">{t.properties.editText}</p>}
    </div>
  )
}
