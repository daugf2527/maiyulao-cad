import { useCallback, useEffect, useEffectEvent, useMemo, useRef, useState, type ReactNode } from 'react'
import { flushSync } from 'react-dom'
import { useMutation, useQuery } from '@tanstack/react-query'
import { SlidersHorizontalIcon } from 'lucide-react'
import type { Box, Entity, ExportKind, HatchPattern, Settings } from '../../../shared/types'
import type { Messages } from '../../i18n/en'
import { useI18n } from '../../i18n/useI18n'
import { api, errorText } from '../../lib/api'
import { boxAround, boxSize } from '../../../shared/box'
import { shortName, type CommandId } from '../../lib/commands'
import { aciColor, softenColor } from '../../lib/colors'
import { changeKey } from '../../lib/format'
import { queries } from '../../lib/queries'
import { snapOf } from '../../lib/shapes'
import type { AddTool, Doc, Notify, Side, Tab, Theme, Units } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'
import { Segments } from '../../ui/Segments'
import { Problem, Working } from '../../ui/Status'
import { CheckPanel } from '../check/CheckPanel'
import { CommandLine } from '../commands/CommandLine'
import { OPTION_KEYS } from '../commands/options'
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
import { BlockTexts } from '../properties/BlockTexts'
import { BY_LAYER, shared, type Look } from '../properties/look'
import { NewLookCard } from '../properties/NewLookCard'
import { PropertyRows } from '../properties/PropertyRows'
import { TextField } from '../properties/TextField'
import { useNewLook } from '../properties/useNewLook'
import { SearchBox } from '../search/SearchBox'
import { ShortcutsDialog } from '../shortcuts/ShortcutsDialog'
import { TakeoffPanel } from '../takeoff/TakeoffPanel'
import { AidsBar } from '../viewer/AidsBar'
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
import { useLines } from './useLines'
import { useProperties } from './useProperties'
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

const NONE: Entity[] = []
/** Text this many times smaller than the other text in a drawing is hard to see. */
const MUCH_SMALLER = 4
/** The CLI takes such a drawing for one in inches when it scales a pattern (`pattern` in properties.rs). */
const inInches = (units?: Units) => units?.name === 'inches' || units?.name === 'feet'
const isWide = () => window.matchMedia('(min-width: 1024px)').matches

/** Without the last digits, which are only rounding. */
const numberText = (value: number) => `${Number(value.toPrecision(10))}`
/** Some prompts mention what is in use, such as the radius or the pattern. */
function promptText({ prompts, options }: Messages, id: Exclude<keyof Messages['prompts'], 'objects'>, values: (number | HatchPattern)[]): string {
  const prompt = prompts[id]
  const [first = '', second = ''] = values.map((value) => (typeof value === 'number' ? numberText(value) : options[value]))
  return typeof prompt === 'string' ? prompt : prompt(first, second)
}

