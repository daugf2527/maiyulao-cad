import type { ChatEvent, Drawn } from '../../../shared/chat.ts'
import { CliError, parseJson, type Json } from '../../cli/run.ts'
import { askOnce, type StoredDoc } from '../../documents/store.ts'
import { layerTable } from '../../drawing/layerTable.ts'
import { propertiesOf } from '../../drawing/properties.ts'
import { textHeightIn } from '../../drawing/textHeight.ts'
import type { Tool } from '../toolDoor.ts'
import { MAX_CODE, problemIn, shortTitle, type Begin, type Person } from '../tools.ts'
import { Draft, type Refusal } from './draft.ts'
import { convert } from './spec.ts'
import { MAX_STEPS, type Known } from './steps.ts'
import { DRAW, DRAW_INPUT } from './words.ts'

/** The AI learns from a few of them what is wrong. */
const MAX_REASONS = 20
/** A reason can have a name from the script in it, of any length. */
const MAX_REASON = 300
/** The person reads their names in one line of the chat. */
const MAX_NAMES = 3

/** An input that the AI writes, and the step on the page that began with its title. */
type Use = { text: string; end?: ReturnType<Begin> }

/** What the AI wrote, so it can be anything. */
const nameOf = (step: unknown): NonNullable<Drawn['names']> => {
  const { type, layer } = (step ?? {}) as Json
  return typeof type === 'string' ? [{ type: shortTitle(type), ...(typeof layer === 'string' && { layer: shortTitle(layer) }) }] : []
}

/** The AI pays for every word it reads, so the same reason comes once, and never with all the points of an object. */
function reasonsOf(refused: Refusal[]): Json[] {
  const found = new Map<string, { objects: number; type?: string; layer?: string; why: string }>()
  for (const { step, why } of refused) {
    const one = { ...nameOf(step)[0], why: why.length > MAX_REASON ? `${why.slice(0, MAX_REASON)}…` : why }
    const key = JSON.stringify(one)
    const known = found.get(key)
    if (known) known.objects += 1
    else if (found.size < MAX_REASONS) found.set(key, { objects: 1, ...one })
  }
  return [...found.values()]
}

/** The title is the first thing in the input, so it is there long before the script. */
function titleIn(text: string): string {
  const found = /^\s*\{\s*"title"\s*:\s*("(?:[^"\\]|\\.)*")/.exec(text)
  return found ? shortTitle(parseJson(`{"title":${found[1]}}`)?.title) : ''
}

/** The units that `cad.Drawing` takes, by their length in metres. It refuses every other word. */
const UNITS: Record<number, string> = { 0.001: 'mm', 0.01: 'cm', 1: 'm', 0.0254: 'in', 0.3048: 'ft' }

/** For a script that saves. */
const NOT_SAVED = 'Nothing was saved. The objects are in the draft, and only the Keep of the person puts them into the drawing.'

/**
 * `autoLayoutLabels()` moves what is drawn to the native session, and `toSpec` then has nothing to give. It also draws on layers
 * that the draft cannot make. So it says at once why, and does not look like a script with too many objects.
 */
const NO_LABELS = 'd.autoLayoutLabels() cannot be used here. Place each name yourself with d.text or d.mtext.'

/** File-writing top-level CAD APIs cannot feed the staged draft; `scripts.ts` still isolates the workspace copy. */
const NO_FILE_WRITE = 'File-writing CAD APIs cannot be used in draw scripts. Draw on d instead.'
const BLOCKED_CAD_APIS = ['create', 'annotate', 'edit', 'importPdf', 'render', 'exportXlsx', 'createHistory', 'openHistory'] as const

/**
 * The script that runs for `draw`. Its first line starts with our own words, so the lines of the AI keep their numbers.
 * The code is in a function of its own: a `return` in it ends the drawing and not the answer. A CLI without `toSpec` says so.
 * Many scripts end with `d.save`, and after a real one `toSpec` has nothing left to give. So it writes nothing, and says so.
 * Both instance and prototype `save` / `autoLayoutLabels` are intercepted (and restored in `finally`), and file-writing `cad.*`
 * APIs plus direct and `globalThis.require` are denied so draw scripts cannot bypass the draft hook.
 * Without `save` and `autoLayoutLabels`, only too many objects can stop `toSpec` (`COACH_SPEC_STREAMED` in cad_stdlib.js).
 */
