import type { ToastMessage } from '../lib/types'
import { Logo } from './Brand'

/** A short message about what just happened. */
export function Toast({ message, bad, action, onClose }: ToastMessage & { onClose: () => void }) {
  return (
    <div role={bad ? 'alert' : 'status'} className="floating rise flex max-w-full items-center gap-2.5 rounded-[10px] py-1.5 pr-3 pl-2 text-xs">
      <Logo size={20} />
      <p className="font-medium text-ink">{message}</p>
      {action && (
        <button
          type="button"
          className="control outlined -mr-1.5 px-2.5"
          onClick={() => {
            action.run()
            onClose()
          }}
        >
          {action.label}
        </button>
      )}
    </div>
  )
}
