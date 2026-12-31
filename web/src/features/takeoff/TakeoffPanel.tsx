import { useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useI18n } from '../../i18n/useI18n'
import { count, oneLine } from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Measure, Room } from '../../lib/types'
import { blockLedger, checkLedger } from '../../../shared/takeoffLedger'
import { Fact } from '../../ui/Fact'
import { ScrollArea } from '../../ui/ScrollArea'
import { Segments } from '../../ui/Segments'
import { Caution, Loaded, PanelHint } from '../../ui/Status'
import { tip } from '../../ui/tip'

type Mode = 'blocks' | 'rooms' | 'lengths'
const MODES: Mode[] = ['blocks', 'rooms', 'lengths']

type Props = {
  docId: string
  layout: string
  ready?: boolean
  fast?: boolean
  block: string | null
  room: number | null
  onBlock: (name: string | null) => void
  onRoom: (room: Room | null) => void
}

export function TakeoffPanel({ docId, layout, ready = true, fast = false, block, room, onBlock, onRoom }: Props) {
  const { t, fmt } = useI18n()
  const [mode, setMode] = useState<Mode>('blocks')
  const sheetKey = `${docId}\0${layout}`
  const [fullKey, setFullKey] = useState<string | null>(null)
  const useFast = fast && fullKey !== sheetKey
  const measure = useQuery({ ...queries.measure(docId, layout, useFast), enabled: ready })
  const change = (next: Mode) => {
    setMode(next)
    onBlock(null)
    onRoom(null)
  }

  return (
    <Loaded
      query={measure}
      title={t.takeoff.loading}
      detail={t.takeoff.loadingDetail}
    >
      {(data) => (
        <div className="flex min-h-0 flex-1 flex-col">
          <Segments
            label={t.takeoff.label}
            items={MODES.map((id) => ({ id, label: t.takeoff[id] }))}
            value={mode}
            onChange={change}
            className="mx-2 mt-2"
          />
          <div key={mode} className="swap flex min-h-0 flex-1 flex-col">
            {mode === 'blocks' && (
              <List left={t.takeoff.block} right={t.takeoff.count}>
                {data.by_block.length === 0 && <PanelHint>{t.takeoff.noBlocks}</PanelHint>}
                {data.by_block.map((item) => (
                  <Row
                    key={item.block}
                    name={item.block}
                    value={count(item.count)}
                    active={item.block === block}
                    onClick={() => onBlock(item.block === block ? null : item.block)}
                  />
                ))}
              </List>
            )}
            {mode === 'blocks' && block !== null && <Coverage docId={docId} layout={layout} block={block} measure={data} />}
            {mode === 'rooms' && <RoomList docId={docId} layout={layout} active={room} onRoom={onRoom} />}
            {mode === 'lengths' && (
              <List left={t.takeoff.layer} right={t.takeoff.lineLength}>
                {data.by_layer.map((item) => (
                  <Row key={item.layer} name={item.layer} value={fmt.length(item.total_length, data.units)} />
                ))}
              </List>
            )}
          </div>
          <footer className="flex flex-col gap-1 border-t border-line px-3.5 py-2.5 text-xs">
            <Fact mono name={t.takeoff.allLines} value={fmt.length(data.total_linear_length, data.units)} />
            <Fact
              mono
              name={t.takeoff.closedArea}
              value={
                useFast && data.total_net_area === null ? (
                  <button
                    type="button"
                    aria-label={`${t.takeoff.closedArea} — ${t.common.showMore}`}
                    className="cursor-pointer underline decoration-dotted underline-offset-2 hover:text-accent"
                    onClick={() => setFullKey(sheetKey)}
                  >
                    {`${fmt.area(null, data.units)} · ${t.common.showMore}`}
                  </button>
                ) : (
                  fmt.area(data.total_net_area, data.units)
                )
              }
            />
            {!data.units.to_meters && <Caution>{t.takeoff.noUnit}</Caution>}
            {data.units.to_meters && data.scale_source === 'uncalibrated' && data.total_visible_entities > 0 && (
              <Caution>{t.takeoff.checkScale}</Caution>
            )}
            {(data.loops_incomplete || data.degraded) && <Caution>{t.takeoff.incomplete}</Caution>}
          </footer>
        </div>
      )}
    </Loaded>
  )
}

/**
 * How many of the row's blocks are highlighted. A row must never look smaller on the drawing than it counts, so when some
 * blocks cannot be shown the panel says so instead of leaving it to be noticed (#867).
 */
function Coverage({ docId, layout, block, measure }: { docId: string; layout: string; block: string; measure: Measure }) {
  const { t } = useI18n()
  const instances = useQuery(queries.instances(docId, layout, block))
  if (!instances.data) return null
  const counts = measure.by_block.filter((item) => item.block === block)
  const ledger = blockLedger({
    fingerprint: docId, layout, units: measure.units, scale_source: measure.scale_source, counts, instances: instances.data.instances,
  })
  const row = ledger.items[0]
  if (!row) return null
  const short = instances.data.truncated === true || checkLedger(ledger).some((problem) => problem.code === 'sum_mismatch')
  return (
    <div className="border-t border-line px-3.5 py-2 text-xs">
      {short ? <Caution>{t.takeoff.notAllShown(row.members.length, row.quantity)}</Caution> : <PanelHint>{t.takeoff.highlighted(row.members.length)}</PanelHint>}
    </div>
  )
}

function RoomList({ docId, layout, active, onRoom }: {
  docId: string
  layout: string
  active: number | null
  onRoom: Props['onRoom']
}) {
  const { t, fmt } = useI18n()
  const rooms = useQuery(queries.rooms(docId, layout))
  return (
    <Loaded query={rooms} title={t.takeoff.findingRooms}>
      {(data) =>
        data.rooms.length === 0 ? (
          <PanelHint>{t.takeoff.noRooms}</PanelHint>
        ) : (
          <List left={t.takeoff.room} right={t.takeoff.area}>
            {data.rooms.map((item) => (
              <Row
                key={item.id}
                name={oneLine(item.name ?? '') || t.takeoff.roomNumber(item.id)}
                value={item.area_m2 === null ? fmt.area(item.area_cad) : fmt.area(item.area_m2, { name: 'Meters', to_meters: 1 })}
                active={item.id === active}
                onClick={() => onRoom(item.id === active ? null : item)}
              />
            ))}
            <PanelHint>{t.takeoff.roomsHint}</PanelHint>
          </List>
        )
      }
    </Loaded>
  )
}

/** Rows that scroll under their column titles. */
const List = ({ left, right, children }: { left: string; right: string; children: ReactNode }) => (
  <>
    <div className="flex shrink-0 justify-between px-4 pt-2 pb-1.5 text-xs text-muted">
      <span>{left}</span>
      <span>{right}</span>
    </div>
    <ScrollArea className="flex min-h-0 flex-1 flex-col px-1.5 pb-2 *:shrink-0">{children}</ScrollArea>
  </>
)

function Row({ name, value, active = false, onClick }: {
  name: string
  value: string
  active?: boolean
  onClick?: () => void
}) {
  const body = (
    <>
      <span className="min-w-0 flex-1 truncate font-medium text-body" {...tip(name)}>{name}</span>
      <span className="font-mono text-xs text-ink tabular-nums">{value}</span>
    </>
  )
  const style = `row px-2 py-1 ${active ? 'is-active' : ''}`
  if (!onClick) return <div className={style}>{body}</div>
  return <button type="button" aria-pressed={active} className={style} onClick={onClick}>{body}</button>
}
