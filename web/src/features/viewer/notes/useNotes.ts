import { useState } from 'react'
import type { Point } from '../../../../shared/types'
import type { Note } from '../../../lib/types'

const isWritten = (note: Note) => note.message.trim() !== ''

/** Notes pinned to the drawing. An empty note disappears when it is closed. */
export function useNotes() {
  const [notes, setNotes] = useState<Note[]>([])
  const [openId, setOpenId] = useState<string | null>(null)
  const close = () => {
    setNotes((all) => all.filter(isWritten))
    setOpenId(null)
  }
  return {
    notes,
    written: notes.filter(isWritten),
    open: notes.find((note) => note.id === openId),
    show: setOpenId,
    close,
    add: (at: Point) => {
      const id = crypto.randomUUID()
      setNotes((all) => [...all.filter(isWritten), { ...at, id, message: '' }])
      setOpenId(id)
    },
    write: (id: string, message: string) => setNotes((all) => all.map((n) => (n.id === id ? { ...n, message } : n))),
    remove: (id: string) => {
      setNotes((all) => all.filter((n) => n.id !== id))
      setOpenId(null)
    },
  }
}
export type Notes = ReturnType<typeof useNotes>
