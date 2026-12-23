import type { Point } from '../../../../shared/types'
import type { Note } from '../../../lib/types'

const SIZE = 22

export function NotePins({ notes, place, onOpen }: { notes: Note[]; place: (p: Point) => Point; onOpen: (id: string) => void }) {
  return notes.map((note, i) => {
    const { x, y } = place(note)
    return (
      <button
        key={note.id}
        type="button"
        aria-label={`Note ${i + 1}: ${note.message || 'empty'}`}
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
