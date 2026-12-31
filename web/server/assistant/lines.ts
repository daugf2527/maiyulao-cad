import type { Readable } from 'node:stream'

/**
 * The lines that a program prints. Node's own `readline` also ends a line at U+2028 and U+2029, and a drawing text can
 * have those, which would cut a message in two.
 */
export async function* linesOf(output: Readable): AsyncGenerator<string> {
  output.setEncoding('utf8')
  let rest = ''
  try {
    // Who stops reading early may still wait for the program to end by itself.
    for await (const piece of output.iterator({ destroyOnReturn: false }) as AsyncIterable<string>) {
      const [first = '', ...more] = piece.split('\n')
      rest += first
      for (const next of more) {
        yield rest
        rest = next
      }
    }
  } catch {
    // The program did not start or was stopped. Its `error` and `close` say why.
  }
  if (rest) yield rest
}
