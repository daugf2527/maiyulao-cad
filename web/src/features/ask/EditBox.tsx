import { useEffect, useLayoutEffect, useRef, type KeyboardEvent } from 'react'
import { TriangleAlertIcon } from 'lucide-react'
import { MAX_QUESTION } from '../../../shared/chat'
import { useI18n } from '../../i18n/useI18n'
import { fluidHeight } from '../../ui/fluidHeight'
import { tip } from '../../ui/tip'
import { DropHint } from './DropHint'
import { FileTray } from './FileRow'
import { fitText, isComposing, takeKeyboard, takeLostKeyboard, takePaste } from './keyboard'
import { MentionRow } from './MentionRow'
import { withMentions } from './mentions'
import { ProblemText } from './ProblemText'
import { useDrop } from './useDrop'
import type { Edit } from './useEdit'

type Props = {
  edit: Edit & { open: NonNullable<Edit['open']> }
  canSend: boolean
  /** The name of the button that sends it, when more happens than that. */
  sendLabel?: string
  onSend: () => void
}

/** A question of the chat, in its place, open to change it. */
export function EditBox({ edit: { open: { text, mentions, filesCleared, isBack, problem, resetsAt }, files, write, mention, close }, canSend, sendLabel, onSend }: Props) {
  const { t } = useI18n()
  const field = useRef<HTMLTextAreaElement>(null)
  useLayoutEffect(() => {
    if (field.current) fitText(field.current)
  }, [text])
  useEffect(() => {
    const box = field.current
    if (isBack) {
      // The chat may be at its end, far from here.
      box?.parentElement?.scrollIntoView({ block: 'center' })
      takeLostKeyboard(box)
      return
    }
    return box ? takeKeyboard(box, () => box.setSelectionRange(box.value.length, box.value.length)) : undefined
  }, [isBack])
  const { isOver, drop } = useDrop((dropped) => {
    files.add(dropped)
    field.current?.focus()
  })

  const isComplete = canSend && !files.isReading && text.trim() !== '' && withMentions(text, mentions, t.ask).length <= MAX_QUESTION
  const onKeyDown = (event: KeyboardEvent) => {
    if (isComposing(event)) return
    if (event.key === 'Escape') {
      event.stopPropagation()
      close()
    }
    if (event.key !== 'Enter' || event.shiftKey || event.target !== field.current) return
    event.preventDefault()
    if (isComplete) onSend()
  }
  return (
    <div data-keeps-keys {...drop} onKeyDown={onKeyDown} className="relative w-full rounded-xl bg-raised shadow-[inset_0_0_0_1px_var(--line)] has-[textarea:focus-visible]:outline-2 has-[textarea:focus-visible]:-outline-offset-1 has-[textarea:focus-visible]:outline-accent">
      {isOver && <DropHint />}
      <div ref={fluidHeight}>
        <FileTray className="px-1.5 pt-1.5" files={files} onRemoved={() => field.current?.focus()} />
        <MentionRow mentions={mentions} onChange={(next) => {
          mention(next)
          field.current?.focus()
        }} />
      </div>
      <textarea
        ref={field}
        rows={1}
        value={text}
        maxLength={MAX_QUESTION}
        aria-label={t.ask.editQuestion}
        className="block w-full resize-none bg-transparent px-3 pt-2.5 pb-1 text-ink outline-none pointer-coarse:text-base"
        onChange={({ target }) => write(target.value)}
        onPaste={(event) => takePaste(event, files.add)}
      />
      {filesCleared && (
        <p role="status" className="flex items-start gap-1.5 px-3 pb-1 text-xs text-accent-ink">
          <TriangleAlertIcon className="mt-0.5 size-3 shrink-0" aria-hidden="true" />
          <span>{t.ask.filesCleared}</span>
        </p>
      )}
      {problem !== undefined && <p role="alert" className="px-3 pb-1 text-xs text-bad"><ProblemText problem={problem} resetsAt={resetsAt} /></p>}
      <div className="prompt-tools flex justify-end gap-1 p-1">
        <button type="button" className="control px-2.5 text-xs" onClick={close}>{t.common.cancel}</button>
        <button type="button" className="primary text-xs" disabled={!isComplete} aria-label={sendLabel} {...(sendLabel && tip(sendLabel))} onClick={onSend}>{t.ask.send}</button>
      </div>
    </div>
  )
}
