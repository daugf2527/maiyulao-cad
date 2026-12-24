import { useQuery } from '@tanstack/react-query'
import { CircleCheckIcon } from 'lucide-react'
import { useI18n } from '../../i18n/useI18n'
import type { Messages } from '../../i18n/en'
import { size } from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Audit, DimIssue } from '../../lib/types'
import { SaveButton } from '../../ui/Buttons'
import { ScrollArea } from '../../ui/ScrollArea'
import { Loaded } from '../../ui/Status'

type Props = {
  docId: string
  layout: string
  active: string | null
  saving: boolean
  onIssue: (issue: DimIssue) => void
  onSave: () => void
}

export function CheckPanel({ docId, layout, ...props }: Props) {
  const { t } = useI18n()
  const audit = useQuery(queries.audit(docId, layout))
  return (
    <Loaded query={audit} title={t.check.loading} detail={t.check.loadingDetail}>
      {(data) => <Findings data={data} {...props} />}
    </Loaded>
  )
}

function Findings({ data, active, saving, onIssue, onSave }: Omit<Props, 'docId' | 'layout'> & { data: Audit }) {
  const { t, fmt } = useI18n()
  const wrong = data.dim_anomalies
  const unit = fmt.unitName(data.insunits_name)
  // The size problems have their own cards above, so do not repeat them here.
  const findings = (data.health?.findings ?? []).filter((f) => f.code !== 'OVERRIDDEN_DIMENSIONS')

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <ScrollArea className="flex min-h-0 flex-1 flex-col gap-2.5 p-3">
        <Headline audit={data} />
        {wrong.map((issue) => (
          <button
            key={issue.handle}
            type="button"
            aria-pressed={issue.handle === active}
            className={`card p-2.5 text-left ${issue.handle === active ? 'is-active' : ''}`}
            onClick={() => onIssue(issue)}
          >
            <span className="flex justify-between gap-3 text-xs">
              <span className="text-muted">{t.check.sizeOn(issue.handle)}</span>
              <span className="font-medium text-warn">{difference(issue, unit, t.check)}</span>
            </span>
            <span className="mt-1.5 grid grid-cols-2 gap-3">
              <Value name={t.check.written} value={issue.shown} />
              <Value name={t.check.drawn} value={size(issue.measured_cad, unit)} />
            </span>
          </button>
        ))}
        {data.dim_anchor_anomalies.length > 0 && (
          <section className="flex flex-col gap-1.5">
            <h3 className="text-xs text-muted">
              {t.check.loose(data.dim_anchor_anomalies_total)}
            </h3>
            {data.dim_anchor_anomalies.map((issue, i) => (
              <button
                key={`${issue.handle}-${i}`}
                type="button"
                className={`row card px-3 ${issue.handle === active ? 'is-active' : ''}`}
                onClick={() => onIssue(issue)}
              >
                <span className="flex-1">{t.check.sizeOn(issue.handle)}</span>
                <span className="font-mono text-xs text-ink">{issue.shown}</span>
              </button>
            ))}
          </section>
        )}
        {findings.length > 0 && (
          <section className="flex flex-col gap-2">
            <h3 className="text-xs text-muted">{t.check.other}</h3>
            {findings.map((f) => (
              <div key={f.code} className="card flex gap-2.5 p-3 text-xs">
                <span
                  className={`mt-1.5 size-1.5 shrink-0 rounded-full ${f.severity === 'info' ? 'bg-muted' : f.severity === 'critical' ? 'bg-bad' : 'bg-warn'}`}
                />
                <p>{fmt.finding(f)}</p>
              </div>
            ))}
          </section>
        )}
      </ScrollArea>
      {wrong.length > 0 && <SaveButton saving={saving} onClick={onSave}>{t.check.save}</SaveButton>}
    </div>
  )
}

function Headline({ audit }: { audit: Audit }) {
  const { check } = useI18n().t
  const wrong = audit.dim_anomalies.length
  const title =
    wrong > 0
      ? check.wrong(wrong)
      : audit.total_dims > 0
        ? check.allMatch
        : check.nothing
  const detail = audit.total_dims > 0 ? check.checked(audit.total_dims) : check.nothingDetail
  return (
    <header className="flex items-start gap-2.5">
      {wrong === 0 && audit.total_dims > 0 && <CircleCheckIcon className="mt-0.5 size-4 text-good" aria-hidden="true" />}
      <div>
        <h2 className="font-semibold text-ink">{title}</h2>
        <p className="mt-0.5 text-xs text-muted">{detail}</p>
      </div>
    </header>
  )
}

const Value = ({ name, value }: { name: string; value: string }) => (
  <span className="flex min-w-0 flex-col">
    <span className="text-xs text-muted">{name}</span>
    <span className="truncate font-mono text-sm text-ink">{value}</span>
  </span>
)

function difference(issue: DimIssue, unit: string, check: Messages['check']): string {
  if (issue.parsed_shown === undefined) return check.byHand
  const gap = issue.parsed_shown - issue.measured_cad
  const by = size(Math.abs(gap), unit)
  return gap > 0 ? check.tooLong(by) : check.tooShort(by)
}
