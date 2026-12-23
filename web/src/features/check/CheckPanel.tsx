import { useQuery } from '@tanstack/react-query'
import { CircleCheckIcon } from 'lucide-react'
import * as fmt from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Audit, DimIssue } from '../../lib/types'
import { SaveButton } from '../../ui/Buttons'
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
  const audit = useQuery(queries.audit(docId, layout))
  return (
    <Loaded query={audit} title="Checking the sizes" detail="Comparing what is written with what is drawn.">
      {(data) => <Findings data={data} {...props} />}
    </Loaded>
  )
}

function Findings({ data, active, saving, onIssue, onSave }: Omit<Props, 'docId' | 'layout'> & { data: Audit }) {
  const wrong = data.dim_anomalies
  const unit = fmt.unitName(data.insunits_name)
  // The size problems have their own cards above, so do not repeat them here.
  const findings = (data.health?.findings ?? []).filter((f) => f.code !== 'OVERRIDDEN_DIMENSIONS')

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto p-3">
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
              <span className="text-muted">Size on {issue.handle}</span>
              <span className="font-medium text-warn">{difference(issue, unit)}</span>
            </span>
            <span className="mt-1.5 grid grid-cols-2 gap-3">
              <Value name="Written" value={issue.shown} />
              <Value name="Drawn" value={fmt.size(issue.measured_cad, unit)} />
            </span>
          </button>
        ))}
        {data.dim_anchor_anomalies.length > 0 && (
          <section className="flex flex-col gap-1.5">
            <h3 className="text-xs text-muted">
              {fmt.plural(data.dim_anchor_anomalies_total, 'size')} not attached to any line
            </h3>
            {data.dim_anchor_anomalies.map((issue, i) => (
              <button
                key={`${issue.handle}-${i}`}
                type="button"
                className={`row card px-3 ${issue.handle === active ? 'is-active' : ''}`}
                onClick={() => onIssue(issue)}
              >
                <span className="flex-1">Size on {issue.handle}</span>
                <span className="font-mono text-xs text-ink">{issue.shown}</span>
              </button>
            ))}
          </section>
        )}
        {findings.length > 0 && (
          <section className="flex flex-col gap-2">
            <h3 className="text-xs text-muted">Other findings</h3>
            {findings.map((f) => (
              <div key={f.code} className="card flex gap-2.5 p-3 text-xs">
                <span
                  className={`mt-1.5 size-1.5 shrink-0 rounded-full ${f.severity === 'info' ? 'bg-muted' : f.severity === 'critical' ? 'bg-bad' : 'bg-warn'}`}
                />
                <p>{f.message}</p>
              </div>
            ))}
          </section>
        )}
      </div>
      {wrong.length > 0 && <SaveButton saving={saving} onClick={onSave}>Save a copy with these circled</SaveButton>}
    </div>
  )
}

function Headline({ audit }: { audit: Audit }) {
  const wrong = audit.dim_anomalies.length
  const title =
    wrong > 0
      ? `${fmt.plural(wrong, 'size')} ${wrong === 1 ? 'does' : 'do'} not match the drawing`
      : audit.total_dims > 0
        ? 'Every written size matches'
        : 'No sizes to check'
  const detail =
    audit.total_dims > 0
      ? `${fmt.plural(audit.total_dims, 'size')} checked on this sheet.`
      : 'This sheet has no dimensions, so nothing could be compared.'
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

function difference(issue: DimIssue, unit: string): string {
  if (issue.parsed_shown === undefined) return 'Changed by hand'
  const gap = issue.parsed_shown - issue.measured_cad
  return `${fmt.size(Math.abs(gap), unit)} too ${gap > 0 ? 'long' : 'short'}`
}
