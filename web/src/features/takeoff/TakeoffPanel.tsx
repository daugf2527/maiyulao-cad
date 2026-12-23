import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import * as fmt from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Room } from '../../lib/types'
import { Fact } from '../../ui/Fact'
import { Segments } from '../../ui/Segments'
import { Caution, Loaded, PanelHint } from '../../ui/Status'

type Mode = 'blocks' | 'rooms' | 'lengths'
const MODES: { id: Mode; label: string }[] = [
  { id: 'blocks', label: 'Blocks' },
  { id: 'rooms', label: 'Rooms' },
  { id: 'lengths', label: 'Lengths' },
]

type Props = {
  docId: string
  layout: string
  block: string | null
  room: number | null
  onBlock: (name: string | null) => void
  onRoom: (room: Room | null) => void
}

export function TakeoffPanel({ docId, layout, block, room, onBlock, onRoom }: Props) {
  const [mode, setMode] = useState<Mode>('blocks')
  const measure = useQuery(queries.measure(docId, layout))
  const change = (next: Mode) => {
    setMode(next)
    onBlock(null)
    onRoom(null)
  }

  return (
    <Loaded
      query={measure}
      title="Counting blocks and areas"
      detail="A big drawing can take a few seconds. You can keep looking around."
    >
      {(data) => (
        <div className="flex min-h-0 flex-1 flex-col">
          <Segments label="What to count" items={MODES} value={mode} onChange={change} className="mx-2 mt-2" />
          <div key={mode} className="swap flex min-h-0 flex-1 flex-col overflow-y-auto px-1.5 py-2 *:shrink-0">
            {mode === 'blocks' && (
              <>
                <Heading left="Block" right="Count" />
                {data.by_block.length === 0 && <PanelHint>There are no blocks on this sheet.</PanelHint>}
                {data.by_block.map((item) => (
                  <Row
                    key={item.block}
                    name={item.block}
                    value={fmt.count(item.count)}
                    active={item.block === block}
                    onClick={() => onBlock(item.block === block ? null : item.block)}
                  />
                ))}
              </>
            )}
            {mode === 'rooms' && <RoomList docId={docId} layout={layout} active={room} onRoom={onRoom} />}
            {mode === 'lengths' && (
              <>
                <Heading left="Layer" right="Line length" />
                {data.by_layer.map((item) => (
                  <Row key={item.layer} name={item.layer} value={fmt.length(item.total_length, data.units)} />
                ))}
              </>
            )}
          </div>
          <footer className="flex flex-col gap-1 border-t border-line px-3.5 py-2.5 text-xs">
            <Fact mono name="All lines" value={fmt.length(data.total_linear_length, data.units)} />
            <Fact mono name="Closed area" value={fmt.area(data.total_net_area, data.units)} />
            {!data.units.to_meters && <Caution>This file does not say which unit it uses.</Caution>}
            {data.units.to_meters && data.scale_source === 'uncalibrated' && (
              <Caution>Check the scale before you quote these.</Caution>
            )}
            {(data.loops_incomplete || data.degraded) && <Caution>Some shapes could not be measured.</Caution>}
          </footer>
        </div>
      )}
    </Loaded>
  )
}

function RoomList({ docId, layout, active, onRoom }: {
  docId: string
  layout: string
  active: number | null
  onRoom: Props['onRoom']
}) {
  const rooms = useQuery(queries.rooms(docId, layout))
  return (
    <Loaded query={rooms} title="Finding rooms">
      {(data) =>
        data.rooms.length === 0 ? (
          <PanelHint>No closed rooms were found on this sheet.</PanelHint>
        ) : (
          <>
            <Heading left="Room" right="Area" />
            {data.rooms.map((item) => (
              <Row
                key={item.id}
                name={fmt.oneLine(item.name ?? '') || `Room ${item.id}`}
                value={item.area_m2 === null ? fmt.area(item.area_cad) : fmt.area(item.area_m2, { name: 'Meters', to_meters: 1 })}
                active={item.id === active}
                onClick={() => onRoom(item.id === active ? null : item)}
              />
            ))}
            <PanelHint>Doorways are closed automatically to find each room, so check these against the drawing.</PanelHint>
          </>
        )
      }
    </Loaded>
  )
}

const Heading = ({ left, right }: { left: string; right: string }) => (
  <div className="flex justify-between px-2.5 pb-1.5 text-xs text-muted">
    <span>{left}</span>
    <span>{right}</span>
  </div>
)

function Row({ name, value, active = false, onClick }: {
  name: string
  value: string
  active?: boolean
  onClick?: () => void
}) {
  const body = (
    <>
      <span className="min-w-0 flex-1 truncate font-medium text-body" title={name}>{name}</span>
      <span className="font-mono text-xs text-ink tabular-nums">{value}</span>
    </>
  )
  const style = `row px-2 py-1 ${active ? 'is-active' : ''}`
  if (!onClick) return <div className={style}>{body}</div>
  return <button type="button" aria-pressed={active} className={style} onClick={onClick}>{body}</button>
}
