import type { DimStyle, Edge, Entity, SnapGeometry, Vec } from '../../../../shared/types.ts'
import { curveFinder } from '../../../lib/curves.ts'
import { pointAt } from '../../../lib/edges.ts'
import type { ScriptTool } from '../../../lib/types.ts'
import { optionFor } from '../options.ts'
import { FIRST_SETTINGS, fits, run, type Answer, type Context } from './script.ts'
import { SCRIPTS } from './scripts.ts'

export type Objects = Record<string, [etype: string, closed: boolean, edges: Edge[], layer?: number]>
/** Answers a command: a point, a number, the letters of an option, a click on an object, or a line of text. */
export type Input = [number, number] | number | string | { on: [number, number]; shift?: boolean } | { text: string }
export const STYLE: DimStyle = { name: 'Plan', height: 2, decimals: 1, comma: false }

/** For the tests: runs commands on a few objects, without a page. */
export function commandOn(objects: Objects) {
  const names = Object.keys(objects)
  const geometry: SnapGeometry = {
    layers: ['Walls', 'Doors'],
    objects: names.map((handle_hex) => ({ handle_hex, etype: objects[handle_hex]![0], closed: objects[handle_hex]![1] })),
    edges: names.flatMap((name, owner) => objects[name]![2].map((edge) => ({ ...edge, owner, layer: objects[name]![3] ?? 0 }))),
    ends: [],
  }
  const finder = curveFinder(geometry, { hidden: new Set(), gone: new Set() })
  const entity = (name: string): Entity => {
    const [etype, closed, edges] = objects[name]!
    const points = [pointAt(edges[0]!, 0), pointAt(edges.at(-1)!, 1)].map(({ x, y }): Vec => [x, y])
    const bbox: Entity['bbox'] = [Math.min(points[0]![0], points[1]![0]), Math.min(points[0]![1], points[1]![1]), Math.max(points[0]![0], points[1]![0]), Math.max(points[0]![1], points[1]![1])]
    return { handle_hex: name, etype, layer: 'Walls', bbox, text: null, length: 0, area: 0, parts: [{ etype, layer: 'Walls', bbox, points, closed }] }
  }

  function command(tool: ScriptTool, inputs: Input[], selected: string[] = [], settings = FIRST_SETTINGS) {
    const context: Context = { selection: selected.map(entity), finder, dimStyle: STYLE, textHeight: 5, patternUnit: 1 }
    const answers: Answer[] = []
    for (const input of inputs) {
      const { question } = run(SCRIPTS[tool], answers, context, settings)
      if (!question) throw new Error(`${tool} asks nothing more before ${JSON.stringify(input)}`)
      let answer: Answer
      if (typeof input === 'number') answer = { kind: 'number', value: input }
      else if (input === '') answer = question.offer!
      else if (typeof input === 'string') answer = { kind: 'option', id: optionFor(question.options ?? [], input)! }
      else if (Array.isArray(input)) answer = { kind: 'point', at: { x: input[0], y: input[1] } }
      else if ('text' in input) answer = { kind: 'text', value: input.text }
      else {
        const at = { x: input.on[0], y: input.on[1] }
        const curve = finder.curveAt(at, 2)
        if (!curve || curve === 'changing') throw new Error(`nothing at ${input.on.join()}`)
        answer = { kind: 'pick', pick: { curve, at, shift: input.shift ?? false } }
      }
      if (!fits(question, answer)) throw new Error(`${tool}: ${JSON.stringify(input)} does not fit ${question.prompt}`)
      answers.push(answer)
    }
    return { ...run(SCRIPTS[tool], answers, context, settings), answers }
  }
  return { command, finder }
}
