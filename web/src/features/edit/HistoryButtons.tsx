import { Redo2Icon, Undo2Icon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import { KEYS } from '../../lib/keys'
import { IconButton } from '../../ui/Buttons'

export type HistoryProps = { canUndo: boolean; canRedo: boolean; onUndo: () => void; onRedo: () => void }

export function HistoryButtons({ canUndo, canRedo, onUndo, onRedo }: HistoryProps) {
  const { t } = useI18n()
  return (
    // The keyboard belongs to the drawing, so a click here must not take it.
    <div className="flex gap-0.5" onMouseDown={(event) => event.preventDefault()}>
      <IconButton label={t.commands.undo} keys={KEYS.undo} disabled={!canUndo} onClick={onUndo}>
        <Undo2Icon className="size-3.5" />
      </IconButton>
      <IconButton label={t.commands.redo} keys={KEYS.redo} disabled={!canRedo} onClick={onRedo}>
        <Redo2Icon className="size-3.5" />
      </IconButton>
    </div>
  )
}
