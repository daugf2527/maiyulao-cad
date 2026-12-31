import { createReadStream } from 'node:fs'
import { readdir, stat } from 'node:fs/promises'
import path from 'node:path'
import { buffer } from 'node:stream/consumers'
import { CliError } from '../cli/run.ts'

/** Passes something on piece by piece, and stops as soon as it is larger than it may be. */
export async function* limited(pieces: AsyncIterable<Uint8Array> | null, max: number, tooBig: () => CliError) {
  let bytes = 0
  for await (const piece of pieces ?? []) {
    bytes += piece.byteLength
    if (bytes > max) throw tooBig()
    yield piece
  }
}

/** Reads a file that the CLI wrote. The CLI decides how big it is, so there is a limit to what goes into memory. */
export const readOutput = (file: string, max: number) =>
  buffer(limited(createReadStream(file), max, () => new CliError('OUTPUT_TOO_BIG', 'The result is too big to open here.')))

/** How much room a file takes, or a folder with files. */
export async function sizeOf(target: string): Promise<number> {
  const info = await stat(target)
  if (!info.isDirectory()) return info.size
  const sizes = await Promise.all((await readdir(target)).map((name) => sizeOf(path.join(target, name))))
  return sizes.reduce((sum, size) => sum + size, 0)
}
