import { randomUUID } from 'node:crypto'
import type { ChatEvent, DraftStep } from '../../../shared/chat.ts'
import { canOrder } from '../../cli/drawOrder.ts'
import { CliError } from '../../cli/run.ts'
import { removeDoc, type StoredDoc } from '../../documents/store.ts'
import { writeTogether } from '../../editing/edit.ts'
import { withHatchOrder } from '../../editing/operations.ts'
import { MAX_STEPS, readStep, type DrawStep, type Known } from './steps.ts'

export type Refusal = { step: unknown; why: string }
/** One use of the tool. */
type Call = { steps: DraftStep[]; refused: Refusal[]; isOver: boolean }

const indexIn = (error: unknown) => {
  const found = error instanceof CliError ? /operations\[(\d+)\]/.exec(error.message) : null
  return found ? Number(found[1]) : undefined
}

/** Something that was in the file before, so no new object goes into it. */
const ABOUT_FILE = ['EDIT_FILE', 'EDIT_XREF', 'EDIT_ORDER', 'EDIT_LINKED', 'EDIT_PROTECTED']
const isAboutSteps = ({ code }: CliError) => code === 'INVALID_ARGS' || code.startsWith('EDIT_')
/** Each try is a run of the CLI, and the person may be waiting. After this many, the AI is better told that the rest did not work. */
const MAX_TRIES = 40

/**
 * What the AI draws for one question. It is a copy of the drawing that nobody else has, so the drawing of the person
 * stays as it is until they keep it. The page shows each step at once, and the CLI adds them in groups behind that.
 */
export class Draft {
  readonly id = randomUUID()
  readonly base: StoredDoc
  private readonly known: Known
  private readonly tell: (news: ChatEvent) => void
  /** The newest version with steps in it, or the drawing itself. */
  private newest: StoredDoc
  /** Everything that the person was shown, without what was refused. */
  private steps: DraftStep[] = []
  /** Those of them that are not in a file yet. */
  private waiting: DraftStep[] = []
  /** The new dimension styles that are in the newest version. */
  private readonly styles = new Set<string>()
  private room = MAX_STEPS
  /** Something was left out for it. A refused step gives its place back, so the room alone does not tell. */
  private isFull = false
  /** False after the CLI refuses trailing `draw_order` on this draft. */
  private mayOrder = true
  private readonly over = new AbortController()
  private writing: Promise<unknown> = Promise.resolve()

  constructor(base: StoredDoc, known: Known, tell: (news: ChatEvent) => void) {
    this.base = base
    this.newest = base
    this.known = known
    this.tell = tell
  }

  /** How many steps of this use are in the draft. */
  left = (call: Call) => call.steps.filter((step) => this.steps.includes(step)).length

  /** How many steps are drawn. */
  get size() {
    return this.steps.length
  }

  /** Nothing more may be drawn until the person allows it. */
  get isAtLimit() {
    return this.isFull || this.room === 0
  }

  /** The person said yes to more. */
  makeRoom() {
    this.room = MAX_STEPS
    this.isFull = false
  }

  start = (): Call => ({ steps: [], refused: [], isOver: false })

  /** Shows the page all that can be drawn, at once and in its order. */
  private add(call: Call, raws: unknown[]) {
    const fresh: DraftStep[] = []
    for (const raw of raws) {
      const step: DrawStep | string = readStep(raw, this.known)
      if (typeof step === 'string') call.refused.push({ step: raw, why: step })
      else if (this.room === 0) call.isOver = this.isFull = true
      else {
        this.room -= 1
        fresh.push({ n: this.nextNumber++, ...step })
      }
    }
    if (fresh.length === 0) return
    call.steps.push(...fresh)
    this.steps.push(...fresh)
    this.waiting.push(...fresh)
    this.tell({ type: 'draw', draft: this.id, steps: fresh })
  }
  private nextNumber = 1

  private drop(steps: DraftStep[], problem?: { code: string; message: string }) {
    if (steps.length === 0) return
    const isLeft = (step: DraftStep) => !steps.includes(step)
    this.waiting = this.waiting.filter(isLeft)
    this.steps = this.steps.filter(isLeft)
    this.room += steps.length
    this.tell({ type: 'draw-gone', draft: this.id, steps: steps.map(({ n }) => n), ...(problem && { problem }) })
  }

