import { useCallback, useEffect, useEffectEvent, useMemo, useRef, useState, type ReactNode } from 'react'
import { flushSync } from 'react-dom'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { SlidersHorizontalIcon } from 'lucide-react'
import type { Box, Entity, ExportKind, HatchPattern, Settings } from '../../../shared/types'
import { inInches, type NewUnits } from '../../../shared/blankSheet'
import type { Messages } from '../../i18n/en'
import { useI18n } from '../../i18n/useI18n'
import { api, ApiError, errorText } from '../../lib/api'
import { boxAround, boxSize } from '../../../shared/box'
import { shortName, type CommandId } from '../../lib/commands'
import { aciColor, softenColor } from '../../lib/colors'
import { changeKey } from '../../lib/format'
import { queries } from '../../lib/queries'
import { canBinaryPick } from '../../lib/pickClient'
import { snapOf } from '../../lib/shapes'
import type { AddTool, Doc, Notify, Side, Tab, Theme } from '../../lib/types'
import { IconButton } from '../../ui/Buttons'
import { Segments } from '../../ui/Segments'
import { ErrorBoundary, Problem, Working } from '../../ui/Status'
import { AiMenu } from '../ask/AiMenu'
import { RestBar } from '../ask/RestBar'
import type { SigningIn } from '../ask/useSignIn'
import { CheckPanel } from '../check/CheckPanel'
import { CommandLine } from '../commands/CommandLine'
import { OPTION_KEYS } from '../commands/options'
import { isTiny, usualHeight } from '../../../shared/textHeight'
import { useCommand } from '../commands/useCommand'
import { useCommandLine } from '../commands/useCommandLine'
import { ComparePanel } from '../compare/ComparePanel'
import { HistoryButtons } from '../edit/HistoryButtons'
import { useEditing } from '../edit/useEditing'
import { isInRow } from '../edit/history'
import type { Edits } from '../edit/useHistory'
import { ExportMenu } from '../export/ExportMenu'
import { InfoPanel } from '../info/InfoPanel'
import { LayerMenu } from '../layers/LayerMenu'
import { LayersPanel } from '../layers/LayersPanel'
import { useCurrentLayer } from '../layers/useCurrentLayer'
import { withEmpty } from '../layers/withEmpty'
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
import { createZoomStore, useZoomValue, type ZoomStore } from '../viewer/canvas/useZoomStore'
import { ZoomBar } from '../viewer/ZoomBar'
import { useAids } from '../viewer/useAids'
import { Viewer, type ViewerHandle } from '../viewer/Viewer'
import { DetailsPanel } from './DetailsPanel'
import { Header } from './Header'
import { Sidebar } from './Sidebar'
import { useLines } from './useLines'
import { useProperties } from './useProperties'
import { isInUse, useShow } from './useShow'
import { useLayerVisibility } from './useLayerVisibility'
import { useSheet } from './useSheet'

/** Most drawings are opened without it, so it loads when the pointer comes to its bar. The browser loads it only once. */
const loadAsk = () => import('../ask/Ask')

type Props = {
  doc: Doc
  edits: Edits
  before: Doc | null
  theme: Theme
  opening: boolean
  signIn: SigningIn
  notify: Notify
  /** The message to show now, if any. */
  toast: ReactNode
  onTheme: () => void
  onOpen: () => void
  onNew: (units: NewUnits) => void
  onOpenBefore: () => void
  onClearBefore: () => void
}

