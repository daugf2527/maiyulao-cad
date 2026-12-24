import { Trash2Icon } from 'lucide-react'
import { useI18n } from '../../../i18n/useI18n'
import type { Note } from '../../../lib/types'
import { IconButton } from '../../../ui/Buttons'
import { FloatingCard } from '../../../ui/FloatingCard'

export function NoteCard({ note, number, onText, onDelete, onClose }: {
  note: Note
  number: number
  onText: (text: string) => void
  onDelete: () => void
  onClose: () => void
}) {
  const { t } = useI18n()
  return (
    <FloatingCard
      title={t.notes.title(number)}
      action={<IconButton label={t.notes.delete} onClick={onDelete}><Trash2Icon className="size-3.5" /></IconButton>}
    >
      <textarea
        autoFocus
        rows={3}
        maxLength={500}
        value={note.message}
        aria-label={t.notes.text}
        placeholder={t.notes.placeholder}
        className="w-full resize-none rounded-md bg-track p-2 text-ink outline-none placeholder:text-muted focus:outline-2 focus:outline-accent"
        onChange={(e) => onText(e.target.value)}
        onKeyDown={(e) => {
          const done = e.key === 'Escape' || (e.key === 'Enter' && !e.shiftKey)
          if (done && !e.nativeEvent.isComposing) {
            e.preventDefault()
            onClose()
          }
        }}
      />
      <button type="button" className="primary mt-1.5 w-full" onClick={onClose}>{t.common.done}</button>
    </FloatingCard>
  )
}
