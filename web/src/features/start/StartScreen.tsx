import { useQuery } from '@tanstack/react-query'
import { FileIcon, FilePlusIcon, LockIcon, UploadIcon } from 'lucide-react'
import { NEW_UNITS, type NewUnits } from '../../../shared/blankSheet'
import { useI18n } from '../../i18n/useI18n'
import { queries } from '../../lib/queries'
import type { Theme } from '../../lib/types'
import { Logo, Wordmark } from '../../ui/Brand'
import { ThemeButton } from '../../ui/Buttons'
import { LanguageMenu } from '../../ui/LanguageMenu'
import { ScrollArea } from '../../ui/ScrollArea'
import { Problem, Working } from '../../ui/Status'
import { GridStage, Light } from './GridStage'

type Props = {
  theme: Theme
  opening: boolean
  error: unknown
  onTheme: () => void
  onChoose: () => void
  onNew: (units: NewUnits) => void
  onSample: (name: string) => void
}

export function StartScreen({ theme, opening, error, onTheme, onChoose, onNew, onSample }: Props) {
  const { t } = useI18n()
  const samples = useQuery(queries.samples())
  return (
    <GridStage>
      <div className="absolute top-4 right-4 z-10 flex gap-1.5">
        <LanguageMenu />
        <ThemeButton theme={theme} onClick={onTheme} />
      </div>
      <section className="floating lit-card rise relative w-full max-w-sm rounded-xl p-5">
        <span className="card-glow" aria-hidden="true"><Light /></span>
        <span className="card-edge" aria-hidden="true"><Light /></span>
        {opening ? (
          <Working title={t.start.reading} detail={t.start.readingDetail} />
        ) : (
          <>
            <header className="flex items-center gap-3">
              <Logo size={44} />
              <div>
                <h1><Wordmark width={150} /></h1>
                <p className="mt-1.5 text-xs text-muted">{t.start.tagline}</p>
              </div>
            </header>
            {error ? <div className="-mx-4 mt-2 -mb-2"><Problem error={error} /></div> : null}
            <button
              type="button"
              className="mt-4 flex w-full flex-col items-center gap-1 rounded-lg border border-dashed border-muted/40 px-4 py-6 hover:border-accent"
              onClick={onChoose}
            >
              <UploadIcon className="mb-1.5 size-5 text-accent-ink" aria-hidden="true" />
              <span className="font-semibold text-ink">{t.start.drop}</span>
              <span className="text-xs text-muted">{t.start.choose}</span>
            </button>
            <div role="group" aria-labelledby="new-drawing" className="mt-4">
              <h2 id="new-drawing" className="flex items-center gap-2 px-2.5 pb-1.5 font-semibold text-ink">
                <FilePlusIcon className="size-3.5 text-accent-ink" aria-hidden="true" /> {t.start.new}
              </h2>
              <div className="grid grid-cols-2 gap-2">
                {NEW_UNITS.map((units) => (
                  <button key={units} type="button" className="control outlined h-auto flex-col gap-0 px-2 py-1.5" onClick={() => onNew(units)}>
                    <span className="font-medium text-ink">{t.start.newIn[units]}</span>
                    <span className="text-xs tabular-nums">{t.start.newSize[units]}</span>
                  </button>
                ))}
              </div>
            </div>
            {samples.isError && <div className="-mx-4"><Problem error={samples.error} onRetry={() => void samples.refetch()} /></div>}
            {(samples.data?.length ?? 0) > 0 && (
              <div className="mt-4">
                <h2 className="px-2.5 pb-1 text-xs text-muted">{t.start.samples}</h2>
                <ScrollArea className="max-h-44">
                  {samples.data?.map((name) => (
                    <button key={name} type="button" className="row px-2.5" onClick={() => onSample(name)}>
                      <FileIcon className="size-3.5 shrink-0 text-muted" aria-hidden="true" />
                      <span className="truncate font-medium">{name}</span>
                    </button>
                  ))}
                </ScrollArea>
              </div>
            )}
            <p className="mt-4 flex items-center gap-2 text-xs text-muted">
              <LockIcon className="size-3.5" aria-hidden="true" /> {t.start.private}
            </p>
          </>
        )}
      </section>
    </GridStage>
  )
}
