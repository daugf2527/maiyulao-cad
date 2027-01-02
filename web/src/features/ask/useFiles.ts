import { useRef, useState } from 'react'
import { MAX_FILE_BYTES, MAX_FILES } from '../../../shared/chat.ts'
import { FileError, readFile, type Attached, type FileProblem } from './readFile.ts'

export type Files = {
  all: Attached[]
  isReading: boolean
  /** The files that could not be added the last time. */
  problems: { name: string; code: FileProblem }[]
  add: (files: File[]) => void
  remove: (id: string) => void
  /** Puts these in place of all others. */
  set: (files: Attached[]) => void
}

/** The files on the question that is being written. */
export function useFiles({ pdf = true } = {}): Files {
  const [all, setAll] = useState<Attached[]>([])
  const [reading, setReading] = useState(0)
  const [problems, setProblems] = useState<Files['problems']>([])
  /** The same list, for files that are ready at the same moment. */
  const now = useRef<Attached[]>([])
  /** A new one for each question, so files that are read too late do not land on the next. */
  const list = useRef(0)
  const change = (next: Attached[]) => {
    now.current = next
    setAll(next)
  }

  const add = async (files: File[]) => {
    const mine = list.current
    setProblems([])
    setReading((n) => n + 1)
    // One after the other, so they stay in order and large pictures do not fill the memory together.
    for (const file of files) {
      try {
        if (now.current.length >= MAX_FILES) throw new FileError('tooMany')
        const read = await readFile(file, { pdf })
        if (mine !== list.current) return
        // Another drop may have filled the list while this one was read.
        if (now.current.length >= MAX_FILES) throw new FileError('tooMany')
        if (now.current.reduce((sum, { size }) => sum + size, read.size) > MAX_FILE_BYTES) throw new FileError('tooBig')
        change([...now.current, { ...read, id: crypto.randomUUID() }])
      } catch (error) {
        if (mine !== list.current) return
        const code = error instanceof FileError ? error.code : 'broken'
        setProblems((before) => [...before, { name: file.name, code }])
      }
    }
    setReading((n) => n - 1)
  }

  return {
    all,
    isReading: reading > 0,
    problems,
    add: (files) => void add(files),
    remove: (id) => {
      change(now.current.filter((file) => file.id !== id))
      setProblems([])
    },
    set: (files) => {
      list.current++
      setReading(0)
      change(files)
      setProblems([])
    },
  }
}