export const scriptFor = (code: string, units: string | undefined) =>
  `if (typeof cad.Drawing?.prototype?.toSpec !== 'function') return null; const __proto = cad.Drawing.prototype; const __dProtoSave = __proto.save; const __dProtoLabels = __proto.autoLayoutLabels; const __dProto = (v) => { const p = Object.getPrototypeOf(v); return p && p !== Object.prototype && p !== __proto ? p : null; }; const d = new cad.Drawing(${JSON.stringify({ units })}); const __ownProto = __dProto(d); const __ownProtoSave = __ownProto?.save; const __ownProtoLabels = __ownProto?.autoLayoutLabels; const __toSpec = d.toSpec; let wasSaved = false; const __noSave = () => { wasSaved = true; return { ok: false, saved: false, message: ${JSON.stringify(NOT_SAVED)} } }; const __noLabels = () => { throw new Error(${JSON.stringify(NO_LABELS)}) }; const __noWrite = () => { throw new Error(${JSON.stringify(NO_FILE_WRITE)}) }; const __blocked = ${JSON.stringify(BLOCKED_CAD_APIS)}; const __savedCad = __blocked.filter((k) => typeof cad[k] === 'function').map((k) => [k, cad[k]]); const __gt = globalThis; const __hasReq = Object.prototype.hasOwnProperty.call(__gt, 'require'); const __savedReq = __hasReq ? __gt.require : undefined; __proto.save = __noSave; __proto.autoLayoutLabels = __noLabels; if (__ownProto) { __ownProto.save = __noSave; __ownProto.autoLayoutLabels = __noLabels; } for (const [k] of __savedCad) cad[k] = __noWrite; __gt.require = __noWrite; d.save = __noSave; d.autoLayoutLabels = __noLabels; try { ;((require) => { ${code}\n})(__noWrite); } finally { if (__hasReq) __gt.require = __savedReq; else delete __gt.require; __proto.save = __dProtoSave; __proto.autoLayoutLabels = __dProtoLabels; if (__ownProto) { __ownProto.save = __ownProtoSave; __ownProto.autoLayoutLabels = __ownProtoLabels; } for (const [k, fn] of __savedCad) cad[k] = fn; } return Object.assign(__toSpec.call(d), { wasSaved })`

async function knownIn(doc: StoredDoc, signal: AbortSignal): Promise<Known> {
  const sheet = ['--layout=Model', '--no-rotate']
  const [layers, { dimStyles, dimStyle }, inspect, measure] = await Promise.all([
    layerTable(doc, signal),
    // Without them, everything but a dimension can be drawn.
    propertiesOf(doc, signal).catch(() => {
      signal.throwIfAborted()
      return { dimStyles: [], dimStyle: '' }
    }),
    askOnce(doc, ['inspect', doc.file, ...sheet], signal).then((answer) => answer.inspect as Json),
    askOnce(doc, ['measure', doc.file, ...sheet], signal),
  ])
  const metres = (measure.units as Json | undefined)?.to_meters
  return { layers, dimStyles, dimStyle, textHeight: textHeightIn(inspect, doc.family.isNew, { dimStyles, dimStyle }), unit: typeof metres === 'number' ? UNITS[metres] : undefined }
}

/** Why a script did not work, in words for the AI. */
export function failure(answer: Json): CliError {
  const { code, text, detail } = problemIn(answer)
  // From this many objects on, the CLI keeps them itself (`__DRAWING_CHUNK_SIZE` in cad_stdlib.js), so the number comes from its error.
  const most = (detail as Json | undefined)?.chunk_size
  if (code === 'COACH_SPEC_STREAMED' && typeof most === 'number' && most > 1) {
    return new CliError('SCRIPT', `The script made ${most} objects or more, and one script can give at most ${most - 1}, so nothing of it was drawn. Draw fewer in one script: at most ${MAX_STEPS} for one request.`)
  }
  return new CliError('SCRIPT', `${text || 'The script did not work.'}\nNothing of this script was drawn.`)
}

