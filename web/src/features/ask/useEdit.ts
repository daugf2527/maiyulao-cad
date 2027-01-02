import { useState } from 'react'
import type { Mention } from './mentions.ts'
import { hasEvictedFiles, type Message } from './messages.ts'
import { useFiles } from './useFiles.ts'

type Open = { id: number; text: string; mentions: Mention[]; /** Older files on this question were cleared from memory and must be attached again if needed. */ filesCleared?: true; /** It was sent and did not begin. It must not take the keyboard from what the person does now. */ isBack: boolean; problem?: unknown; resetsAt?: number }

/** The question that the person changes in the chat, one at a time. It lives beside the chat, so closing the panel loses nothing. */
export function useEdit({ pdf = true } = {}) {
  const [open, setOpen] = useState<Open | null>(null)
  const files = useFiles({ pdf })
  const change = (more: Partial<Open>) => setOpen((now) => now && { ...now, ...more })
  return {
    open,
    files,
    start: ({ id, text, mentions, files: added, problem, resetsAt, replaced }: Message, isBack = false) => {
      const kept = added.filter(({ data }) => data.length > 0)
      // One that comes back was sent without them, so only the question that it replaced still knows.
      const filesCleared = kept.length < added.length || (replaced?.[0] !== undefined && hasEvictedFiles(replaced[0]))
      setOpen({ id, text, mentions, isBack, ...(filesCleared && { filesCleared: true as const }), ...(isBack && { problem, resetsAt }) })
      files.set(kept)
    },
    write: (text: string) => change({ text }),
    mention: (mentions: Mention[]) => change({ mentions }),
    close: () => {
      setOpen(null)
      files.set([])
    },
  }
}
export type Edit = ReturnType<typeof useEdit>