/** One open drawing. It joins the viewer and the panels; the work itself is in their own folders. */
export function Workspace({ doc, edits, before, theme, opening, notify, toast, ...actions }: Props) {
  const { t } = useI18n()
  const viewer = useRef<ViewerHandle>(null)
  const [tab, setTab] = useState<Tab>('takeoff')
  const [side, setSide] = useState<Side>('after')
  const [zoom, setZoom] = useState(100)
  const [focus, setFocus] = useState<Focus | null>(null)
  const [layersOpen, setLayersOpen] = useState(isWide)
  const [helpOpen, setHelpOpen] = useState(false)
  const [panelOpen, setPanelOpen] = useState(isWide)
  /** The card for new objects. */
  const [newOpen, setNewOpen] = useState(false)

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
  const { lines, gone, finder, added } = useLines({
    known: sheet.snap.data, before: shownSide === 'before' ? sheet.snapId : null, history: edits.history, pending: editing.pending, hidden: layers.hidden,
  })
  const properties = useProperties({
    docId: sheet.detailsId,
    // The temporary DXF can be large. Wait for the render to release its space first.
    ready: sheet.drawing !== undefined && sheet.snap.data !== undefined,
    selection: editable ? selection : NONE, history: edits.history, pending: editing.pending,
  })
  const newLook = useNewLook({ layer: layer.name, dimStyles: properties.dimStyles, dimStyle: properties.dimStyle })
  const aids = useAids(properties.showWeights)
  const cardRef = useRef<HTMLDivElement>(null)
  /** The objects of the last change, for Previous at “Select objects”. */
  const lastChosen = useRef<string[]>([])
  const selectAll = () => sheet.drawing && picking.pickAll(sheet.drawing.bbox)
  const canEdit = () => {
    const why = shownSide === 'before' ? t.edit.olderVersion : layout === 'Model' ? null : t.edit.onlyModel
    if (why) notify(why, { bad: true })
    return why === null
  }
  const textHeight = usualHeight(sheet.info?.texts ?? [], sheet.drawing ? boxSize(sheet.drawing.bbox) : 0)
  /** Also forgets a click that is still being looked up, so nothing gets selected once the command is over. */
  const dropSelection = () => {
    picking.forget()
    clearSelection()
  }
  const command = useCommand({
    selection,
    finder,
    canEdit,
    onEdit: (edit) => {
      if (!edit.targets) lastChosen.current = selection.map((entity) => entity.handle_hex)
      editing.change(edit, edit.targets ? NONE : selection)
      // The copies are finished with Enter, so the same objects can be copied again.
      if (edit.action.op !== 'copy') dropSelection()
    },
    onProblem: (problem) => notify(t.errors[problem], { bad: true }),
    onDraw: (shapes) => editing.change({ action: { op: 'add', layer: layer.name, ...newLook.own, shapes } }, NONE),
    textHeight,
    dimStyle: newLook.dimStyle,
    patternUnit: inInches(sheet.units) ? 25.4 : 1,
    onClear: clearSelection,
    onDrop: dropSelection,
    onZoom: (to) => {
      viewer.current?.dropArea()
      if (to === 'all') viewer.current?.fit()
      else if (to === 'previous') viewer.current?.previous()
      else if (typeof to === 'number') viewer.current?.zoomTo(to)
      else viewer.current?.zoomInto(to)
    },
    onUndo: editing.undo,
    onSelectAll: selectAll,
    onSelectPrevious: async () => {
      const found = lastChosen.current.length > 0 && (await picking.pickHandles(lastChosen.current))
      if (!found) notify(t.edit.noPrevious)
    },
  })
  const needsLines = command.mode === 'pick' || (command.mode === 'point' && (command.inside || aids.on.has('snap')))
  const fresh = useMemo(() => {
    const drawing = editing.pending.flatMap(({ edit: { action } }) => (action.op === 'add' && !added.includes(action) ? [action] : []))
    return snapOf([...added, ...drawing, { layer: layer.name, shapes: command.shapes }])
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
    command.forgetMeasured()
    setFocus(null)
  }
  const lookAt = (next: Focus, box: Box) => {
    setFocus(next)
    viewer.current?.focus(box)
  }

  /** Texts with new words. The frame around them has another size once the new picture is there. */
  const rewritten = useRef<string[]>([])
  const refreshFrames = useEffectEvent(() => {
    if (rewritten.current.length === 0) return
    // Without an answer the old frame stays, which is no reason for a message.
    picking.refresh(rewritten.current).catch(() => {})
    rewritten.current = []
  })
  useEffect(() => refreshFrames(), [sheet.detailsId])
  /** What goes on a layer must be visible there. */
  const showLayer = (name: string) => layers.hidden.has(name) && layers.toggle(name)
  const change = (settings: Settings) => {
    const targets = properties.changedBy(settings)
    if (targets.length === 0) return
    if (settings.layer !== undefined) showLayer(settings.layer)
    lastChosen.current = targets.map((entity) => entity.handle_hex)
    if (settings.value !== undefined || settings.attributes) rewritten.current = lastChosen.current
    sheet.setLayout(layout)
    editing.change({ action: { op: 'set', ...settings }, targets }, NONE)
  }
  const colorOf = (look: Look) =>
    typeof look.color === 'string'
      ? softenColor(look.color, theme)
      : look.color ? aciColor(look.color === BY_LAYER.color ? layer.colorOf(look.layer) : look.color, theme) : 'var(--muted)'
  const newColor = colorOf(newLook.look)
  /** Puts the keyboard in the card. Returns false when that part is not there. */
  const goToCard = (part: string) => {
    const target = cardRef.current?.querySelector<HTMLElement>(part)
    target?.focus()
    return target != null
  }
  const editText = () => {
    if (canEdit() && !goToCard('textarea')) notify(t.edit.selectText)
  }
  const openProperties = () => {
    if (!canEdit()) return
    // The card must be on the page before it can take the keyboard.
    if (selection.length === 0) flushSync(() => setNewOpen(true))
    goToCard('[aria-haspopup]')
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
  const startSize = (tool: AddTool) => () => {
    start(tool)()
    const { name, height } = newLook.dimStyle
    // Many drawings only have a style for paper size, and the CLI cannot make a new one yet.
    if (editable && height * MUCH_SMALLER < textHeight) notify(t.edit.smallSize(name, numberText(height)))
  }
  const commands: Record<CommandId, () => void> = {
    line: start('line'),
    polyline: start('polyline'),
    rectangle: start('rectangle'),
    circle: start('circle'),
    arc: start('arc'),
    ellipse: start('ellipse'),
    hatch: start('hatch'),
    text: start('text'),
    dimension: startSize('dimension'),
    dimLinear: startSize('dimLinear'),
    dimAligned: startSize('dimAligned'),
    dimRadius: startSize('dimRadius'),
    dimDiameter: startSize('dimDiameter'),
    dimAngular: startSize('dimAngular'),
    leader: start('leader'),
    mtext: start('mtext'),
    move: start('move'),
    copy: start('copy'),
    rotate: start('rotate'),
    scale: start('scale'),
    mirror: start('mirror'),
    offset: start('offset'),
    trim: start('trim'),
    extend: start('extend'),
    break: start('break'),
    join: start('join'),
    fillet: start('fillet'),
    chamfer: start('chamfer'),
    array: start('array'),
    erase: start('erase'),
    distance: start('distance'),
    note: start('note'),
    pan: start('pan'),
    zoom: start('zoom'),
    // TRIM and the like go on, so one wrong click does not end them.
    undo: () => command.undoStep() || travel(editing.undo),
    redo: () => travel(editing.redo),
    save: () => (edits.edited ? exportFile('drawing') : notify(t.edit.nothingToSave)),
    open: actions.onOpen,
    grid: () => aids.toggle('grid'),
    gridSnap: () => aids.toggle('gridSnap'),
    ortho: () => aids.toggle('ortho'),
    lineWeights: () => aids.toggle('lineWeights'),
    properties: openProperties,
    textEdit: editText,
    help: () => setHelpOpen(true),
  }
  const line = useCommandLine({
    running: command.tool !== 'select',
    silent: command.tool === 'pan' || command.tool === 'note',
    onRun: (id) => commands[id](),
    onAnswer: (text) => command.word(text) || (viewer.current?.typePoint(text) ?? false),
    onEnter: command.enter,
    onCancel: () => {
      // Like AutoCAD, Escape first puts away what is half done, and only then the selection.
      if (viewer.current?.dropArea()) return
      if (command.tool === 'select') {
        setFocus(null)
        setNewOpen(false)
      }
      notes.close()
      command.stop()
    },
    onUnknown: (text, why) => notify(t.commandLine.wrong[why](text), { bad: true }),
    onDelete: () => selection.length > 0 && commands.erase(),
    onSelectAll: () => command.mode === 'select' && selectAll(),
    onAid: aids.toggle,
  })

  const select = () => {
    notes.close()
    command.stop()
  }
  const history = {
    canUndo: editing.canUndo,
    canRedo: editing.canRedo,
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

  const setLayer = (name: string) => {
    layer.setName(name)
    showLayer(name)
  }
  const choices = {
    layers: layer.choices.map(({ name }) => name), lineTypes: properties.lineTypes, theme, paint, paintLook: colorOf,
  }
  const rows = editable && selection.length > 0 && (
    <PropertyRows {...choices} looks={properties.looks} loading={properties.loading} onSet={change} />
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
                void picking.pickHandles([hit.insert_handle_path?.[0] ?? hit.handle_hex])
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
                <div className="flex items-center gap-1">
                  <IconButton
                    label={selection.length > 0 ? t.commands.properties : t.properties.forNew}
                    typed={shortName('properties')}
                    aria-pressed={newOpen && selection.length === 0}
                    onClick={() => (newOpen && selection.length === 0 ? setNewOpen(false) : line.run('properties'))}
                  >
                    {/* Orange while new objects do not simply follow their layer, so nobody is surprised by it. */}
                    <SlidersHorizontalIcon className={`size-3.5 ${Object.keys(newLook.own).length > 0 ? 'text-accent-ink' : ''}`} />
                  </IconButton>
                  {/* As in AutoCAD, it shows and changes the layer of the selected objects when there are any. */}
                  <LayerMenu
                    label={selection.length > 0 ? t.layers.ofSelection : t.layers.current(layer.name)}
                    value={selection.length > 0 ? shared(properties.looks, 'layer') : layer.name}
                    choices={choices.layers}
                    paint={paint}
                    onChange={(name) => (selection.length > 0 ? change({ layer: name }) : setLayer(name))}
                  />
                </div>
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
                  leaving={command.lifting}
                  pending={editing.pending}
                  paint={({ layer: on, color = BY_LAYER.color }) => colorOf({ ...newLook.look, layer: on, color })}
                  dimStyles={properties.dimStyles}
                  writing={command.writing && { ...command.writing, color: newColor, onRefused: (why) => notify(t.edit.refused[why], { bad: true }) }}
                  points={{
                    from: command.from,
                    typed: line.typed,
                    aids: aids.on,
                    polarStep: aids.polarStep,
                    snap: aids.on.has('snap') && lines ? [lines, fresh] : [],
                    gone,
                    changed: command.changed ? { preview: command.changed, entities: selection } : undefined,
                    drawn: command.drawn
                      ? {
                          preview: command.drawn,
                          color: newColor,
                          ruler: command.ruler,
                        }
                      : undefined,
                    boxed: command.boxed,
                    inside: command.inside,
                    onPoint: command.point,
                  }}
                  picks={{
                    finder,
                    preview: command.changedBy,
                    fence: command.fence,
                    onPick: command.pick,
                    onMiss: (why) => notify(why === 'changing' ? t.edit.stillChanging : t.edit.noLine),
                  }}
                  picked={command.picked}
                  measured={command.measured}
                  onPickPoint={picking.pickPoint}
                  onPickArea={picking.pickArea}
                  onZoomArea={command.zoomTo}
                  onDoubleClick={() => (properties.text || properties.fields.length > 0) && editText()}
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

              <div ref={cardRef} className="pointer-events-none absolute inset-x-3 top-3 z-10 flex justify-start *:pointer-events-auto">
                {notes.open ? (
                  <NoteCard
                    key={notes.open.id}
                    note={notes.open}
                    number={notes.notes.indexOf(notes.open) + 1}
                    onText={(text) => notes.write(notes.open!.id, text)}
                    onDelete={() => notes.remove(notes.open!.id)}
                    onClose={notes.close}
                  />
                ) : needsLines && !lines ? (
                  <p role="status" className="floating rounded-md px-2.5 py-1.5 text-xs text-muted">
                    {sheet.snap.isError ? t.viewer.noLines : t.viewer.gettingLines}
                  </p>
                ) : focus?.kind === 'entities' ? (
                  focus.entities.length === 1 ? (
                    <EntityCard
                      entity={focus.entities[0]!}
                      text={
                        properties.text ? <TextField key={properties.text.handle} {...properties.text} onChange={(value) => change({ value })} />
                        : properties.fields.length > 0 && (
                          <BlockTexts key={focus.entities[0]!.handle_hex} fields={properties.fields} onChange={(tag, value) => change({ attributes: { [tag]: value } })} />
                        )
                      }
                      rows={rows}
                      units={focus.units}
                      onClose={clearSelection}
                    />
                  ) : (
                    <GroupCard entities={focus.entities} rows={rows} units={focus.units} onClose={clearSelection} />
                  )
                ) : (
                  newOpen && editable && (
                    <NewLookCard
                      {...choices}
                      look={newLook}
                      dimStyles={properties.dimStyles}
                      onSet={(settings) => (settings.layer === undefined ? newLook.set(settings) : setLayer(settings.layer))}
                      onClose={() => setNewOpen(false)}
                    />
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
                      prompt={command.prompt === 'objects' ? t.prompts.objects(selection.length) : command.prompt && promptText(t, command.prompt, command.values)}
                      options={command.options.map((id) => ({ keys: OPTION_KEYS[id][0]!, name: t.options[id], isOffer: id === command.offer }))}
                      typed={line.typed}
                      offers={line.offers}
                      cursor={line.cursor}
                      enter={typeof command.offer === 'number' ? t.commandLine.use(numberText(command.offer)) : command.canFinish ? t.common.done : null}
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
