import { useQuery } from '@tanstack/react-query'
import { FileIcon, LockIcon, UploadIcon } from 'lucide-react'
import { queries } from '../../lib/queries'
import type { Theme } from '../../lib/types'
import { Logo, Wordmark } from '../../ui/Brand'
import { ThemeButton } from '../../ui/Buttons'
import { LanguageMenu } from '../../ui/LanguageMenu'
import { Problem, Working } from '../../ui/Status'

type Props = {
  theme: Theme
  opening: boolean
  error: unknown
  onTheme: () => void
  onChoose: () => void
  onSample: (name: string) => void
}

export function StartScreen({ theme, opening, error, onTheme, onChoose, onSample }: Props) {
  const samples = useQuery(queries.samples())
  return (
    <main className="relative grid h-full place-items-center overflow-y-auto bg-canvas p-4">
      <div className="absolute top-4 right-4 z-10 flex gap-1.5">
        <LanguageMenu />
        <ThemeButton theme={theme} onClick={onTheme} />
      </div>
      <section className="floating rise w-full max-w-sm rounded-xl p-5">
        {opening ? (
          <Working title="Reading the drawing" detail="Finding sheets and layers" />
        ) : (
          <>
            <header className="flex items-center gap-3">
              <Logo size={44} />
              <div>
                <h1><Wordmark width={150} /></h1>
                <p className="mt-1.5 text-xs text-muted">Open, measure and check CAD drawings</p>
              </div>
            </header>
            {error ? <div className="-mx-4 mt-2 -mb-2"><Problem error={error} /></div> : null}
            <button
              type="button"
              className="mt-4 flex w-full flex-col items-center gap-1 rounded-lg border border-dashed border-muted/40 px-4 py-6 hover:border-accent"
              onClick={onChoose}
            >
              <UploadIcon className="mb-1.5 size-5 text-accent-ink" aria-hidden="true" />
              <span className="font-semibold text-ink">Drop a drawing here</span>
              <span className="text-xs text-muted">or click to choose a DWG or DXF file</span>
            </button>
            {samples.isError && <div className="-mx-4"><Problem error={samples.error} onRetry={() => void samples.refetch()} /></div>}
            {(samples.data?.length ?? 0) > 0 && (
              <div className="mt-4">
                <h2 className="px-2.5 pb-1 text-xs text-muted">Or try a sample</h2>
                <div className="max-h-44 overflow-y-auto">
                  {samples.data?.map((name) => (
                    <button key={name} type="button" className="row px-2.5" onClick={() => onSample(name)}>
                      <FileIcon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
                      <span className="truncate font-medium">{name}</span>
                    </button>
                  ))}
                </div>
              </div>
            )}
            <p className="mt-4 flex items-center gap-2 text-xs text-muted">
              <LockIcon className="size-3.5" aria-hidden="true" /> Files stay on this computer. Nothing is uploaded.
            </p>
          </>
        )}
      </section>
    </main>
  )
}
