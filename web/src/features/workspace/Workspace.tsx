import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { MAX_TARGETS, type Box, type ExportKind } from '../../../shared/types'
import { useI18n } from '../../i18n/useI18n'
import { api, errorText } from '../../lib/api'
import { boxAround, boxSize } from '../../../shared/box'
import type { CommandId } from '../../lib/commands'
import { changeKey } from '../../lib/format'
import { queries } from '../../lib/queries'
import { snapOf } from '../../lib/shapes'
import type { Doc, Notify, Side, Tab, Theme } from '../../lib/types'
import { Segments } from '../../ui/Segments'
import { Problem, Working } from '../../ui/Status'
import { CheckPanel } from '../check/CheckPanel'
import { CommandLine } from '../commands/CommandLine'
import { OPTION_KEYS } from '../commands/draft'
import { usualHeight } from '../commands/textHeight'
import { useCommand } from '../commands/useCommand'
import { useCommandLine } from '../commands/useCommandLine'
import { ComparePanel } from '../compare/ComparePanel'
import { HistoryButtons } from '../edit/HistoryButtons'
import { useEditing } from '../edit/useEditing'
import type { Edits } from '../edit/useHistory'
import { ExportMenu } from '../export/ExportMenu'
import { InfoPanel } from '../info/InfoPanel'
import { LayerMenu } from '../layers/LayerMenu'
import { LayersPanel } from '../layers/LayersPanel'
import { useCurrentLayer } from '../layers/useCurrentLayer'
import { SearchBox } from '../search/SearchBox'
import { ShortcutsDialog } from '../shortcuts/ShortcutsDialog'
import { TakeoffPanel } from '../takeoff/TakeoffPanel'
import { AidsBar } from '../viewer/AidsBar'
import { aciColor } from '../viewer/canvas/colors'
import { NoteCard } from '../viewer/notes/NoteCard'
import { useNotes } from '../viewer/notes/useNotes'
import { marksFor, roomOf, selectionOf, type Focus } from '../viewer/selection/focus'
import { EntityCard, GroupCard } from '../viewer/selection/SelectionCards'
import { usePicking } from '../viewer/selection/usePicking'
import { ToolStrip } from '../viewer/ToolStrip'
import { ZoomBar } from '../viewer/ZoomBar'
import { useAids } from '../viewer/useAids'
import { Viewer, type ViewerHandle } from '../viewer/Viewer'
import { DetailsPanel } from './DetailsPanel'
import { Header } from './Header'
import { Sidebar } from './Sidebar'
import { useLayerVisibility } from './useLayerVisibility'
import { useSheet } from './useSheet'

type Props = {
  doc: Doc
  edits: Edits
  before: Doc | null
  theme: Theme
  opening: boolean
  notify: Notify
  /** The message to show now, if any. */
  toast: ReactNode
  onTheme: () => void
  onOpen: () => void
  onOpenBefore: () => void
  onClearBefore: () => void
}

const isWide = () => window.matchMedia('(min-width: 1024px)').matches

