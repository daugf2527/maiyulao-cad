import type { Point } from '../../../../shared/types'
import { useI18n } from '../../../i18n/useI18n'
import type { Note } from '../../../lib/types'

const SIZE = 22

export function NotePins({ notes, place, onOpen }: { notes: Note[]; place: (p: Point) => Point; onOpen: (id: string) => void }) {
  const { t } = useI18n()
  return notes.map((note, i) => {
    const { x, y } = place(note)
    return (
      <button
        key={note.id}
        type="button"
        aria-label={t.notes.pin(i + 1, note.message)}
        className="primary absolute p-0 text-[11px]"
        style={{ left: x - SIZE / 2, top: y - SIZE / 2, width: SIZE, height: SIZE, borderRadius: SIZE }}
        onPointerDown={(event) => event.stopPropagation()}
        onClick={() => onOpen(note.id)}
      >
        {i + 1}
      </button>
    )
  })
}
