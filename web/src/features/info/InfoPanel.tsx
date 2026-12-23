import type { ReactNode } from 'react'
import * as fmt from '../../lib/format'
import type { Inspect } from '../../lib/types'
import { Fact } from '../../ui/Fact'
import { Caution } from '../../ui/Status'

const TITLE_FIELDS: [string, string][] = [
  ['drawing_title', 'Title'], ['drawing_no', 'Number'], ['project', 'Project'], ['company', 'Company'],
  ['scale', 'Scale'], ['date', 'Date'], ['author', 'Author'],
]
const RELEASES: Record<string, string> = {
  AC1012: 'R13', AC1014: 'R14', AC1015: '2000', AC1018: '2004', AC1021: '2007', AC1024: '2010', AC1027: '2013', AC1032: '2018',
}

export function InfoPanel({ data }: { data: Inspect['inspect'] }) {
  const title = TITLE_FIELDS.flatMap(([key, name]) => {
    const value = data.title_block?.[key]
    return typeof value === 'string' && value.trim() ? [[name, value] as const] : []
  })
  const release = RELEASES[data.probe.version_code]
  const fonts = data.missing_shx_fonts ?? []
  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-3">
      <Section title="Title block">
        {title.length > 0 ? (
          title.map(([name, value]) => <Fact key={name} name={name} value={fmt.oneLine(value)} />)
        ) : (
          <p className="text-xs text-muted">No title block was found on this sheet.</p>
        )}
      </Section>
      <Section title="File">
        <Fact name="Format" value={release ? `AutoCAD ${release}` : data.probe.version_code} />
        <Fact name="Size" value={fmt.fileSize(data.probe.file_size_bytes)} />
        <Fact name="Objects on this sheet" value={fmt.count(data.visible_entities)} />
        {(data.xrefs?.length ?? 0) > 0 && <Fact name="Linked files" value={fmt.count(data.xrefs!.length)} />}
        {fonts.length > 0 && <Caution>Missing fonts: {fonts.join(', ')}. Text may look a little different.</Caution>}
        {data.needs_oda_fallback && <Caution>Some objects need AutoCAD to show fully.</Caution>}
      </Section>
      {data.native_tables.map((table, i) => (
        <Section key={i} title={table.table_title || `Table ${i + 1}`}>
          <div className="card overflow-x-auto">
            <table className="text-xs">
              <tbody>
                {table.grid.map((row, r) => (
                  <tr key={r} className="border-line not-last:border-b">
                    {row.map((cell, c) => (
                      <td key={c} className="px-2 py-1 align-top whitespace-nowrap">{fmt.oneLine(cell ?? '')}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </Section>
      ))}
      {data.design_notes.map((note, i) => (
        <Section key={i} title={note.header?.replace(/[:：]\s*$/, '') || 'Notes'}>
          <p className="card p-3 text-xs whitespace-pre-line">{withoutHeader(note)}</p>
        </Section>
      ))}
    </div>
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