/** One open drawing. It joins the viewer and the panels; the work itself is in their own folders. */
export function Workspace({ doc, edits, before, theme, opening, notify, toast, ...actions }: Props) {
  const { t } = useI18n()
  const viewer = useRef<ViewerHandle>(null)
  const [tab, setTab] = useState<Tab>('takeoff')
  const [side, setSide] = useState<Side>('after')
  const aids = useAids()
  const [zoom, setZoom] = useState(100)
  const [focus, setFocus] = useState<Focus | null>(null)
  const [layersOpen, setLayersOpen] = useState(isWide)
  const [helpOpen, setHelpOpen] = useState(false)
  const [panelOpen, setPanelOpen] = useState(isWide)

  const shownSide = tab === 'compare' && before ? side : 'after'
  const sheet = useSheet({ doc, before, theme, showBefore: shownSide === 'before' })
  const layers = useLayerVisibility(sheet.layers)
  const layer = useCurrentLayer(edits.history?.root ?? doc.id)
  const paint = (name: string) => aciColor(layer.colorOf(name), theme)
  const notes = useNotes()
  const layout = sheet.sheet ?? ''
  const ready = sheet.sheet !== undefined
  const editable = layout === 'Model' && shownSide === 'after'
  const selection = selectionOf(focus)
  const block = focus?.kind === 'block' ? focus.name : null
  const instances = useQuery({ ...queries.instances(sheet.detailsId, layout, block ?? ''), enabled: ready && block !== null })
  const picking = usePicking({ docId: sheet.shownDoc.id, sheet: layout, hidden: layers.hidden, onFocus: setFocus, notify })
  const editing = useEditing({ edits, settling: sheet.settling, notify })

  const clearSelection = useCallback(() => setFocus((now) => (now?.kind === 'entities' ? null : now)), [])
  const command = useCommand({
    selection,
    canEdit: (tool) => {
      const why =
        shownSide === 'before' ? t.edit.olderVersion
        : layout !== 'Model' ? t.edit.onlyModel
        : (tool === 'move' || tool === 'copy' || tool === 'erase') && selection.length > MAX_TARGETS ? t.errors.EDIT_TOO_MANY
        : null
      if (why) notify(why, { bad: true })
      return why === null
    },
    onEdit: (action) => {
      editing.change(action, selection)
      // The copies are finished with Enter, so the same objects can be copied again.
      if (action.op !== 'copy') clearSelection()
    },
    onDraw: (shapes) => editing.change({ op: 'add', layer: layer.name, shapes }, []),
    textHeight: usualHeight(sheet.info?.texts ?? [], sheet.drawing ? boxSize(sheet.drawing.bbox) : 0),
    onClear: clearSelection,
    onZoom: (scale) => (scale === 'all' ? viewer.current?.fit() : viewer.current?.zoomTo(scale)),
  })
  const snapping = aids.on.has('snap') && command.mode === 'point'
  const known = sheet.snap.data
  const added = known ? edits.addedSince(known.id) : null
  // Snap points of an older version still work when things were only added since. Those are drawn here, so they are known too.
  const usable = known && (added || known.id === sheet.snapId) ? known.geometry : undefined
  const fresh = useMemo(() => {
    const drawing = editing.pending.flatMap(({ action }) => (action.op === 'add' && !added?.includes(action) ? [action] : []))
    return snapOf([...(added ?? []), ...drawing, { layer: layer.name, shapes: command.shapes }])
  }, [added, editing.pending, command.shapes, layer.name])

  const save = useMutation({
    mutationFn: (job: () => Promise<string>) => job(),
    onSuccess: (name) => notify(t.common.saved(name)),
    onError: (error) => notify(errorText(error, t), { bad: true }),
  })
  const exportFile = (kind: ExportKind) =>
    save.mutate(kind === 'drawing' ? edits.save : () => api.export(doc.id, { kind, layout, notes: notes.written, includeAudit: false }))
  const saveChecked = () =>
    save.mutate(() => api.export(doc.id, { kind: 'notes-dwg', layout, notes: [], includeAudit: true }))

  const changeTab = (next: Tab) => {
    setTab(next)
    setFocus(null)
    setPanelOpen(true)
  }
  const changeSide = (next: Side) => {
    setSide(next)
    // The two versions are different files, so an object of one is not in the other.
    clearSelection()
  }
  const changeSheet = (name: string) => {
    sheet.setLayout(name)
    layers.showAll()
    command.stop()
    setFocus(null)
  }
  const lookAt = (next: Focus, box: Box) => {
    setFocus(next)
    viewer.current?.focus(box)
  }

  const travel = (go: () => void) => {
    command.stop()
    clearSelection()
    go()
  }
  const start = (tool: Parameters<typeof command.start>[0]) => () => {
    notes.close()
    viewer.current?.dropArea()
    // The first edit must stay on this sheet, even when the CLI would now pick another one.
    if (ready) sheet.setLayout(layout)
    command.start(tool)
  }
  const commands: Record<CommandId, () => void> = {
    line: start('line'),
    polyline: start('polyline'),
    rectangle: start('rectangle'),
    circle: start('circle'),
    arc: start('arc'),
    text: start('text'),
    move: start('move'),
    copy: start('copy'),
    erase: start('erase'),
    distance: start('distance'),
    note: start('note'),
    pan: start('pan'),
    zoom: start('zoom'),
    undo: () => command.undoPoint() || travel(editing.undo),
    redo: () => travel(editing.redo),
    save: () => (edits.edited ? exportFile('drawing') : notify(t.edit.nothingToSave)),
    open: actions.onOpen,
    grid: () => aids.toggle('grid'),
    gridSnap: () => aids.toggle('gridSnap'),
    ortho: () => aids.toggle('ortho'),
    help: () => setHelpOpen(true),
  }
  const line = useCommandLine({
    running: command.tool !== 'select',
    onRun: (id) => commands[id](),
    onAnswer: (text) => command.word(text) || (viewer.current?.typePoint(text) ?? false),
    onEnter: command.enter,
    onCancel: () => {
      // Like AutoCAD, Escape first puts away what is half done, and only then the selection.
      if (viewer.current?.dropArea()) return
      if (command.tool === 'select') setFocus(null)
      notes.close()
      command.stop()
    },
    onUnknown: (text, running) => notify(running ? t.commandLine.notAPoint(text) : t.commandLine.unknown(text), { bad: true }),
    onDelete: () => selection.length > 0 && commands.erase(),
    onSelectAll: () => sheet.drawing && picking.pickAll(sheet.drawing.bbox),
    onAid: aids.toggle,
  })

  const select = () => {
    notes.close()
    command.stop()
  }
  const history = {
    canUndo: edits.canUndo && !editing.busy,
    canRedo: edits.canRedo && !editing.busy,
    onUndo: () => line.run('undo'),
    onRedo: () => line.run('redo'),
  }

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
          paint={paint}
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
          unsaved={edits.unsaved}
          sheet={sheet.sheet}
          sheets={sheet.names}
          theme={theme}
          layersOpen={layersOpen}
          panelOpen={panelOpen}
          history={<HistoryButtons {...history} />}
          tabs={tabs()}
          search={ready && (
            <SearchBox
              docId={sheet.detailsId}
              layout={layout}
              layers={sheet.layers}
              blocks={sheet.blocks}
              onText={(hit) => {
                picking.pickHandle(hit.insert_handle_path?.[0] ?? hit.handle_hex)
                viewer.current?.focus(hit.bbox)
              }}
              onBlock={(name) => {
                changeTab('takeoff')
                setFocus({ kind: 'block', name })
              }}
              onLayer={layers.showOnly}
            />
          )}
          exportMenu={<ExportMenu edited={edits.edited} notes={notes.written.length} saving={save.isPending} onExport={exportFile} />}
          onOpen={actions.onOpen}
          onSheet={changeSheet}
          onTheme={actions.onTheme}
          onHelp={() => setHelpOpen(true)}
          onLayers={() => setLayersOpen(!layersOpen)}
          onPanel={() => setPanelOpen(!panelOpen)}
        />

        <div className="relative flex min-h-0 flex-1 max-lg:flex-col">
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <ToolStrip tool={command.tool} editable={editable} onSelect={select} onRun={line.run}>
              {editable && (
                <LayerMenu
                  layer={layer}
                  paint={paint}
                  onChange={(name) => {
                    layer.setName(name)
                    // What is drawn next must be visible.
                    if (layers.hidden.has(name)) layers.toggle(name)
                  }}
                />
              )}
            </ToolStrip>
            <main className="@container relative min-h-0 flex-1 overflow-hidden">
              {sheet.svg && sheet.drawing ? (
                <Viewer
                  key={layout}
                  ref={viewer}
                  drawing={sheet.drawing}
                  svg={sheet.svg}
                  hidden={layers.hidden}
                  mode={command.mode}
                  units={sheet.units}
                  marks={marksFor({
                    focus, tab, side: shownSide, diff: sheet.diff, issues: sheet.issues, instances: instances.data, issueSize: sheet.small,
                  })}
                  room={roomOf(focus)}
                  notes={notes}
                  selection={selection}
                  leaving={command.tool === 'move' && command.from !== null}
                  pending={editing.pending}
                  paint={paint}
                  writing={command.writing && { ...command.writing, color: paint(layer.name) }}
                  points={{
                    from: command.from,
                    to: command.to,
                    typed: line.typed,
                    aids: aids.on,
                    polarStep: aids.polarStep,
                    snap: snapping && usable ? [usable, fresh] : [],
                    carried: command.tool === 'move' || command.tool === 'copy' ? selection : undefined,
                    drawn: command.preview
                      ? {
                          preview: command.preview,
                          color: paint(layer.name),
                          ruler: command.tool === 'circle' || command.tool === 'arc' || command.tool === 'text',
                          boxed: command.tool === 'rectangle',
                        }
                      : undefined,
                    onPoint: command.point,
                  }}
                  onPickPoint={picking.pickPoint}
                  onPickArea={picking.pickArea}
                  onZoom={setZoom}
                  onRightClick={command.tool === 'select' ? undefined : command.enter}
                />
              ) : (
                <div className="grid size-full place-items-center bg-canvas">
                  {!sheet.error ? (
                    <Working title={t.viewer.drawingSheet} />
                  ) : edits.canUndo ? (
                    // For example, everything was erased.
                    <Problem error={sheet.error} action={t.commands.undo} onRetry={commands.undo} />
                  ) : (
                    <Problem error={sheet.error} onRetry={sheet.retry} />
                  )}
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
                ) : snapping && !usable ? (
                  <p role="status" className="floating rounded-md px-2.5 py-1.5 text-xs text-muted">
                    {sheet.snap.isError ? t.viewer.noSnap : t.viewer.gettingSnap}
                  </p>
                ) : (
                  focus?.kind === 'entities' && (
                    focus.entities.length === 1 ? (
                      <EntityCard entity={focus.entities[0]!} units={focus.units} onClose={clearSelection} />
                    ) : (
                      <GroupCard entities={focus.entities} units={focus.units} onClose={clearSelection} />
                    )
                  )
                )}
              </div>
              {/* The gaps let the pointer through to the drawing. */}
              <div className="pointer-events-none absolute inset-x-3 bottom-3 flex flex-col items-center gap-2 [&_.floating]:pointer-events-auto">
                {toast}
                <div className="flex w-full flex-wrap items-end justify-between gap-2 @min-[52rem]:grid @min-[52rem]:grid-cols-[1fr_auto_1fr]">
                  <div className="flex justify-start">
                    <ZoomBar zoom={zoom} onZoom={(factor) => viewer.current?.zoomBy(factor)} onFit={() => viewer.current?.fit()}>
                      <div className="md:hidden"><HistoryButtons {...history} /></div>
                    </ZoomBar>
                  </div>
                  <div className="flex min-w-0 justify-center @max-[52rem]:order-first @max-[52rem]:w-full @max-[52rem]:empty:hidden">
                    <CommandLine
                      name={command.tool === 'select' || command.tool === 'pan' ? null : t.commands[command.tool]}
                      prompt={
                        command.prompt === 'objects' ? t.prompts.objects(selection.length)
                        : command.prompt === 'textHeight' ? t.prompts.textHeight(`${command.offeredHeight}`)
                        : command.prompt && t.prompts[command.prompt]
                      }
                      options={command.options.map((id) => ({ keys: OPTION_KEYS[id][0]!, name: t.options[id] }))}
                      typed={line.typed}
                      offers={line.offers}
                      cursor={line.cursor}
                      canEnter={command.canEnter}
                      onRun={line.run}
                      onOption={line.answer}
                      onEnter={command.enter}
                      onCancel={() => {
                        line.clear()
                        command.stop()
                      }}
                    />
                  </div>
                  <div className="flex justify-end"><AidsBar aids={aids} /></div>
                </div>
              </div>
            </main>
          </div>

          <DetailsPanel open={panelOpen}>
            {tabs('mx-2 mt-2 shrink-0 lg:hidden')}
            <div key={tab} className="swap flex min-h-0 flex-1 flex-col">
              {!ready && !sheet.error && <Working title={t.start.reading} />}
              {ready && tab === 'takeoff' && (
                <TakeoffPanel
                  key={layout}
                  docId={sheet.detailsId}
                  layout={layout}
                  block={block}
                  room={focus?.kind === 'room' ? focus.room.id : null}
                  onBlock={(name) => setFocus(name ? { kind: 'block', name } : null)}
                  onRoom={(room) => (room ? lookAt({ kind: 'room', room }, room.bbox) : setFocus(null))}
                />
              )}
              {ready && tab === 'check' && (
                <CheckPanel
                  docId={sheet.detailsId}
                  layout={layout}
                  active={focus?.kind === 'issue' ? focus.issue.handle : null}
                  saving={save.isPending}
                  onIssue={(issue) => lookAt({ kind: 'issue', issue }, boxAround(issue, sheet.small * 6))}
                  onSave={saveChecked}
                />
              )}
              {ready && tab === 'compare' && (
                <ComparePanel
                  doc={{ ...doc, id: sheet.detailsId }}
                  before={before}
                  layout={layout}
                  side={side}
                  active={focus?.kind === 'change' ? changeKey(focus.change) : null}
                  opening={opening}
                  saving={save.isPending}
                  onChoose={actions.onOpenBefore}
                  onClear={() => {
                    changeSide('after')
                    setFocus(null)
                    actions.onClearBefore()
                  }}
                  onSide={changeSide}
                  onChange={(change) => {
                    if (change.status !== 'modified') changeSide(change.status === 'removed' ? 'before' : 'after')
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