  /** Draws the objects of one use, and writes them. */
  async finish(call: Call, raws: unknown[]): Promise<{ drawn: number; refused: Refusal[]; isOver: boolean }> {
    this.add(call, raws)
    const refused = await this.write()
    const mine = new Set(call.steps)
    const lost = refused.filter(({ step }) => mine.has(step))
    return {
      drawn: call.steps.length - lost.length, isOver: call.isOver,
      refused: [...call.refused, ...lost.map(({ step: { shape, layer }, why }) => ({ step: { ...shape, layer }, why }))],
    }
  }

  /** Puts everything that waits into the file. Two at a time would each miss the steps of the other. */
  private write(): Promise<{ step: DraftStep; why: string; error: CliError }[]> {
    const next = this.writing.catch(() => {}).then(() => this.writeNow())
    this.writing = next
    return next
  }

  private async writeNow() {
    const refused: { step: DraftStep; why: string; error: CliError }[] = []
    const refuse = (steps: DraftStep[], error: CliError, why = error.message) => {
      refused.push(...steps.map((step) => ({ step, why, error })))
      this.drop(steps, { code: error.code, message: error.message })
    }
    let tries = 0
    /** Smaller while it looks for a step that the CLI did not name. */
    let most = Infinity
    while (this.waiting.length > 0) {
      this.over.signal.throwIfAborted()
      const group = this.waiting.slice(0, most)
      const styles = new Map(group.flatMap(({ newStyle }) => (newStyle && !this.styles.has(newStyle.name) ? [[newStyle.name, newStyle]] : [])))
      const rawOps = group.map(({ layer, shape }) => ({ op: 'add', layer, ...shape }))
      const order = this.mayOrder && group.some(({ shape }) => shape.type === 'hatch') && await canOrder(this.over.signal)
      const operations = withHatchOrder(rawOps, order)
      try {
        const next = await writeTogether(this.newest, operations, this.over.signal, [...styles.values()])
        const before = this.newest
        this.newest = next
        for (const name of styles.keys()) this.styles.add(name)
        this.waiting = this.waiting.filter((step) => !group.includes(step))
        if (before !== this.base) await removeDoc(before.id)
        if (this.over.signal.aborted) await removeDoc(next.id)
      } catch (error) {
        // Too slow, a full disk and the like say nothing about the steps, so they stay for another try.
        if (!(error instanceof CliError) || !isAboutSteps(error) || this.over.signal.aborted) throw error
        // The CLI refuses the whole group for one step, and names it as a rule.
        const named = indexIn(error)
        if (order && (named === group.length || error.code === 'EDIT_ORDER')) {
          this.mayOrder = false
          continue
        }
        if (named === undefined && ABOUT_FILE.includes(error.code)) {
          refuse(this.waiting, error, `This file cannot be changed at all, so nothing can be drawn in it. Tell the person, and do not try again. ${error.message}`)
          break
        }
        const index = named ?? (group.length === 1 ? 0 : undefined)
        if (++tries >= MAX_TRIES) {
          // A limit on purpose, so also good steps of the same use are left out. The AI must not take them for wrong.
          refuse(this.waiting, error, `Too many steps were refused, so this one was not tried alone and may be right. Draw it again if it is still needed. The last reason: ${error.message}`)
          break
        }
        if (index === undefined) {
          most = Math.ceil(group.length / 2)
          continue
        }
        const wrong = group.slice(index, index + 1)
        if (wrong.length === 0) throw error
        most = Infinity
        refuse(wrong, error)
      }
    }
    return refused
  }

  /** After a stop, a step can still be on its way to the page. The person did not see it, so it must not be in the file. */
  private async cut(last: number) {
    const unseen = this.steps.filter(({ n }) => n > last)
    if (unseen.length === 0) return
    const isWritten = unseen.some((step) => !this.waiting.includes(step))
    this.drop(unseen)
    if (!isWritten) return
    const before = this.newest
    this.newest = this.base
    this.styles.clear()
    this.waiting = [...this.steps]
    if (before !== this.base) await removeDoc(before.id)
  }

  /** Ends the draft and gives the version with every step up to `last` in it. It then belongs to whoever asked. */
  async keep(last: number): Promise<{ doc: StoredDoc; steps: number[] }> {
    await this.writing.catch(() => {})
    await this.cut(last)
    const [first] = await this.write()
    if (this.newest === this.base && first) throw first.error
    if (this.newest === this.base) throw new CliError('DRAFT_EMPTY', 'Nothing was drawn.')
    return { doc: this.newest, steps: this.steps.map(({ n }) => n) }
  }

  /** Leaves nothing behind. */
  async discard() {
    this.over.abort()
    await this.writing.catch(() => {})
    if (this.newest !== this.base) await removeDoc(this.newest.id)
  }
}
