import { UploadIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'

/** Covers a question field while the person drags files over it. */
export const DropHint = () => (
  <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center gap-2 rounded-xl bg-raised font-medium text-accent-ink">
    <span className="absolute inset-0 rounded-xl bg-accent-soft shadow-[inset_0_0_0_1px_var(--accent)]" />
    <UploadIcon className="relative size-3.5" aria-hidden="true" /><span className="relative">{useI18n().t.ask.dropFiles}</span>
  </div>
)