const NONE: Entity[] = []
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
export function Workspace({ doc, edits, before, theme, opening, signIn, notify, toast, ...actions }: Props) {
  const queryClient = useQueryClient()
  const { t } = useI18n()
  const viewer = useRef<ViewerHandle>(null)
  const [tab, setTab] = useState<Tab>('takeoff')
  const [side, setSide] = useState<Side>('after')
  const zoomStore = useMemo(() => createZoomStore(100), [])
  const setZoom = zoomStore.set
  const [focus, setFocus] = useState<Focus | null>(null)
  const [layersOpen, setLayersOpen] = useState(isWide)
  const [helpOpen, setHelpOpen] = useState(false)
  const [panelOpen, setPanelOpen] = useState(isWide)
  /** The code of the chat, after the first click on its bar. From then on the chat stays, also behind another tab, so an answer can go on. */
  const [askCode, setAskCode] = useState<Awaited<ReturnType<typeof loadAsk>>>()
  /** The chat's bar on the drawing is in use. */
  const [askWide, setAskWide] = useState(false)
  const [askPanel, setAskPanel] = useState<HTMLElement | null>(null)
  /** Where the bar was at the first click. */
  const [askFirst, setAskFirst] = useState<DOMRect>()
  const barsRef = useRef<HTMLDivElement>(null)
  /** What to go back to when the chat closes. */
  const [beforeAsk, setBeforeAsk] = useState<{ tab: Tab; open: boolean }>({ tab: 'takeoff', open: true })
  /** The card for new objects. */
  const [newOpen, setNewOpen] = useState(false)

  const askShown = panelOpen && tab === 'ask'
  const sideOf = (tab: Tab) => tab === 'compare' && before ? side : 'after'
  const shownSide = sideOf(tab)
  const needAudit = (panelOpen && tab === 'check') || focus?.kind === 'issue'
  const [snapWantedKey, setSnapWantedKey] = useState<string | null>(null)
  const sheet = useSheet({
    doc,
    before,
    theme,
    showBefore: shownSide === 'before',
    needAudit,
    needSnapKey: snapWantedKey,
  })
  const layer = useCurrentLayer(edits.history?.root ?? doc.id)
  const allLayers = useMemo(() => withEmpty(sheet.layers, layer.choices), [sheet.layers, layer.choices])
  const layers = useLayerVisibility(allLayers)
  const paint = (name: string) => aciColor(layer.colorOf(name), theme)
  const notes = useNotes()
  const layout = sheet.sheet ?? ''
  const ready = sheet.sheet !== undefined
  const editable = layout === 'Model' && shownSide === 'after'
  const selection = selectionOf(focus)
  /** What a question can be about. An object of the older version can be another one in this version. */
  const asked = shownSide === 'after' ? selection : NONE
  const block = focus?.kind === 'block' ? focus.name : null
  const instances = useQuery({ ...queries.instances(sheet.detailsId, layout, block ?? ''), enabled: ready && block !== null })
  const pickIndex = useQuery({
    ...queries.pick(sheet.shownDoc.id, layout),
    enabled: ready && sheet.drawing !== undefined && canBinaryPick(),
  })
  const picking = usePicking({
    docId: sheet.shownDoc.id,
    sheet: layout,
    hidden: layers.hidden,
    pickScene: pickIndex.data ?? null,
    onPickSceneMiss: () => void queryClient.invalidateQueries({ queryKey: ['pick', sheet.shownDoc.id, layout] }),
    onFocus: setFocus,
    notify,
  })
  const editing = useEditing({ edits, settling: sheet.settling, notify })
  /** What goes on a layer must be visible there. */
  const showLayer = (name: string) => layers.hidden.has(name) && layers.toggle(name)

  const clearSelection = useCallback(() => setFocus((now) => (now?.kind === 'entities' ? null : now)), [setFocus])
  const { lines, gone, finder, added } = useLines({
    known: sheet.snap.data, before: shownSide === 'before' ? sheet.snapId : null, history: edits.history, pending: editing.pending, hidden: layers.hidden,
  })
  const properties = useProperties({
    docId: sheet.detailsId,
    layout,
    ready: sheet.drawing !== undefined,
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
  const textHeight = usualHeight(sheet.info?.texts ?? [], sheet.drawing ? boxSize(sheet.drawing.bbox) : 0, newLook.dimStyle.height, doc.isNew)
  /** Also forgets a click that is still being looked up, so nothing gets selected once the command is over. */
  const dropSelection = () => {
    picking.forget()
    clearSelection()
  }
  const command = useCommand({
    selection,
    picks: picking.status,
    finder,
    canEdit,
    onEdit: (edit) => {
      if (!edit.targets || edit.action.op === 'draw_order') lastChosen.current = (edit.targets ?? selection).map((entity) => entity.handle_hex)
      editing.change(edit, edit.targets ? NONE : selection)
      // The copies are finished with Enter, so the same objects can be copied again.
      if (edit.action.op !== 'copy') dropSelection()
    },
    onProblem: (problem) => notify(t.errors[problem], { bad: true }),
    onDraw: (shapes) => {
      showLayer(layer.name)
      editing.change({ action: { op: 'add', layer: layer.name, ...newLook.own, shapes } }, NONE)
    },
    textHeight,
    dimStyle: newLook.dimStyle,
    // The CLI scales a pattern in such a drawing by itself (`set_hatch_pattern` in properties.rs).
    patternUnit: (properties.inchPatterns ?? inInches(sheet.units)) ? 25.4 : 1,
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
  const subjects = useMemo(() => new Set(command.subjects?.map(({ handle_hex }) => handle_hex)), [command.subjects])
  const needsLines = command.mode === 'pick' || (command.mode === 'point' && (command.inside || aids.on.has('snap')))
  const sheetKey = `${sheet.shownDoc.id}\0${layout}`
  if (needsLines && snapWantedKey !== sheetKey) setSnapWantedKey(sheetKey)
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
    save.mutate(() => kind === 'drawing' || kind === 'dxf'
      ? edits.save(kind)
      : api.export(doc.id, { kind, layout, notes: notes.written, includeAudit: false }))
  const saveChecked = () =>
    save.mutate(() => api.export(doc.id, { kind: 'notes-dwg', layout, notes: [], includeAudit: true }))

  const leaveSide = () => {
    dropSelection()
    show.forget()
  }
  const changeTab = (next: Tab) => {
    if (sideOf(next) !== shownSide) leaveSide()
    setTab(next)
    if (next === 'ask' && tab !== 'ask') setBeforeAsk({ tab, open: panelOpen })
    // A question can be about the selected objects, but only about those in the version that it is sent with.
    setFocus((now) => (next === 'ask' && shownSide === 'after' && (now?.kind === 'entities' || show.isPointed) ? now : null))
    setPanelOpen(true)
  }
  const openAskBar = () => {
    if (askShown) {
      askPanel?.querySelector<HTMLElement>('textarea, [data-ask][role="group"]')?.focus()
      return
    }
    // It stays open while there is text in it.
    if (askWide) barsRef.current?.querySelector('textarea')?.focus()
    if (!askCode) setAskFirst(barsRef.current?.querySelector('[data-rest]')?.getBoundingClientRect())
    setAskWide(true)
    // Not `lazy`: React shows its replacement for a while, and the bar would stand still.
    if (!askCode) loadAsk().then(setAskCode, (error: unknown) => notify(errorText(error, t), { bad: true }))
  }
  const closeAsk = () => {
    if (sideOf(beforeAsk.tab) !== shownSide) leaveSide()
    setTab(beforeAsk.tab)
    setPanelOpen(beforeAsk.open)
  }
  const changeSide = (next: Side) => {
    setSide(next)
    if (next !== shownSide) leaveSide()
    else dropSelection()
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
  // After the drawing is there, so it is ready before the first letter of a question.
  useEffect(() => {
    if (ready) void loadAsk().catch(() => {})
  }, [ready])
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
    if (editable && (tool === 'drawOrder' || tool === 'hatch') && !sheet.drawing) return notify(t.errors.EDIT_WAIT)
    if (editable && sheet.drawing?.canOrder === false) {
      if (tool === 'drawOrder') return notify(t.errors.EDIT_NEEDS_DRAW_ORDER, { bad: true })
      if (tool === 'hatch') notify(t.edit.hatchOnTop)
    }
    command.start(tool)
  }
  const startSize = (tool: AddTool) => () => {
    start(tool)()
    const { name, height } = newLook.dimStyle
    // Many drawings only have a style for paper size, and the CLI cannot make a new one yet.
    if (editable && isTiny(height, textHeight)) notify(t.edit.smallSize(name, numberText(height)))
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
    drawOrder: start('drawOrder'),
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
    save: () => (edits.canSave ? exportFile('drawing') : notify(t.edit.nothingToSave)),
    open: actions.onOpen,
    // Without a question, so in the unit that the person works in now.
    newDrawing: () => actions.onNew(inInches(sheet.units) ? 'in' : 'mm'),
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
    onAsk: () => ready && openAskBar(),
  })

  const isWorking = command.tool !== 'select' && command.tool !== 'pan'
  const show = useShow({
    docId: doc.id,
    layout,
    ready: sheet.hasPicture,
    isOther: shownSide === 'before' || editing.pending.length > 0,
    isKnown: (id) => (edits.history ? isInRow(edits.history, id) : id === doc.id),
    isWorking,
    isBusy: () => isInUse({ isWorking, typed: line.typed, isDragging: viewer.current?.isBusy() === true, card: cardRef.current }),
    focus,
    hidden: layers.hidden,
    viewer,
    onFocus: setFocus,
    onSheet: changeSheet,
    onLayer: showLayer,
    notify,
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

  // A switch through either the tabs or the comparison buttons invalidates both selections.
  const lastSide = useRef(shownSide)
  const onSideSwitched = useEffectEvent(() => {
    dropSelection()
    if (command.tool === 'drawOrder') {
      command.stop()
      line.clear()
      viewer.current?.dropArea()
    }
  })
  useEffect(() => {
    if (lastSide.current !== shownSide) onSideSwitched()
    lastSide.current = shownSide
  }, [shownSide])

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
  const sharedLayer = useMemo(
    () => (editable && selection.length > 0 ? shared(properties.looks, 'layer') : undefined),
    [editable, selection.length, properties.looks],
  )
  const rows = editable && selection.length > 0 && (
    <PropertyRows {...choices} looks={properties.looks} loading={properties.loading} onSet={change} />
  )

  return (
    <div className="relative flex h-full bg-shell">
      <Sidebar open={layersOpen} foot={<AiMenu asRow signIn={signIn} enabled={ready} />} onCollapse={() => setLayersOpen(false)}>
        <ErrorBoundary resetKey={`${sheet.detailsId}:${layout}`}>
          <LayersPanel
            layers={allLayers}
            paint={paint}
            hidden={layers.hidden}
            onToggle={layers.toggle}
            onShowAll={layers.showAll}
            onHideAll={layers.hideAll}
          />
        </ErrorBoundary>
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
              layers={allLayers}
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
          ai={<AiMenu signIn={signIn} enabled={ready} />}
          exportMenu={<ExportMenu edited={edits.canSave} isNew={doc.isNew} notes={notes.written.length} saving={save.isPending} onExport={exportFile} />}
          onOpen={actions.onOpen}
          onNew={actions.onNew}
          onSheet={changeSheet}
          onTheme={actions.onTheme}
          onHelp={() => setHelpOpen(true)}
          onLayers={() => setLayersOpen(!layersOpen)}
          onPanel={() => setPanelOpen(!panelOpen)}
        />

        <div className="relative flex min-h-0 flex-1 max-lg:flex-col">
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <ToolStrip tool={command.tool} editable={editable} canOrder={sheet.drawing?.canOrder === true} onSelect={select} onRun={line.run}>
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
                    value={selection.length > 0 ? sharedLayer : layer.name}
                    choices={choices.layers}
                    paint={paint}
                    onChange={(name) => (selection.length > 0 ? change({ layer: name }) : setLayer(name))}
                  />
                </div>
              )}
            </ToolStrip>
            <main className="@container relative min-h-0 flex-1 overflow-hidden">
              {sheet.hasPicture && sheet.drawing && !sheet.workerFailed ? (
                <Viewer
                  key={layout}
                  ref={viewer}
                  drawing={sheet.drawing}
                  svg={sheet.svg}
                  rawSvg={sheet.rawSvg}
                  drawBin={sheet.drawBin}
                  theme={theme}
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
                  onPickPoint={(at, reach, press) => picking.pickPoint(at, reach, press, subjects)}
                  onPickArea={picking.pickArea}
                  onZoomArea={command.zoomTo}
                  onDoubleClick={() => (properties.text || properties.fields.length > 0) && editText()}
                  onZoom={setZoom}
                  onRightClick={command.tool === 'select' ? undefined : command.enter}
                  onRenderError={sheet.onRenderError}
                />
              ) : (
                <div className="grid size-full place-items-center bg-canvas">
                  {!sheet.error ? (
                    <Working title={t.viewer.drawingSheet} />
                  ) : layout !== 'Model' && sheet.error instanceof ApiError && sheet.error.code === 'EMPTY_DRAWING' ? (
                    // A new drawing has a sheet like this, and trying again would not fill it.
                    <Problem error={sheet.error} action={t.viewer.toModel} onRetry={() => changeSheet('Model')} />
                  ) : edits.canUndo && layout === 'Model' ? (
                    // The last change may be the reason. On another sheet, nobody would see what Undo takes back.
                    <Problem error={sheet.error} action={t.commands.undo} onRetry={commands.undo} />
                  ) : (
                    <Problem error={sheet.error} onRetry={sheet.retry} />
                  )}
                </div>
              )}

              {/* On a small screen with the chat open, the card of what the AI selected would cover the place that it shows. */}
              <div ref={cardRef} className={`pointer-events-none absolute inset-x-3 top-3 z-10 flex justify-start *:pointer-events-auto ${show.isPointed && askShown && !notes.open ? 'max-lg:hidden' : ''}`}>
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
                {/* Above the two bars below. The chat's bar goes down between them when there is room, and grows from there. */}
                <div
                  ref={barsRef}
                  className="flex w-full flex-col items-center gap-2 transition-[margin] duration-300 ease-fluid motion-reduce:transition-none @min-[60rem]:has-data-bar:-mb-[calc(var(--control)+1rem)]"
                >
                  {sheet.drawing?.unseen && <p role="status" className="floating rise max-w-lg rounded-[10px] px-3 py-2 text-xs text-ink">{t.viewer.unseen}</p>}
                  {toast}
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
                  {ready && (askCode ? (
                    <askCode.default
                      about={{ docId: doc.id, layout, selected: asked.map((entity) => entity.handle_hex), isPointed: show.isPointed }}
                      changing={editing.pending.length > 0}
                      inPanel={askShown && askPanel !== null}
                      panel={askPanel}
                      wide={askWide}
                      first={askFirst}
                      signIn={signIn}
                      onWide={setAskWide}
                      onOpen={() => changeTab('ask')}
                      onClose={closeAsk}
                      onStart={show.start}
                      onFollow={show.follow}
                      onShow={show.goTo}
                      onProblem={(error) => notify(errorText(error, t), { bad: true })}
                    />
                  ) : <RestBar selected={asked.length} onOpen={openAskBar} />)}
                </div>
                <div className="flex w-full flex-wrap items-end justify-between gap-2">
                  <div className="flex justify-start">
                    <ConnectedZoomBar store={zoomStore} onZoom={(factor) => viewer.current?.zoomBy(factor)} onFit={() => viewer.current?.fit()}>
                      <div className="md:hidden"><HistoryButtons {...history} /></div>
                    </ConnectedZoomBar>
                  </div>
                  <div className="flex justify-end"><AidsBar aids={aids} /></div>
                </div>
              </div>
            </main>
          </div>

          <DetailsPanel open={panelOpen}>
            {tab !== 'ask' && tabs('mx-2 mt-2 shrink-0 lg:hidden')}
            <div ref={setAskPanel} className={tab === 'ask' && ready ? 'swap flex min-h-0 flex-1 flex-col' : 'hidden'} />
            <div key={tab} className={tab === 'ask' && ready ? 'hidden' : 'swap flex min-h-0 flex-1 flex-col'}>
              <ErrorBoundary resetKey={`${sheet.detailsId}:${layout}:${tab}`}>
                {!ready && !sheet.error && <Working title={t.start.reading} />}
                {ready && tab === 'takeoff' && (
                  <TakeoffPanel
                    key={layout}
                    docId={sheet.detailsId}
                    layout={layout}
                    ready={sheet.drawing !== undefined}
                    fast={sheet.megaSheet}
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
                {ready && tab === 'info' && <InfoPanel docId={sheet.detailsId} layout={layout} summary={sheet.info} />}
              </ErrorBoundary>
            </div>
          </DetailsPanel>
        </div>
      </div>
      {helpOpen && <ShortcutsDialog onClose={() => setHelpOpen(false)} />}
    </div>
  )
}

function ConnectedZoomBar({ store, onZoom, onFit, children }: {
  store: ZoomStore
  onZoom: (factor: number) => void
  onFit: () => void
  children?: ReactNode
}) {
  const zoom = useZoomValue(store)
  return <ZoomBar zoom={zoom} onZoom={onZoom} onFit={onFit}>{children}</ZoomBar>
}
