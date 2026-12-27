import { useI18n } from '../../i18n/useI18n'
import { Dialog } from '../../ui/Dialog'

type Props = { fileName: string; /** There is no original that stays as it was. */ isNew?: boolean; saving: boolean; onSave: () => void; onDiscard: () => void; onCancel: () => void }

/** Asks before unsaved changes are lost. */
export function UnsavedDialog({ fileName, isNew = false, saving, onSave, onDiscard, onCancel }: Props) {
  const { t } = useI18n()
  return (
    <Dialog label={t.edit.unsavedTitle} className="w-[min(24rem,calc(100vw-2rem))]" onClose={onCancel}>
      <div className="p-4">
        <h2 className="text-sm font-semibold text-ink">{t.edit.unsavedTitle}</h2>
        <p className="mt-1.5">{isNew ? t.edit.unsavedNew(fileName) : t.edit.unsavedDetail(fileName)}</p>
        <div className="mt-4 flex flex-wrap justify-end gap-2">
          <button type="button" className="control px-2.5" onClick={onCancel}>{t.common.cancel}</button>
          <button type="button" className="control outlined px-2.5" onClick={onDiscard}>{t.edit.discard}</button>
          <button type="button" className="primary" data-main disabled={saving} onClick={onSave}>
            {saving ? t.common.saving : t.edit.saveCopy}
          </button>
        </div>
      </div>
    </Dialog>
  )
}
