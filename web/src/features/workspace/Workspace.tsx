import { useEffect, useRef, useState } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import type { Box, ExportKind } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { api, errorText } from '../../lib/api'
import { boxAround } from '../../lib/box'
import { changeKey } from '../../lib/format'
import { queries } from '../../lib/queries'
import type { Doc, Side, Tab, Theme, Tool } from '../../lib/types'
import { Segments } from '../../ui/Segments'
import { Problem, Working } from '../../ui/Status'
import { CheckPanel } from '../check/CheckPanel'
import { ComparePanel } from '../compare/ComparePanel'
import { ExportMenu } from '../export/ExportMenu'
import { InfoPanel } from '../info/InfoPanel'
import { LayersPanel } from '../layers/LayersPanel'
import { SearchBox } from '../search/SearchBox'
import { ShortcutsDialog } from '../shortcuts/ShortcutsDialog'
import { TakeoffPanel } from '../takeoff/TakeoffPanel'
import { NoteCard } from '../viewer/notes/NoteCard'
import { useNotes } from '../viewer/notes/useNotes'
import { marksFor, roomOf, type Focus } from '../viewer/selection/focus'
import { EntityCard, GroupCard } from '../viewer/selection/SelectionCards'
import { usePicking } from '../viewer/selection/usePicking'
import { Toolbar } from '../viewer/Toolbar'
import { Viewer, type ViewerHandle } from '../viewer/Viewer'
import { DetailsPanel } from './DetailsPanel'
import { Header } from './Header'
import { Sidebar } from './Sidebar'
import { useLayerVisibility } from './useLayerVisibility'
import { useSheet } from './useSheet'
import { useShortcuts } from './useShortcuts'

type Props = {
  doc: Doc
  before: Doc | null
  theme: Theme
  opening: boolean
  notify: (message: string, bad?: boolean) => void
  onTheme: () => void
  onOpen: () => void
  onOpenBefore: () => void
  onClearBefore: () => void
}

const isWide = () => window.matchMedia('(min-width: 1024px)').matches