/** The tool `draw` for one answer, and the draft that it fills. */
export function drawingFor(doc: StoredDoc, layout: string, begin: Begin, send: (event: ChatEvent) => void, runScript: (code: string) => Promise<Json>, allowMore: Person['allowMore'], signal: AbortSignal) {
  let draft: Draft | undefined
  let loading: Promise<Known> | undefined
  let isOver = false
  let saidNo = false
  const load = () => (loading ??= knownIn(doc, signal))
  /** What the AI writes, by its own name for it. It leaves when the tool runs. */
  const uses = new Map<string, Use>()
  const beginFor = (use: Use, title: string) => (use.end ??= begin({ tool: 'draw', ...(title && { title }) }))

  /** An input that was cut off never runs, and the AI writes it again. */
  const dropCut = () => {
    for (const [id, { text, end }] of uses) {
      if (parseJson(text)) continue
      uses.delete(id)
      end?.(true)
    }
  }

  const goOn = () => {
    signal.throwIfAborted()
    if (isOver) throw new CliError('STOPPED', 'The answer was stopped.')
  }

  /** Only the yes on the card of the page counts, never words that the AI or the person wrote. */
  const askForMore = async (one: Draft, gone: AbortSignal) => {
    saidNo ||= !(await allowMore(one.size, gone))
    goOn()
    if (saidNo) throw new CliError('DRAW_ENOUGH', 'The person does not want more objects for this request, so nothing of this script was drawn. Do not draw again, and say what is missing.')
    one.makeRoom()
  }

  const runNext = async (input: Json, gone: AbortSignal): Promise<string> => {
    const title = shortTitle(input.title)
    const [name, use] = [...uses].find(([, { text }]) => titleIn(text) === title) ?? [...uses][0] ?? [undefined, { text: '' } as Use]
    if (name !== undefined) uses.delete(name)
    const end = beginFor(use, title)
    let call: ReturnType<Draft['start']> | undefined
    try {
      if (layout !== 'Model') throw new CliError('DRAW_SHEET', 'This only draws in Model for now, and another sheet is open. Say that the person can go to Model first.')
      const { code } = input
      if (typeof code !== 'string' || !code.trim() || code.length > MAX_CODE) throw new CliError('BAD_REQUEST', `Give the script as \`code\`, of at most ${MAX_CODE} characters.`)
      const known = await load()
      goOn()
      if (draft?.isAtLimit) await askForMore(draft, gone)
      const answer = await runScript(scriptFor(code, known.unit))
      goOn()
      if (answer.ok !== true) throw failure(answer)
      if (answer.result === null) throw new CliError('CLI_TOO_OLD', 'This version of the CAD program cannot run drawing scripts. Tell the person to install a newer maiyulao-cad.')
      const { raws, refused: notTaken, leftOut } = convert(answer.result)
      if (raws.length === 0 && notTaken.length === 0) throw new CliError('SCRIPT', 'The script drew nothing. Draw on `d`, which is there already, and do not make your own.')
      const one = (draft ??= new Draft(doc, known, send))
      const { drawn, refused: notDrawn, isOver: isFull } = await one.finish((call = one.start()), raws)
      const refused = [...notTaken, ...notDrawn]
      end(drawn === 0, undefined, { steps: drawn, refused: refused.length, ...(refused.length > 0 && { names: refused.flatMap(({ step }) => nameOf(step)).slice(0, MAX_NAMES) }) })
      const newStyles = [...new Set(call.steps.flatMap(({ newStyle }) => (newStyle ? [newStyle.name] : [])))]
      return JSON.stringify({
        drawn, inDraft: one.size,
        ...(newStyles.length > 0 && { newDimensionStyles: newStyles, whyNew: 'The text of the style in this drawing is too small to read in Model. The old style is as it was.' }),
        ...(refused.length > 0 && { notDrawn: refused.length, why: reasonsOf(refused) }),
        ...(leftOut.length > 0 && { leftOut: `Not in the draft, because objects take the look of their layer and nothing else can be added: ${leftOut.join(', ')}.` }),
        ...(isFull && { limit: `The limit of ${MAX_STEPS} objects for one request is reached, so the rest was not drawn. Draw the rest with the next script. The page then asks the person by itself, so do not ask them.` }),
        ...((answer.result as Json).wasSaved === true && { save: NOT_SAVED }),
        note: 'The person sees it as a draft and decides with Keep or Undo. Do not say that it is in the drawing already. The view goes there by itself, and "show" cannot find a draft.',
      })
    } catch (error) {
      end(true)
      // They wait there for another try. The AI must not send them again, or everything is in the drawing twice.
      const left = call && draft ? draft.left(call) : 0
      if (left === 0 || !(error instanceof CliError)) throw error
      throw new CliError(error.code, `${error.message} ${left} objects are in the draft all the same, and the person sees them. They are written with the next script or with Keep. Do not draw them again.`)
    }
  }

  /** One after the other. Two at once would write each other's objects into the file, and mix up what was refused. */
  let last: Promise<unknown> = Promise.resolve()
  const run = (input: Json, gone: AbortSignal): Promise<string> => {
    const next = last.then(() => runNext(input, gone))
    last = next.catch(() => {})
    return next
  }

  const tool: Tool = { name: 'draw', description: DRAW, inputSchema: DRAW_INPUT, waits: true, run }
  return {
    tool,
    onPiece: (id: string, piece: string) => {
      if (!uses.has(id)) dropCut()
      const use: Use = uses.get(id) ?? { text: '' }
      uses.set(id, use)
      use.text += piece
      // The title comes before the script, so the person sees at once what is being drawn.
      const title = !use.end && layout === 'Model' ? titleIn(use.text) : ''
      if (title) beginFor(use, title)
    },
    /** The answer is over. Gives the draft when there is something in it. */
    end: () => {
      isOver = true
      for (const { end } of uses.values()) end?.(true)
      return draft && draft.size > 0 ? draft : undefined
    },
  }
}
