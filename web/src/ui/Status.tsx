import { Component, type ErrorInfo, type ReactNode } from 'react'
import type { UseQueryResult } from '@tanstack/react-query'
import { AlertTriangleIcon } from 'lucide-react'
import { useI18n } from '../i18n/useI18n'
import { errorText } from '../lib/api'
import { LoadingLogo } from './Brand'

/** The loading logo. In a flex column, such as a panel, it sits in the middle of the free space. */
export function Working({ title, detail }: { title: string; detail?: string }) {
  return (
    <div role="status" className="flex flex-1 flex-col items-center justify-center gap-2 px-6 py-8 text-center">
      <LoadingLogo />
      <p className="font-semibold text-ink">{title}</p>
      {detail && <p className="text-xs text-muted">{detail}</p>}
    </div>
  )
}

/** `action` is the name of the button, when something other than trying again helps. */
export function Problem({ error, action, onRetry }: { error: unknown; action?: string; onRetry?: () => void }) {
  const { t } = useI18n()
  return (
    <div role="alert" className="m-4 flex flex-col items-start gap-3 rounded-xl bg-bad-soft p-4 text-xs">
      <p className="text-ink">{errorText(error, t)}</p>
      {onRetry && (
        <button type="button" className="control outlined px-2.5" onClick={onRetry}>
          {action ?? t.common.tryAgain}
        </button>
      )}
    </div>
  )
}

export function Caution({ children }: { children: ReactNode }) {
  return (
    <p className="flex items-start gap-2 text-xs text-warn">
      <AlertTriangleIcon className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
      <span>{children}</span>
    </p>
  )
}

export const PanelHint = ({ children }: { children: ReactNode }) => (
  <p className="px-4 py-3 text-xs text-muted">{children}</p>
)

/** Shows the loading and error states of a question, then its answer. */
export function Loaded<T>({ query, title, detail, children }: {
  query: UseQueryResult<T>
  title: string
  detail?: string
  children: (data: T) => ReactNode
}) {
  if (query.isPending) return <Working title={title} detail={detail} />
  if (query.isError) return <Problem error={query.error} onRetry={() => void query.refetch()} />
  return children(query.data)
}

type BoundaryProps = {
  /** Clears a caught failure when the person switches drawings, sheets or tabs. */
  resetKey?: string
  children: ReactNode
}
type BoundaryState = { error: unknown; hasError: boolean; resetKey?: string }

/** Keeps an unexpected render failure inside its panel instead of blanking the whole page. */
export class ErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null, hasError: false, resetKey: this.props.resetKey }

  static getDerivedStateFromError(error: unknown): Partial<BoundaryState> {
    return { error, hasError: true }
  }

  static getDerivedStateFromProps(props: BoundaryProps, state: BoundaryState): Partial<BoundaryState> | null {
    if (props.resetKey === state.resetKey) return null
    return { error: null, hasError: false, resetKey: props.resetKey }
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error('[ErrorBoundary]', error, info.componentStack)
  }

  render() {
    if (!this.state.hasError) return this.props.children
    return <Problem error={this.state.error} onRetry={() => this.setState({ error: null, hasError: false })} />
  }
}