/** One open drawing. It joins the viewer and the panels; the work itself is in their own folders. */
export function Workspace({ doc, before, theme, opening, notify, ...actions }: Props) {
  const { t } = useI18n()
  const viewer = useRef<ViewerHandle>(null)
  const [tab, setTab] = useState<Tab>('takeoff')
  const [side, setSide] = useState<Side>('after')
  const [tool, setTool] = useState<Tool>('select')
  const [snapOn, setSnapOn] = useState(true)
  const [zoom, setZoom] = useState(100)
  const [focus, setFocus] = useState<Focus | null>(null)
  const [layersOpen, setLayersOpen] = useState(isWide)
  const [helpOpen, setHelpOpen] = useState(false)
  const [panelOpen, setPanelOpen] = useState(isWide)

  const shownSide = tab === 'compare' && before ? side : 'after'
  const sheet = useSheet({ doc, before, theme, showBefore: shownSide === 'before' })
  const layers = useLayerVisibility(sheet.layers)
  const notes = useNotes()
  const picking = usePicking({ docId: sheet.shownDoc.id, sheet: sheet.sheet, hidden: layers.hidden, onFocus: setFocus, notify })
  const layout = sheet.sheet ?? ''
  const ready = sheet.sheet !== undefined
  const block = focus?.kind === 'block' ? focus.name : null
  const snapping = snapOn && tool === 'measure'
  const instances = useQuery({ ...queries.instances(doc.id, layout, block ?? ''), enabled: ready && block !== null })
  const snap = useQuery({ ...queries.snap(sheet.shownDoc.id, layout), enabled: ready && snapping })

  const save = useMutation({
    mutationFn: (job: () => Promise<string>) => job(),
    onSuccess: (name) => notify(t.common.saved(name)),
    onError: (error) => notify(errorText(error, t), true),
  })
  const exportFile = (kind: ExportKind) =>
    save.mutate(() => api.export(doc.id, { kind, layout, notes: notes.written, includeAudit: false }))
  const saveChecked = () =>
    save.mutate(() => api.export(doc.id, { kind: 'notes-dwg', layout, notes: [], includeAudit: true }))

  const changeTab = (next: Tab) => {
    setTab(next)
    setFocus(null)
    setPanelOpen(true)
  }
  const changeTool = (next: Tool) => {
    setTool(next)
    notes.close()
    if (focus?.kind === 'entities') setFocus(null)
  }
  const changeSheet = (name: string) => {
    sheet.setLayout(name)
    layers.showAll()
    setFocus(null)
  }
  const lookAt = (next: Focus, box: Box) => {
    setFocus(next)
    viewer.current?.focus(box)
  }

  useShortcuts({
    onTool: changeTool,
    onFit: () => viewer.current?.fit(),
    onSnap: () => setSnapOn(!snapOn),
    onHelp: () => setHelpOpen(true),
    onEscape: () => {
      setFocus(null)
      changeTool('select')
    },
  })

  // A comparison starts with the whole sheet in view, so no change is off screen.
  const beforeId = before?.id
  useEffect(() => {
    if (beforeId) viewer.current?.fit()
  }, [beforeId])

  const tabs = (className?: string) => (
    <Segments
      label={t.panels.label}
      items={[
        { id: 'takeoff', label: t.panels.takeoff },
        { id: 'check', label: t.panels.check, badge: sheet.issues.length },
        { id: 'compare', label: t.panels.compare, badge: sheet.diff?.total_changes },
        { id: 'info', label: t.panels.info },
      ]}
      value={tab}
      onChange={changeTab}
      className={className}
    />
  )

  return (
    <div className="relative flex h-full bg-shell">
      <Sidebar open={layersOpen} onCollapse={() => setLayersOpen(false)}>
        <LayersPanel
          layers={sheet.layers}
          colors={sheet.colors}
          hidden={layers.hidden}
          onToggle={layers.toggle}
          onShowAll={layers.showAll}
          onHideAll={layers.hideAll}
        />
      </Sidebar>
      {/* On a wide screen the work area is a rounded card on the shell. */}
      <div
        className={`flex min-w-0 flex-1 flex-col overflow-hidden bg-canvas transition-[margin] duration-300 ease-fluid lg:my-2 lg:mr-2 lg:rounded-xl lg:border lg:border-line ${layersOpen ? '' : 'lg:ml-2'}`}
      >
        <Header
          fileName={doc.name}
          sheet={sheet.sheet}
          sheets={sheet.names}
          theme={theme}
          layersOpen={layersOpen}
          panelOpen={panelOpen}
          tabs={tabs()}
          search={ready && (
            <SearchBox
              docId={doc.id}
              layout={layout}
              layers={sheet.layers}
              blocks={sheet.blocks}
              onText={(entity) => lookAt({ kind: 'entities', entities: [entity], units: sheet.units }, entity.bbox)}
              onBlock={(name) => {
                changeTab('takeoff')
                setFocus({ kind: 'block', name })
              }}
              onLayer={layers.showOnly}
            />
          )}
          exportMenu={<ExportMenu notes={notes.written.length} saving={save.isPending} onExport={exportFile} />}
          onOpen={actions.onOpen}
          onSheet={changeSheet}
          onTheme={actions.onTheme}
          onHelp={() => setHelpOpen(true)}
          onLayers={() => setLayersOpen(!layersOpen)}
          onPanel={() => setPanelOpen(!panelOpen)}
        />

        <div className="relative flex min-h-0 flex-1 max-lg:flex-col">
          <main className="relative min-h-0 min-w-0 flex-1 overflow-hidden">
            {sheet.svg && sheet.drawing ? (
              <Viewer
                key={`${doc.id}/${layout}`}
                ref={viewer}
                drawing={sheet.drawing}
                svg={sheet.svg}
                hidden={layers.hidden}
                tool={tool}
                units={sheet.units}
                marks={marksFor({
                  focus, tab, side: shownSide, diff: sheet.diff, issues: sheet.issues, instances: instances.data, issueSize: sheet.small,
                })}
                room={roomOf(focus)}
                notes={notes}
                snap={snapping ? snap.data : undefined}
                onPickPoint={picking.pickPoint}
                onPickArea={picking.pickArea}
                onZoom={setZoom}
              />
            ) : (
              <div className="grid size-full place-items-center bg-canvas">
                {sheet.error ? <Problem error={sheet.error} onRetry={sheet.retry} /> : <Working title={t.viewer.drawingSheet} />}
              </div>
            )}

            <div className="pointer-events-none absolute inset-x-3 top-3 flex justify-start *:pointer-events-auto">
              {notes.open ? (
                <NoteCard
                  key={notes.open.id}
                  note={notes.open}
                  number={notes.notes.indexOf(notes.open) + 1}
                  onText={(text) => notes.write(notes.open!.id, text)}
                  onDelete={() => notes.remove(notes.open!.id)}
                  onClose={notes.close}
                />
              ) : snapping && !snap.data ? (
                <p role="status" className="floating rounded-md px-2.5 py-1.5 text-xs text-muted">
                  {snap.isError ? t.viewer.noSnap : t.viewer.gettingSnap}
                </p>
              ) : (
                focus?.kind === 'entities' && (
                  focus.entities.length === 1 ? (
                    <EntityCard entity={focus.entities[0]!} units={focus.units} onClose={() => setFocus(null)} />
                  ) : (
                    <GroupCard entities={focus.entities} units={focus.units} onClose={() => setFocus(null)} />
                  )
                )
              )}
            </div>
            <div className="absolute bottom-3 left-1/2 -translate-x-1/2">
              <Toolbar
                tool={tool}
                zoom={zoom}
                snap={snapOn}
                onTool={changeTool}
                onSnap={() => setSnapOn(!snapOn)}
                onZoom={(factor) => viewer.current?.zoomBy(factor)}
                onFit={() => viewer.current?.fit()}
              />
            </div>
          </main>

          <DetailsPanel open={panelOpen}>
            {tabs('mx-2 mt-2 shrink-0 lg:hidden')}
            <div key={tab} className="swap flex min-h-0 flex-1 flex-col">
              {!ready && !sheet.error && <Working title={t.start.reading} />}
              {ready && tab === 'takeoff' && (
                <TakeoffPanel
                  key={`${doc.id}/${layout}`}
                  docId={doc.id}
                  layout={layout}
                  block={block}
                  room={focus?.kind === 'room' ? focus.room.id : null}
                  onBlock={(name) => setFocus(name ? { kind: 'block', name } : null)}
                  onRoom={(room) => (room ? lookAt({ kind: 'room', room }, room.bbox) : setFocus(null))}
                />
              )}
              {ready && tab === 'check' && (
                <CheckPanel
                  docId={doc.id}
                  layout={layout}
                  active={focus?.kind === 'issue' ? focus.issue.handle : null}
                  saving={save.isPending}
                  onIssue={(issue) => lookAt({ kind: 'issue', issue }, boxAround(issue, sheet.small * 6))}
                  onSave={saveChecked}
                />
              )}
              {ready && tab === 'compare' && (
                <ComparePanel
                  doc={doc}
                  before={before}
                  layout={layout}
                  side={side}
                  active={focus?.kind === 'change' ? changeKey(focus.change) : null}
                  opening={opening}
                  saving={save.isPending}
                  onChoose={actions.onOpenBefore}
                  onClear={() => {
                    setSide('after')
                    setFocus(null)
                    actions.onClearBefore()
                  }}
                  onSide={setSide}
                  onChange={(change) => {
                    if (change.status !== 'modified') setSide(change.status === 'removed' ? 'before' : 'after')
                    if (change.bbox) lookAt({ kind: 'change', change }, change.bbox)
                  }}
                  onSave={() => before && save.mutate(() => api.saveRedline(before.id, doc.id, layout))}
                />
              )}
              {ready && tab === 'info' && sheet.info && <InfoPanel data={sheet.info} />}
            </div>
          </DetailsPanel>
        </div>
      </div>
      {helpOpen && <ShortcutsDialog onClose={() => setHelpOpen(false)} />}
    </div>
  )
}
