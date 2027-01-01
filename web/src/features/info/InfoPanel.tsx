import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useI18n } from '../../i18n/useI18n'
import { count, countAtLeast, fileSize, oneLine } from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Inspect } from '../../lib/types'
import { Fact } from '../../ui/Fact'
import { ScrollArea } from '../../ui/ScrollArea'
import { Caution, Loaded } from '../../ui/Status'

const RELEASES: Record<string, string> = {
  AC1012: 'R13', AC1014: 'R14', AC1015: '2000', AC1018: '2004', AC1021: '2007', AC1024: '2010', AC1027: '2013', AC1032: '2018',
}

type Props = { docId: string; layout: string; summary?: Inspect['inspect'] }

export function InfoPanel({ docId, layout, summary }: Props) {
  const { t } = useI18n()
  const detail = useQuery(queries.inspectInfo(docId, layout))
  if (summary && detail.isPending) {
    return (
      <ScrollArea className="flex min-h-0 flex-1 flex-col gap-4 p-3">
        <FileSection data={summary} />
        <Loaded query={detail} title={t.start.reading}>{() => null}</Loaded>
      </ScrollArea>
    )
  }
  return (
    <Loaded query={detail} title={t.start.reading}>
      {(payload) => <InfoBody data={payload.inspect} />}
    </Loaded>
  )
}

function FileSection({ data }: { data: Inspect['inspect'] }) {
  const { info } = useI18n().t
  const release = RELEASES[data.probe.version_code]
  const fonts = data.missing_shx_fonts ?? []
  return (
    <Section title={info.file}>
      <Fact name={info.format} value={release ? `AutoCAD ${release}` : data.probe.version_code} />
      <Fact name={info.size} value={fileSize(data.probe.file_size_bytes)} />
      {/* The deferred opening counts top-level objects only (an array INSERT is 1) until the detail expands them. */}
      <Fact name={info.objects} value={countAtLeast(data.visible_entities, data.expansion_deferred === true)} />
      {(data.xrefs?.length ?? 0) > 0 && <Fact name={info.linked} value={count(data.xrefs!.length)} />}
      {fonts.length > 0 && <Caution>{info.missingFonts(fonts.join(', '))}</Caution>}
      {data.needs_oda_fallback && <Caution>{info.needsAutocad}</Caution>}
    </Section>
  )
}

function InfoBody({ data }: { data: Inspect['inspect'] }) {
  const { info } = useI18n().t
  const title = Object.entries(info.fields).flatMap(([key, name]) => {
    const value = data.title_block?.[key]
    return typeof value === 'string' && value.trim() ? [[name, value] as const] : []
  })
  return (
    <ScrollArea className="flex min-h-0 flex-1 flex-col gap-4 p-3">
      <Section title={info.titleBlock}>
        {title.length > 0 ? (
          title.map(([name, value]) => <Fact key={name} name={name} value={oneLine(value)} />)
        ) : (
          <p className="text-xs text-muted">{info.noTitleBlock}</p>
        )}
      </Section>
      <FileSection data={data} />
      {(data.native_tables ?? []).map((table, i) => (
        <Section key={i} title={table.table_title || info.table(i + 1)}>
          <div className="card overflow-x-auto">
            <table className="text-xs">
              <tbody>
                {table.grid.map((row, r) => (
                  <tr key={r} className="border-line not-last:border-b">
                    {row.map((cell, c) => (
                      <td key={c} className="px-2 py-1 align-top whitespace-nowrap">{oneLine(cell ?? '')}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Section>
      ))}
      {(data.design_notes ?? []).map((note, i) => (
        <Section key={i} title={note.header?.replace(/[:：]\s*$/, '') || info.notes}>
          <p className="card p-3 text-xs whitespace-pre-line">{withoutHeader(note)}</p>
        </Section>
      ))}
    </ScrollArea>
  )
}

const withoutHeader = (note: { header?: string; text: string }) =>
  note.header && note.text.startsWith(note.header) ? note.text.slice(note.header.length).trim() : note.text

const Section = ({ title, children }: { title: string; children: ReactNode }) => (
  <section className="flex flex-col gap-2">
    <h2 className="font-semibold text-ink">{title}</h2>
    {children}
  </section>
)
