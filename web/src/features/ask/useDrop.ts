import { useState, type DragEvent } from 'react'

/** A drawing that is dropped on the chat opens, as anywhere else on the page. */
const OPENS = /\.(?:dwg|dxf)$/i

/** For an element that takes files. One inside it can take its own. */
export function useDrop(onFiles: (files: File[]) => void) {
  const [isOver, setIsOver] = useState(false)
  const drop = {
    'data-takes-files': '',
    onDragOver: ({ dataTransfer, target, currentTarget }: DragEvent) =>
      dataTransfer.types.includes('Files') && setIsOver((target as Element).closest('[data-takes-files]') === currentTarget),
    onDragLeave: ({ currentTarget, relatedTarget }: DragEvent) => !currentTarget.contains(relatedTarget as Node | null) && setIsOver(false),
    onDrop: (event: DragEvent) => {
      setIsOver(false)
      const dropped = [...event.dataTransfer.files]
      if (OPENS.test(dropped[0]?.name ?? '')) return
      event.preventDefault()
      event.stopPropagation()
      onFiles(dropped)
    },
  }
  return { isOver, drop }
}
